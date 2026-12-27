//! Native Tokio concurrent load testing engine with latency percentiles, RPS throughput,
//! status/error distribution, and self-contained HTML / JSON / JUnit / CLI formatters.

mod latency;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::grpc::GrpcSchema;
use crate::model::{RequestKind, Ulid};
use crate::runner::report::{self, Check, html_escape};
use crate::runner::run::{VarsAccess, execute_item, mask_result, secret_values};
use crate::runner::{RunEnv, RunItem};

/// Configuration for [`run_load_test`].
#[derive(Debug, Clone)]
pub struct LoadTestOptions {
    /// Number of concurrent Tokio worker tasks (clamped to at least 1).
    pub concurrency: u32,
    /// Optional hard cap on total requests dispatched across all workers.
    pub total_requests: Option<u64>,
    /// Optional wall-clock time budget. When combined with `total_requests`, stops on whichever
    /// limit is reached first. When both are `None`, dispatches one pass over `items`.
    pub duration: Option<Duration>,
}

impl Default for LoadTestOptions {
    fn default() -> Self {
        Self {
            concurrency: 1,
            total_requests: Some(1),
            duration: None,
        }
    }
}

/// Aggregated metrics from a concurrent load test run.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LoadTestSummary {
    pub total_requests: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub status_counts: BTreeMap<u16, u64>,
    pub error_counts: BTreeMap<String, u64>,
    pub duration_ms: u64,
    pub rps: f64,
    pub bytes_received: u64,
    pub latency_min_ms: f64,
    pub latency_avg_ms: f64,
    pub latency_p50_ms: f64,
    pub latency_p90_ms: f64,
    pub latency_p95_ms: f64,
    pub latency_p99_ms: f64,
    pub latency_max_ms: f64,
}

#[derive(Default)]
struct WorkerStats {
    succeeded: u64,
    failed: u64,
    bytes_received: u64,
    status_counts: BTreeMap<u16, u64>,
    error_counts: BTreeMap<String, u64>,
}

/// Runs a concurrent load test over `items` using Tokio worker tasks without mutating
/// the caller's `env`. Reuses `env.clients` connection pools and variable resolution.
/// Large runs store only latency values in an automatically deleted temporary file.
/// Returns an error if a worker fails or the timing data cannot be written or read.
pub async fn run_load_test(
    items: &[RunItem],
    opts: &LoadTestOptions,
    env: &RunEnv,
    cancel: Arc<AtomicBool>,
) -> std::io::Result<LoadTestSummary> {
    if items.is_empty() {
        return Ok(LoadTestSummary::default());
    }

    let concurrency = opts.concurrency.max(1) as usize;
    let effective_total = match (opts.total_requests, opts.duration) {
        (Some(n), _) => Some(n),
        (None, Some(_)) => None,
        (None, None) => Some(items.len() as u64),
    };

    // Pre-compile static .proto schemas once so workers do not recompile on every request.
    let mut precompiled_schemas: HashMap<Ulid, Arc<GrpcSchema>> = HashMap::new();
    for item in items {
        if item.draft.resolved_kind() == RequestKind::Grpc
            && !item.draft.grpc.proto_files.is_empty()
            && let Ok(schema) = GrpcSchema::from_proto_files(
                &item.draft.grpc.proto_files,
                &item.draft.grpc.import_paths,
            )
        {
            precompiled_schemas.insert(item.id, Arc::new(schema));
        }
    }

    let shared_items = Arc::new(items.to_vec());
    let shared_env = Arc::new(env.clone());
    let shared_schemas = Arc::new(precompiled_schemas);
    let dispatched = Arc::new(AtomicU64::new(0));

    let started = Instant::now();
    let deadline = opts.duration.map(|d| started + d);

    // Bridge the caller's `AtomicBool` cancel flag into a `watch` signal so workers abort
    // in-flight HTTP requests immediately on cancel, and use `JoinSet` so dropping/aborting
    // the parent future aborts all worker tasks automatically.
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(cancel.load(Ordering::Relaxed));
    let cancel_for_poll = Arc::clone(&cancel);
    let mut workers = tokio::task::JoinSet::new();
    let samples = Arc::new(tokio::sync::Mutex::new(latency::Samples::default()));
    let cancel_watcher = tokio::spawn(async move {
        while !cancel_for_poll.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = cancel_tx.send(true);
    });
    struct AbortOnDrop(tokio::task::AbortHandle);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _watcher_guard = AbortOnDrop(cancel_watcher.abort_handle());

    for _ in 0..concurrency {
        let items = Arc::clone(&shared_items);
        let env = Arc::clone(&shared_env);
        let schemas = Arc::clone(&shared_schemas);
        let dispatched = Arc::clone(&dispatched);
        let cancel = Arc::clone(&cancel);
        let mut cancel_rx = cancel_rx.clone();
        let samples = Arc::clone(&samples);

        workers.spawn(async move {
            let mut stats = WorkerStats::default();
            let mut batch = Vec::new();
            loop {
                if cancel.load(Ordering::Relaxed) || *cancel_rx.borrow() {
                    break;
                }
                if let Some(end) = deadline
                    && Instant::now() >= end
                {
                    break;
                }
                let seq = dispatched.fetch_add(1, Ordering::Relaxed);
                if let Some(limit) = effective_total
                    && seq >= limit
                {
                    break;
                }

                let item = &items[(seq as usize) % items.len()];
                let schema = schemas.get(&item.id).map(Arc::as_ref);
                let exec_fut = execute_item(
                    item,
                    0,
                    &[],
                    &env.collections,
                    &env.global_headers,
                    &env.clients,
                    env.tokens.as_ref(),
                    VarsAccess::ReadOnly(&env.sets),
                    schema,
                    false,
                );

                let cancelled = async {
                    if *cancel_rx.borrow() {
                        return;
                    }
                    while cancel_rx.changed().await.is_ok() {
                        if *cancel_rx.borrow() {
                            return;
                        }
                    }
                    std::future::pending::<()>().await;
                };

                let exec = if let Some(end) = deadline {
                    let Some(remaining) = end.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    tokio::select! {
                        biased;
                        _ = cancelled => break,
                        res = tokio::time::timeout(remaining, exec_fut) => match res {
                            Ok(out) => out,
                            Err(_) => break,
                        }
                    }
                } else {
                    tokio::select! {
                        biased;
                        _ = cancelled => break,
                        out = exec_fut => out,
                    }
                };

                let mut result = exec.result;
                let secrets = secret_values(&env.sets, &env.collections.chain(item.folder));
                mask_result(&mut result, secrets);

                batch.push(exec.latency_ms);
                // Batch the synchronization, especially for very short requests.
                if batch.len() == 512 {
                    samples.lock().await.append(&mut batch).await?;
                }
                if let Some(status) = result.status {
                    *stats.status_counts.entry(status).or_insert(0) += 1;
                }
                stats.bytes_received = stats
                    .bytes_received
                    .saturating_add(result.body_len.unwrap_or(0));

                if result.passed() {
                    stats.succeeded += 1;
                } else {
                    stats.failed += 1;
                    let reason = failure_reason(&result);
                    *stats.error_counts.entry(reason).or_insert(0) += 1;
                }
            }
            if !batch.is_empty() {
                samples.lock().await.append(&mut batch).await?;
            }
            Ok::<_, std::io::Error>(stats)
        });
    }

    let mut succeeded = 0u64;
    let mut failed = 0u64;
    let mut bytes_received = 0u64;
    let mut status_counts: BTreeMap<u16, u64> = BTreeMap::new();
    let mut error_counts: BTreeMap<String, u64> = BTreeMap::new();

    while let Some(res) = workers.join_next().await {
        let stats = res??;
        succeeded = succeeded.saturating_add(stats.succeeded);
        failed = failed.saturating_add(stats.failed);
        bytes_received = bytes_received.saturating_add(stats.bytes_received);
        for (code, count) in stats.status_counts {
            *status_counts.entry(code).or_insert(0) += count;
        }
        for (err, count) in stats.error_counts {
            *error_counts.entry(err).or_insert(0) += count;
        }
    }

    let elapsed = started.elapsed();
    let duration_ms = elapsed.as_millis() as u64;
    let total_requests = succeeded.saturating_add(failed);
    let elapsed_secs = elapsed.as_secs_f64();
    let rps = if elapsed_secs > 0.0 && total_requests > 0 {
        total_requests as f64 / elapsed_secs
    } else {
        0.0
    };

    let samples = std::mem::take(&mut *samples.lock().await);
    let latencies = tokio::task::spawn_blocking(move || samples.finish()).await??;
    let (
        latency_min_ms,
        latency_avg_ms,
        latency_p50_ms,
        latency_p90_ms,
        latency_p95_ms,
        latency_p99_ms,
        latency_max_ms,
    ) = latencies;

    Ok(LoadTestSummary {
        total_requests,
        succeeded,
        failed,
        status_counts,
        error_counts,
        duration_ms,
        rps,
        bytes_received,
        latency_min_ms,
        latency_avg_ms,
        latency_p50_ms,
        latency_p90_ms,
        latency_p95_ms,
        latency_p99_ms,
        latency_max_ms,
    })
}

fn failure_reason(result: &crate::runner::RequestResult) -> String {
    if let Some(err) = &result.error {
        return err.clone();
    }
    if let Some(check) = report::checks(result).into_iter().find(Check::failed) {
        return match check.message {
            Some(msg) if !msg.is_empty() => format!("{}: {msg}", check.name),
            _ => check.name,
        };
    }
    "request failed".to_string()
}

/// Computes `(min, avg, p50, p90, p95, p99, max)` over an ascending-sorted latency slice (ms).
pub(crate) fn compute_latency_stats(sorted: &[f64]) -> (f64, f64, f64, f64, f64, f64, f64) {
    if sorted.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    }
    let min = sorted[0];
    let max = sorted[sorted.len() - 1];
    let sum: f64 = sorted.iter().copied().sum();
    let avg = sum / sorted.len() as f64;
    let p50 = percentile(sorted, 50.0);
    let p90 = percentile(sorted, 90.0);
    let p95 = percentile(sorted, 95.0);
    let p99 = percentile(sorted, 99.0);
    (min, avg, p50, p90, p95, p99, max)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

/// Serializes a [`LoadTestSummary`] to pretty-printed JSON.
pub fn to_json(summary: &LoadTestSummary) -> String {
    serde_json::to_string_pretty(summary).unwrap_or_default()
}

/// Formats a human-readable CLI summary for a load test run.
pub fn format_cli(summary: &LoadTestSummary, label: &str) -> String {
    let mut out = String::new();
    let success_rate = if summary.total_requests > 0 {
        (summary.succeeded as f64 / summary.total_requests as f64) * 100.0
    } else {
        0.0
    };
    out.push_str(&format!("Load Test: {label}\n"));
    out.push_str(&format!(
        "  Requests:  {} total, {} succeeded ({:.1}%), {} failed\n",
        summary.total_requests, summary.succeeded, success_rate, summary.failed
    ));
    out.push_str(&format!(
        "  Duration:  {:.2} s | Throughput: {:.1} req/s | Received: {}\n",
        summary.duration_ms as f64 / 1000.0,
        summary.rps,
        format_bytes(summary.bytes_received)
    ));
    out.push_str(&format!(
        "  Latency:   min={:.2}ms  avg={:.2}ms  p50={:.2}ms  p90={:.2}ms  p95={:.2}ms  p99={:.2}ms  max={:.2}ms\n",
        summary.latency_min_ms,
        summary.latency_avg_ms,
        summary.latency_p50_ms,
        summary.latency_p90_ms,
        summary.latency_p95_ms,
        summary.latency_p99_ms,
        summary.latency_max_ms
    ));
    if !summary.status_counts.is_empty() {
        out.push_str("  Statuses: ");
        for (ix, (code, count)) in summary.status_counts.iter().enumerate() {
            if ix > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("[{code}]={count}"));
        }
        out.push('\n');
    }
    if !summary.error_counts.is_empty() {
        out.push_str("  Errors:\n");
        for (err, count) in &summary.error_counts {
            out.push_str(&format!("    {count}x {err}\n"));
        }
    }
    out
}

/// Formats a JUnit XML report summarizing a load test run.
pub fn to_junit(summary: &LoadTestSummary, suite: &str) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let escaped_suite = report::xml_escape_str(suite);
    let time = format!("{:.3}", summary.duration_ms as f64 / 1000.0);
    let failures = usize::from(summary.failed > 0);
    xml.push_str(&format!(
        "<testsuites name=\"{escaped_suite}\" tests=\"1\" failures=\"{failures}\" errors=\"0\" time=\"{time}\">\n"
    ));
    xml.push_str(&format!(
        "  <testsuite name=\"{escaped_suite}\" tests=\"1\" failures=\"{failures}\" errors=\"0\" time=\"{time}\">\n"
    ));
    xml.push_str(&format!(
        "    <testcase classname=\"{escaped_suite}\" name=\"load test ({} requests, {:.1} req/s, p95 {:.2} ms)\" time=\"{time}\"",
        summary.total_requests, summary.rps, summary.latency_p95_ms
    ));
    if summary.failed > 0 {
        let details: Vec<String> = summary
            .error_counts
            .iter()
            .map(|(e, c)| format!("{c}x {e}"))
            .collect();
        let msg = format!(
            "{} of {} requests failed",
            summary.failed, summary.total_requests
        );
        xml.push_str(&format!(
            ">\n      <failure message=\"{}\">{}</failure>\n    </testcase>\n",
            report::xml_escape_str(&msg),
            report::xml_escape_str(&details.join("\n"))
        ));
    } else {
        xml.push_str("/>\n");
    }
    xml.push_str("  </testsuite>\n</testsuites>\n");
    xml
}

/// Renders a self-contained, responsive HTML5 load test report with automatic dark/light CSS
/// and zero external assets.
pub fn to_html(summary: &LoadTestSummary, label: &str) -> String {
    let escaped_label = html_escape(label);
    let pass_rate = if summary.total_requests > 0 {
        (summary.succeeded as f64 / summary.total_requests as f64) * 100.0
    } else {
        100.0
    };
    let badge_class = if summary.failed == 0 {
        "badge-pass"
    } else {
        "badge-fail"
    };
    let badge_text = if summary.failed == 0 {
        "PASS"
    } else {
        "DEGRADED"
    };

    let max_lat = summary.latency_max_ms.max(0.001);
    let latency_rows = [
        ("Min", summary.latency_min_ms),
        ("Average", summary.latency_avg_ms),
        ("P50 (Median)", summary.latency_p50_ms),
        ("P90", summary.latency_p90_ms),
        ("P95", summary.latency_p95_ms),
        ("P99", summary.latency_p99_ms),
        ("Max", summary.latency_max_ms),
    ];

    let mut lat_html = String::new();
    for (name, val) in latency_rows {
        let pct = ((val / max_lat) * 100.0).clamp(0.0, 100.0);
        lat_html.push_str(&format!(
            "<tr><td>{name}</td><td class=\"num\">{val:.2} ms</td><td class=\"bar-cell\"><div class=\"bar-track\"><div class=\"bar-fill\" style=\"width:{pct:.1}%\"></div></div></td></tr>\n"
        ));
    }

    let mut status_html = String::new();
    if summary.status_counts.is_empty() {
        status_html
            .push_str("<tr><td colspan=\"3\" class=\"muted\">No responses recorded.</td></tr>\n");
    } else {
        let denom = summary.total_requests.max(1) as f64;
        for (code, count) in &summary.status_counts {
            let pct = ((*count as f64 / denom) * 100.0).clamp(0.0, 100.0);
            let cls = if *code == 0 || (200..300).contains(code) {
                "bar-ok"
            } else if (300..400).contains(code) {
                "bar-warn"
            } else {
                "bar-err"
            };
            status_html.push_str(&format!(
                "<tr><td><code>{code}</code></td><td class=\"num\">{count} ({pct:.1}%)</td><td class=\"bar-cell\"><div class=\"bar-track\"><div class=\"bar-fill {cls}\" style=\"width:{pct:.1}%\"></div></div></td></tr>\n"
            ));
        }
    }

    let errors_section = if summary.error_counts.is_empty() {
        String::new()
    } else {
        let mut rows = String::new();
        for (err, count) in &summary.error_counts {
            rows.push_str(&format!(
                "<tr><td class=\"num\">{count}</td><td><code>{}</code></td></tr>\n",
                html_escape(err)
            ));
        }
        format!(
            "<section class=\"card\">\n<h2>Errors</h2>\n<div class=\"table-wrap\"><table><thead><tr><th>Count</th><th>Error</th></tr></thead><tbody>\n{rows}</tbody></table></div>\n</section>\n"
        )
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>GetCat Load Test — {escaped_label}</title>
<style>
:root {{
  color-scheme: light dark;
  --bg: #f8fafc;
  --surface: #ffffff;
  --border: #e2e8f0;
  --text: #0f172a;
  --muted: #64748b;
  --accent: #2563eb;
  --ok: #16a34a;
  --ok-bg: #dcfce7;
  --warn: #d97706;
  --err: #dc2626;
  --err-bg: #fee2e2;
  --track: #e2e8f0;
}}
@media (prefers-color-scheme: dark) {{
  :root {{
    --bg: #0b1120;
    --surface: #111827;
    --border: #1f2937;
    --text: #f1f5f9;
    --muted: #94a3b8;
    --accent: #60a5fa;
    --ok: #4ade80;
    --ok-bg: #052e16;
    --warn: #fbbf24;
    --err: #f87171;
    --err-bg: #450a0a;
    --track: #1f2937;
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
.container {{ max-width: 1120px; margin: 0 auto; padding: 24px 16px 48px; }}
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
.badge {{
  display: inline-block;
  padding: 4px 10px;
  border-radius: 999px;
  font-size: 0.78rem;
  font-weight: 700;
  letter-spacing: 0.04em;
}}
.badge-pass {{ background: var(--ok-bg); color: var(--ok); }}
.badge-fail {{ background: var(--err-bg); color: var(--err); }}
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
  margin-bottom: 16px;
}}
.table-wrap {{ overflow-x: auto; }}
table {{ width: 100%; border-collapse: collapse; font-size: 0.9rem; }}
th, td {{ text-align: left; padding: 8px 10px; border-bottom: 1px solid var(--border); }}
th {{ color: var(--muted); font-size: 0.78rem; text-transform: uppercase; letter-spacing: 0.04em; }}
tr:last-child td {{ border-bottom: none; }}
.num {{ font-variant-numeric: tabular-nums; white-space: nowrap; }}
.muted {{ color: var(--muted); }}
.bar-cell {{ width: 45%; min-width: 140px; }}
.bar-track {{ background: var(--track); height: 8px; border-radius: 999px; overflow: hidden; }}
.bar-fill {{ background: var(--accent); height: 100%; border-radius: 999px; }}
.bar-ok {{ background: var(--ok); }}
.bar-warn {{ background: var(--warn); }}
.bar-err {{ background: var(--err); }}
code {{ font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 0.85em; }}
footer {{ color: var(--muted); font-size: 0.8rem; text-align: center; margin-top: 24px; }}
</style>
</head>
<body>
<div class="container">
  <header>
    <div>
      <h1>{escaped_label}</h1>
      <div class="subtitle">GetCat Load Test Report</div>
    </div>
    <span class="badge {badge_class}">{badge_text}</span>
  </header>

  <section class="grid">
    <div class="kpi"><div class="kpi-label">Total Requests</div><div class="kpi-value">{total}</div></div>
    <div class="kpi"><div class="kpi-label">Throughput</div><div class="kpi-value">{rps:.1} req/s</div></div>
    <div class="kpi"><div class="kpi-label">Succeeded</div><div class="kpi-value">{succeeded} ({pass_rate:.1}%)</div></div>
    <div class="kpi"><div class="kpi-label">Failed</div><div class="kpi-value">{failed}</div></div>
    <div class="kpi"><div class="kpi-label">Duration</div><div class="kpi-value">{dur_s:.2} s</div></div>
    <div class="kpi"><div class="kpi-label">Data Received</div><div class="kpi-value">{bytes_str}</div></div>
  </section>

  <section class="card">
    <h2>Latency Percentiles</h2>
    <div class="table-wrap">
      <table>
        <thead><tr><th>Metric</th><th>Latency</th><th>Distribution</th></tr></thead>
        <tbody>
{lat_html}        </tbody>
      </table>
    </div>
  </section>

  <section class="card">
    <h2>Status Distribution</h2>
    <div class="table-wrap">
      <table>
        <thead><tr><th>Status</th><th>Count</th><th>Share</th></tr></thead>
        <tbody>
{status_html}        </tbody>
      </table>
    </div>
  </section>

  {errors_section}
  <footer>Generated by GetCat</footer>
</div>
</body>
</html>
"#,
        total = summary.total_requests,
        rps = summary.rps,
        succeeded = summary.succeeded,
        failed = summary.failed,
        dur_s = summary.duration_ms as f64 / 1000.0,
        bytes_str = html_escape(&format_bytes(summary.bytes_received)),
    )
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GiB", b / GB)
    } else if b >= MB {
        format!("{:.2} MiB", b / MB)
    } else if b >= KB {
        format!("{:.2} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Collections;
    use crate::http;
    use crate::model::{
        AssertOp, PostOp, PostOpKind, RequestDraft, RequestSettings, ResponseSource, Variable,
        VariableSets,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_env() -> RunEnv {
        RunEnv {
            collections: Collections::default(),
            sets: VariableSets::default(),
            global_headers: Vec::new(),
            clients: http::build_client_set(&RequestSettings::default(), None),
            tokens: None,
        }
    }

    #[test]
    fn latency_percentiles_are_exact_and_monotonic() {
        assert_eq!(
            compute_latency_stats(&[]),
            (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        );
        let samples: Vec<f64> = (1..=100).map(|n| n as f64).collect();
        let (min, avg, p50, p90, p95, p99, max) = compute_latency_stats(&samples);
        assert_eq!(min, 1.0);
        assert!((avg - 50.5).abs() < 1e-6);
        assert_eq!(p50, 50.0);
        assert_eq!(p90, 90.0);
        assert_eq!(p95, 95.0);
        assert_eq!(p99, 99.0);
        assert_eq!(max, 100.0);
    }

    #[tokio::test]
    async fn concurrent_load_test_measures_rps_percentiles_and_counts() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bench"))
            .respond_with(ResponseTemplate::new(200).set_body_string("hello-world"))
            .mount(&server)
            .await;

        let item = RunItem {
            id: Ulid::generate(),
            name: "Bench".into(),
            draft: RequestDraft {
                url: format!("{}/bench", server.uri()),
                post_ops: vec![PostOp {
                    enabled: true,
                    kind: PostOpKind::Assert {
                        subject: ResponseSource::Status,
                        op: AssertOp::Equals,
                        expected: "200".into(),
                    },
                }],
                ..Default::default()
            },
            folder: None,
        };

        let opts = LoadTestOptions {
            concurrency: 4,
            total_requests: Some(24),
            duration: None,
        };
        let summary = run_load_test(
            &[item],
            &opts,
            &test_env(),
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();

        assert_eq!(summary.total_requests, 24);
        assert_eq!(summary.succeeded, 24);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.status_counts.get(&200), Some(&24));
        assert!(summary.error_counts.is_empty());
        assert_eq!(summary.bytes_received, 24 * "hello-world".len() as u64);
        assert!(summary.rps > 0.0, "expected positive RPS: {summary:?}");
        assert!(summary.latency_min_ms <= summary.latency_p50_ms);
        assert!(summary.latency_p50_ms <= summary.latency_p90_ms);
        assert!(summary.latency_p90_ms <= summary.latency_p95_ms);
        assert!(summary.latency_p95_ms <= summary.latency_p99_ms);
        assert!(summary.latency_p99_ms <= summary.latency_max_ms);
    }

    #[tokio::test]
    async fn duration_based_load_test_runs_until_deadline() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/fast"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        let item = RunItem {
            id: Ulid::generate(),
            name: "Fast".into(),
            draft: RequestDraft {
                url: format!("{}/fast", server.uri()),
                ..Default::default()
            },
            folder: None,
        };
        let opts = LoadTestOptions {
            concurrency: 2,
            total_requests: None,
            duration: Some(Duration::from_millis(120)),
        };
        let summary = run_load_test(
            &[item],
            &opts,
            &test_env(),
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        assert!(summary.total_requests > 0);
        assert_eq!(summary.failed, 0);
        assert!(summary.rps > 0.0);
    }

    #[tokio::test]
    async fn load_test_records_failures_and_masks_secrets() {
        let mut env = test_env();
        env.sets.globals.push(Variable {
            secret: true,
            ..Variable::new("tok", "super-secret-val")
        });

        let bad = RunItem {
            id: Ulid::generate(),
            name: "Bad".into(),
            draft: RequestDraft {
                url: "ht!tp://{{tok}}".into(),
                ..Default::default()
            },
            folder: None,
        };
        let opts = LoadTestOptions {
            concurrency: 2,
            total_requests: Some(4),
            duration: None,
        };
        let summary = run_load_test(&[bad], &opts, &env, Arc::new(AtomicBool::new(false)))
            .await
            .unwrap();
        assert_eq!(summary.total_requests, 4);
        assert_eq!(summary.failed, 4);
        assert_eq!(summary.succeeded, 0);
        assert!(!summary.error_counts.is_empty());
        let json = to_json(&summary);
        assert!(!json.contains("super-secret-val"), "{json}");
    }

    #[tokio::test]
    async fn load_test_cancels_slow_in_flight_requests_and_streams_body_count() {
        use crate::model::{AssertOp, PostOp, PostOpKind, ResponseSource};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(5))
                    .set_body_string("delayed"),
            )
            .mount(&server)
            .await;
        let payload = "0123456789abcdef".repeat(64); // 1024 bytes
        Mock::given(method("GET"))
            .and(path("/fast"))
            .respond_with(ResponseTemplate::new(200).set_body_string(payload.clone()))
            .mount(&server)
            .await;

        // 1. Mid-flight cancel aborts slow 5s requests in well under 1s.
        let slow_item = RunItem {
            id: Ulid::generate(),
            name: "Slow".into(),
            draft: RequestDraft {
                url: format!("{}/slow", server.uri()),
                ..Default::default()
            },
            folder: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            cancel_trigger.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let _ = run_load_test(
            &[slow_item],
            &LoadTestOptions {
                concurrency: 4,
                total_requests: Some(20),
                duration: None,
            },
            &test_env(),
            cancel,
        )
        .await
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "mid-flight load test cancel must abort slow requests promptly: {:?}",
            started.elapsed()
        );

        // 2. Streaming count-only mode (no post_ops) counts exact bytes received;
        //    body-dependent post_ops still receive the full body and pass assertions.
        let fast_no_ops = RunItem {
            id: Ulid::generate(),
            name: "FastNoOps".into(),
            draft: RequestDraft {
                url: format!("{}/fast", server.uri()),
                ..Default::default()
            },
            folder: None,
        };
        let sum_stream = run_load_test(
            &[fast_no_ops],
            &LoadTestOptions {
                concurrency: 2,
                total_requests: Some(4),
                duration: None,
            },
            &test_env(),
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        assert_eq!(sum_stream.succeeded, 4);
        assert_eq!(sum_stream.bytes_received, (payload.len() as u64) * 4);

        let mut body_draft = RequestDraft {
            url: format!("{}/fast", server.uri()),
            ..Default::default()
        };
        body_draft.post_ops.push(PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::BodyText,
                op: AssertOp::Contains,
                expected: "0123456789abcdef".into(),
            },
        });
        let fast_with_assert = RunItem {
            id: Ulid::generate(),
            name: "FastAssert".into(),
            draft: body_draft,
            folder: None,
        };
        let sum_assert = run_load_test(
            &[fast_with_assert],
            &LoadTestOptions {
                concurrency: 2,
                total_requests: Some(2),
                duration: None,
            },
            &test_env(),
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        assert_eq!(sum_assert.succeeded, 2);
        assert_eq!(sum_assert.failed, 0);
    }

    #[test]
    fn html_report_escapes_values_and_has_no_external_assets() {
        let mut summary = LoadTestSummary {
            total_requests: 10,
            succeeded: 8,
            failed: 2,
            duration_ms: 500,
            rps: 20.0,
            bytes_received: 2048,
            latency_min_ms: 1.5,
            latency_avg_ms: 5.0,
            latency_p50_ms: 4.5,
            latency_p90_ms: 8.0,
            latency_p95_ms: 9.0,
            latency_p99_ms: 10.0,
            latency_max_ms: 10.0,
            ..Default::default()
        };
        summary.status_counts.insert(200, 8);
        summary.status_counts.insert(500, 2);
        summary
            .error_counts
            .insert("<script>alert('xss')</script>".into(), 2);

        let html = to_html(&summary, "Load <Test> & \"Bench\"");
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("prefers-color-scheme: dark"));
        assert!(html.contains("Load &lt;Test&gt; &amp; &quot;Bench&quot;"));
        assert!(html.contains("&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt;"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("https://"));
        assert!(!html.contains("http://"));
    }
}
