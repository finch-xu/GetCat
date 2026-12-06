//! `getcat-cli`：在命令行 / CI 里运行 GetCat 的文件夹。读取与应用相同的数据目录，**从不写入**
//! （坏文件只报告不隔离；运行中提取的变量、刷新的令牌、收到的 cookie 都只留在内存）。
//!
//! 退出码：0 全部通过；1 有请求失败（或被中断）；2 参数 / 数据错误。

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use getcat_core::auth::oauth2::TokenStore;
use getcat_core::cookies::{GLOBAL_SCOPE, SharedJar};
use getcat_core::folders::migrate::migrate_groups;
use getcat_core::http;
use getcat_core::runner::{self, RunEnv, RunEvent, RunOptions, RunSummary, report};
use getcat_core::store::Layout;
use getcat_core::store::Store;
use getcat_core::store::disk::load_all_readonly;
use getcat_core::store::location::DataLocation;
use getcat_core::vars::Resolver;

#[derive(Parser)]
#[command(
    name = "getcat-cli",
    version,
    about = "Run GetCat collections from the command line"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run every request in a folder (subfolders included, in sidebar order).
    Run(RunArgs),
}

#[derive(clap::Args)]
struct RunArgs {
    /// Folder path as shown in the sidebar, e.g. "API/Users" (case-insensitive).
    folder: String,
    /// Environment to use (by name, case-insensitive). Defaults to the one active in the app.
    #[arg(long = "env", value_name = "NAME")]
    environment: Option<String>,
    /// CSV (header row) or JSON (array of objects) file; one iteration per row.
    #[arg(long, value_name = "FILE")]
    data: Option<PathBuf>,
    /// Number of iterations (ignored when --data is given).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=100_000))]
    iterations: u32,
    /// Delay between requests in milliseconds.
    #[arg(long, value_name = "MS", default_value_t = 0)]
    delay: u64,
    /// Stop at the first failed request.
    #[arg(long)]
    bail: bool,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Reporter::Cli)]
    reporter: Reporter,
    /// Write the report to a file instead of standard output.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// GetCat data directory. Defaults to the one the app uses.
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// Skip TLS certificate verification.
    #[arg(long)]
    insecure: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Reporter {
    Cli,
    Json,
    Junit,
}

/// 参数或数据问题：退出码 2。
struct UsageError(String);

impl<E: std::fmt::Display> From<E> for UsageError {
    fn from(e: E) -> Self {
        UsageError(e.to_string())
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let Command::Run(args) = cli.command;
    match run(args) {
        Ok(code) => code,
        Err(UsageError(msg)) => {
            eprintln!("error: {msg}");
            ExitCode::from(2)
        }
    }
}

fn data_root(arg: Option<PathBuf>) -> Result<PathBuf, UsageError> {
    let root = match arg {
        Some(dir) => dir,
        None => {
            let system = Store::default_root()
                .ok_or_else(|| UsageError("couldn't determine the data directory".into()))?;
            DataLocation::new(system, None).peek()?
        }
    };
    if !root.is_dir() {
        return Err(UsageError(format!(
            "data directory {} does not exist",
            root.display()
        )));
    }
    Ok(root)
}

fn read_data(path: &Path) -> Result<Vec<Vec<getcat_core::model::Variable>>, UsageError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| UsageError(format!("couldn't read {}: {e}", path.display())))?;
    let is_json = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    runner::data::parse(&text, is_json).map_err(|e| UsageError(format!("{}: {e}", path.display())))
}

fn run(args: RunArgs) -> Result<ExitCode, UsageError> {
    let root = data_root(args.data_dir)?;
    let mut loaded = load_all_readonly(&Layout::new(root));
    for err in &loaded.errors {
        eprintln!("warning: skipped {}: {}", err.path.display(), err.message);
    }
    let mut collections = loaded.collections.take().unwrap_or_default();
    let mut sets = loaded.variables.take().unwrap_or_default();
    // 旧版分类数据：只在内存里迁移（应用下次启动会自己迁移并落盘）
    migrate_groups(&mut collections, &mut loaded.requests, &mut sets);

    let folder = runner::find_folder_by_path(&collections, &args.folder)
        .ok_or_else(|| UsageError(format!("folder \"{}\" not found", args.folder)))?;
    if let Some(name) = &args.environment {
        let env = sets
            .environments
            .iter()
            .find(|e| e.name.trim().eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| UsageError(format!("environment \"{name}\" not found")))?;
        sets.active_environment = Some(env.id);
    }
    let data = match &args.data {
        Some(path) => read_data(path)?,
        None => Vec::new(),
    };
    let items = runner::plan_folder(&collections, &loaded.requests, folder);
    let skipped = runner::skipped_non_http(&collections, &loaded.requests, folder);
    if skipped > 0 {
        eprintln!("Skipped {skipped} WebSocket/MCP request(s) (not supported by the runner)");
    }

    let mut settings = loaded.settings.take().unwrap_or_default().request;
    if args.insecure {
        settings.verify_tls = false;
    }
    // 代理里的 {{var}} 与应用一样按全局 + 当前环境展开
    {
        let ctx = sets.context(&[]);
        let mut resolver = Resolver::new(&ctx);
        resolver.resolve_in(&mut settings.proxy.url);
        resolver.resolve_in(&mut settings.proxy.no_proxy);
    }
    let jar = SharedJar::new(loaded.cookies.take().unwrap_or_default());
    jar.set_scope(
        &sets
            .active_environment
            .map(|id| id.to_string())
            .unwrap_or_else(|| GLOBAL_SCOPE.to_string()),
    );
    let clients = http::build_client_set(&settings, Some(&jar));
    let tokens = TokenStore::new(loaded.oauth_tokens.take().unwrap_or_default());

    let opts = RunOptions {
        iterations: args.iterations,
        delay: Duration::from_millis(args.delay),
        stop_on_failure: args.bail,
        data,
    };
    let mut env = RunEnv {
        collections,
        sets,
        clients,
        tokens: Some(tokens),
    };
    // 报告写到标准输出时不再逐条打印，免得混进 JSON / XML
    let live = args.reporter == Reporter::Cli || args.out.is_some();
    let multi = opts.iteration_count() > 1;
    if items.is_empty() {
        eprintln!("warning: folder \"{}\" has no requests", args.folder);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let cancel = AtomicBool::new(false);
    let summary = runtime.block_on(runner::run(&items, &opts, &mut env, &cancel, |event| {
        if let (true, RunEvent::Finished(result)) = (live, &event) {
            print_result(result, multi);
        }
    }));

    let output = match args.reporter {
        Reporter::Cli => None,
        Reporter::Json => Some(report::to_json(&summary)),
        Reporter::Junit => Some(report::to_junit(&summary, &args.folder)),
    };
    match (output, &args.out) {
        (Some(text), Some(path)) => write_report(path, &text)?,
        (Some(text), None) => println!("{text}"),
        // cli 格式的 --out：写一份纯文本摘要
        (None, Some(path)) => write_report(path, &summary_line(&summary))?,
        (None, None) => {}
    }
    if live {
        println!("{}", summary_line(&summary));
    }
    Ok(if summary.failed() == 0 && !summary.cancelled {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn write_report(path: &Path, text: &str) -> Result<(), UsageError> {
    std::fs::write(path, text)
        .map_err(|e| UsageError(format!("couldn't write {}: {e}", path.display())))
}

fn print_result(r: &runner::RequestResult, multi: bool) {
    let mark = if r.passed() { "✓" } else { "✗" };
    let iteration = if multi {
        format!("[{}] ", r.iteration + 1)
    } else {
        String::new()
    };
    let status = r
        .status
        .map(|s| s.to_string())
        .unwrap_or_else(|| "---".into());
    println!(
        "{mark} {iteration}{}  {} {}  {status}  {} ms",
        r.name,
        r.method.as_str(),
        r.url,
        r.duration_ms
    );
    if let Some(err) = &r.error {
        println!("    ✗ {err}");
    }
    for check in report::checks(r).iter().filter(|c| c.failed()) {
        println!(
            "    ✗ {}: {}",
            check.name,
            check.message.as_deref().unwrap_or("")
        );
    }
}

fn summary_line(s: &RunSummary) -> String {
    let mut line = format!(
        "{} requests, {} passed, {} failed ({:.1} s)",
        s.results.len(),
        s.passed(),
        s.failed(),
        s.duration_ms as f64 / 1000.0
    );
    if s.stopped {
        line.push_str(", stopped at the first failure");
    }
    line
}
