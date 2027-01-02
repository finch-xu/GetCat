//! `getcat-cli`：在命令行 / CI 里运行 GetCat 的文件夹。读取与应用相同的数据目录，**从不写入**
//! （坏文件只报告不隔离；运行中提取的变量、刷新的令牌、收到的 cookie 都只留在内存）。
//!
//! 退出码：0 全部通过；1 有请求失败（或被中断）；2 参数 / 数据错误。

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use getcat_core::auth::oauth2::TokenStore;
use getcat_core::cookies::{GLOBAL_SCOPE, SharedJar};
use getcat_core::crypto::{HybridKemKeyPair, decode_b64, vault::TeamSecrets};
use getcat_core::folders::migrate::migrate_groups;
use getcat_core::http;
use getcat_core::mcp_server::{DEFAULT_MAX_BODY_BYTES, McpServer, McpServerConfig};
use getcat_core::mock_server::{DEFAULT_MOCK_PORT, MockRouter, MockServer, MockServerConfig};
use getcat_core::model::{
    IceServerEntry, KeyValue, RequestKind, StunTurnAuthMode, StunTurnSettings, StunTurnTransport,
    Variable, WebRtcMode, WebRtcSettings,
};
use getcat_core::runner::{
    self, LoadTestOptions, RunEnv, RunEvent, RunOptions, RunSummary, loadtest, report,
};
use getcat_core::store::Layout;
use getcat_core::store::Store;
use getcat_core::store::disk::load_all_readonly;
use getcat_core::store::location::DataLocation;
use getcat_core::stun;
use getcat_core::vars::{Resolver, compose_effective_variables};
use getcat_core::webrtc::{self, WebRtcSessionConfig};
use getcat_core::workspace::WorkspaceManager;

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
    /// Probe a STUN or TURN server (Binding, NAT mapping, Allocate, Relay Loopback).
    #[command(visible_alias = "turn")]
    Stun(StunArgs),
    /// Run a headless WebRTC WHIP/WHEP connectivity check (ICE, DTLS, DataChannel).
    #[command(visible_alias = "rtc")]
    Webrtc(WebRtcArgs),
    /// Run a local read-only MCP server over stdio for AI coding agents.
    Mcp(McpArgs),
    /// Run a local read-only HTTP mock server backed by saved requests and examples.
    Mock(MockArgs),
}

#[derive(clap::Args)]
struct RunArgs {
    /// Folder path as shown in the sidebar, e.g. "API/Users" (case-insensitive).
    #[arg(required_unless_present = "request", conflicts_with = "request")]
    folder: Option<String>,
    /// Run a single saved HTTP or unary gRPC request by ULID or name (case-insensitive).
    #[arg(long, value_name = "ID|NAME", conflicts_with = "folder")]
    request: Option<String>,
    /// Environment to use (by name, case-insensitive). Defaults to the one active in the app.
    #[arg(long = "env", value_name = "NAME")]
    environment: Option<String>,
    /// CSV (header row) or JSON (array of objects) file; one iteration per row.
    #[arg(long, value_name = "FILE")]
    data: Option<PathBuf>,
    /// Number of iterations (ignored when --data is given; defaults to 1 in sequential mode).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100_000))]
    iterations: Option<u32>,
    /// Number of concurrent workers (enables load test mode when > 1 or when --duration is set).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=10_000))]
    concurrency: u32,
    /// Load test duration in seconds (enables load test mode).
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..=86_400))]
    duration: Option<u64>,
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
    /// Workspace name (from workspaces.json) or direct path to an external workspace directory.
    #[arg(long, value_name = "NAME|PATH")]
    workspace: Option<String>,
    /// Inject a secret variable at runtime (`KEY=VALUE`, repeatable; never written to disk).
    #[arg(long = "secret", value_name = "KEY=VALUE")]
    secrets: Vec<String>,
    /// Path to a GetCat post-quantum identity key file for decrypting `secrets.shared.enc` in CI.
    /// Can also be provided via the `GETCAT_IDENTITY_KEY` environment variable (base64).
    #[arg(long, value_name = "FILE")]
    identity_file: Option<PathBuf>,
    /// Skip TLS certificate verification.
    #[arg(long)]
    insecure: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Reporter {
    Cli,
    Json,
    Junit,
    Html,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ProbeReporter {
    Cli,
    Json,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliStunTransport {
    Auto,
    Udp,
    Tcp,
    Tls,
}

impl From<CliStunTransport> for StunTurnTransport {
    fn from(v: CliStunTransport) -> Self {
        match v {
            CliStunTransport::Auto => StunTurnTransport::Auto,
            CliStunTransport::Udp => StunTurnTransport::Udp,
            CliStunTransport::Tcp => StunTurnTransport::Tcp,
            CliStunTransport::Tls => StunTurnTransport::Tls,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliStunAuth {
    None,
    Static,
    Rest,
}

impl From<CliStunAuth> for StunTurnAuthMode {
    fn from(v: CliStunAuth) -> Self {
        match v {
            CliStunAuth::None => StunTurnAuthMode::None,
            CliStunAuth::Static => StunTurnAuthMode::Static,
            CliStunAuth::Rest => StunTurnAuthMode::RestSecret,
        }
    }
}

#[derive(clap::Args)]
struct StunArgs {
    /// STUN/TURN URI (e.g. stun:stun.l.google.com:19302 or turn:host:3478?transport=tcp).
    url: String,
    /// Transport override.
    #[arg(long, value_enum, default_value_t = CliStunTransport::Auto)]
    transport: CliStunTransport,
    /// TURN authentication mechanism.
    #[arg(long, value_enum, default_value_t = CliStunAuth::None)]
    auth: CliStunAuth,
    /// Username (or base user for --auth rest).
    #[arg(long, default_value = "")]
    username: String,
    /// Password (for --auth static) or shared secret (for --auth rest).
    #[arg(long, default_value = "")]
    credential: String,
    /// Ephemeral REST credential TTL in seconds.
    #[arg(long, default_value_t = 3600)]
    rest_ttl: u64,
    /// Probe timeout in milliseconds.
    #[arg(long, value_name = "MS", default_value_t = 5000)]
    timeout: u64,
    /// Skip RFC 5780 NAT mapping behavior check.
    #[arg(long)]
    no_nat_check: bool,
    /// Skip TURN CreatePermission / ChannelBind / relay loopback test.
    #[arg(long)]
    no_loopback: bool,
    /// Skip TLS certificate verification on stuns:/turns:.
    #[arg(long)]
    insecure: bool,
    /// Output format.
    #[arg(long, value_enum, default_value_t = ProbeReporter::Cli)]
    reporter: ProbeReporter,
    /// Write the report to a file instead of standard output.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliWebRtcMode {
    Whip,
    Whep,
}

#[derive(clap::Args)]
struct WebRtcArgs {
    /// WHIP or WHEP signaling endpoint URL.
    url: String,
    /// Signaling mode.
    #[arg(long, value_enum, default_value_t = CliWebRtcMode::Whip)]
    mode: CliWebRtcMode,
    /// Bearer token for Authorization header.
    #[arg(long, default_value = "")]
    token: String,
    /// Extra HTTP header (`Key: Value`, repeatable).
    #[arg(long = "header", value_name = "KEY:VALUE")]
    headers: Vec<String>,
    /// ICE server URI (stun:/turn:, repeatable).
    #[arg(long = "ice-server", value_name = "URI")]
    ice_servers: Vec<String>,
    /// Disable SCTP DataChannel negotiation.
    #[arg(long)]
    no_data_channel: bool,
    /// Send a synthetic Opus silence RTP stream (WHIP mode).
    #[arg(long)]
    synthetic_audio: bool,
    /// Send a synthetic VP8 stub RTP stream (WHIP mode).
    #[arg(long)]
    synthetic_video: bool,
    /// Connection timeout in milliseconds.
    #[arg(long, value_name = "MS", default_value_t = 10_000)]
    timeout: u64,
    /// Skip TLS certificate verification.
    #[arg(long)]
    insecure: bool,
    /// Output format.
    #[arg(long, value_enum, default_value_t = ProbeReporter::Cli)]
    reporter: ProbeReporter,
    /// Write the report to a file instead of standard output.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
}

#[derive(clap::Args)]
struct McpArgs {
    /// GetCat data directory. Defaults to the one the app uses.
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// Workspace name (from workspaces.json) or direct path to an external workspace directory.
    #[arg(long, value_name = "NAME|PATH")]
    workspace: Option<String>,
    /// Inject a secret variable at runtime (`KEY=VALUE`, repeatable; never written to disk).
    #[arg(long = "secret", value_name = "KEY=VALUE")]
    secrets: Vec<String>,
    /// Path to a GetCat post-quantum identity key file for decrypting `secrets.shared.enc`.
    /// Can also be provided via the `GETCAT_IDENTITY_KEY` environment variable (base64).
    #[arg(long, value_name = "FILE")]
    identity_file: Option<PathBuf>,
    /// Allow mutating HTTP methods (POST/PUT/PATCH/DELETE) against protected environments.
    #[arg(long)]
    allow_protected: bool,
    /// Enable opt-in workspace authoring tools (upsert_request, create_folder, set_variable, import_collection).
    #[arg(long)]
    allow_write: bool,
    /// Skip TLS certificate verification.
    #[arg(long)]
    insecure: bool,
    /// Maximum response body bytes returned by run_request before truncation.
    #[arg(long, value_name = "BYTES", default_value_t = DEFAULT_MAX_BODY_BYTES)]
    max_body_bytes: usize,
}

#[derive(clap::Args)]
struct MockArgs {
    /// Optional folder path as shown in the sidebar, e.g. "API/Users" (case-insensitive).
    /// When omitted, all saved HTTP requests in the workspace are served.
    folder: Option<String>,
    /// Local port to bind on 127.0.0.1 (0 picks an OS-assigned ephemeral port).
    #[arg(long, default_value_t = DEFAULT_MOCK_PORT)]
    port: u16,
    /// Environment to use (by name, case-insensitive). Defaults to the one active in the app.
    #[arg(long = "env", value_name = "NAME")]
    environment: Option<String>,
    /// GetCat data directory. Defaults to the one the app uses.
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// Workspace name (from workspaces.json) or direct path to an external workspace directory.
    #[arg(long, value_name = "NAME|PATH")]
    workspace: Option<String>,
    /// Disable automatic CORS headers and OPTIONS preflight responses.
    #[arg(long)]
    no_cors: bool,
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
    let res = match cli.command {
        Command::Run(args) => run(args),
        Command::Stun(args) => run_stun(args),
        Command::Webrtc(args) => run_webrtc(args),
        Command::Mcp(args) => run_mcp(args),
        Command::Mock(args) => run_mock(args),
    };
    match res {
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

fn resolve_workspace_layout(
    data_dir: Option<PathBuf>,
    workspace: Option<&str>,
) -> Result<Layout, UsageError> {
    if let Some(spec) = workspace {
        let candidate = PathBuf::from(spec);
        if candidate.is_dir() {
            // Direct path to a standalone/Git workspace directory (common in CI).
            return Ok(Layout::split(candidate.clone(), candidate, true));
        }
        let app_root = data_root(data_dir)?;
        let mgr = WorkspaceManager::new(app_root.clone());
        let reg = mgr
            .peek_registry()
            .map_err(|e| UsageError(format!("couldn't read workspaces registry: {e}")))?
            .ok_or_else(|| UsageError(format!("workspace \"{spec}\" not found")))?;
        let entry = reg
            .find_by_name(spec)
            .ok_or_else(|| UsageError(format!("workspace \"{spec}\" not found")))?;
        let layout = entry.layout(&app_root);
        if !layout.shared_root().is_dir() {
            return Err(UsageError(format!(
                "workspace directory {} does not exist",
                layout.shared_root().display()
            )));
        }
        return Ok(layout);
    }

    let app_root = data_root(data_dir)?;
    let mgr = WorkspaceManager::new(app_root.clone());
    if let Ok(Some(reg)) = mgr.peek_registry()
        && let Some(active) = reg.active()
    {
        let layout = active.layout(&app_root);
        if layout.shared_root().is_dir() {
            return Ok(layout);
        }
    }
    Ok(Layout::new(app_root))
}

fn load_cli_identity(path: Option<&Path>) -> Result<Option<HybridKemKeyPair>, UsageError> {
    if let Some(p) = path {
        let bytes = std::fs::read(p)
            .map_err(|e| UsageError(format!("couldn't read identity {}: {e}", p.display())))?;
        let kp = HybridKemKeyPair::from_secret_bytes(&bytes)
            .or_else(|_| {
                let text = std::str::from_utf8(&bytes).map_err(|e| {
                    getcat_core::crypto::CryptoError::InvalidEncoding(e.to_string())
                })?;
                let decoded = decode_b64(text)?;
                HybridKemKeyPair::from_secret_bytes(&decoded)
            })
            .map_err(|e| UsageError(format!("invalid identity file {}: {e}", p.display())))?;
        return Ok(Some(kp));
    }
    if let Ok(b64) = std::env::var("GETCAT_IDENTITY_KEY")
        && !b64.trim().is_empty()
    {
        let decoded = decode_b64(&b64)
            .map_err(|e| UsageError(format!("invalid GETCAT_IDENTITY_KEY: {e}")))?;
        let kp = HybridKemKeyPair::from_secret_bytes(&decoded)
            .map_err(|e| UsageError(format!("invalid GETCAT_IDENTITY_KEY: {e}")))?;
        return Ok(Some(kp));
    }
    Ok(None)
}

fn parse_cli_secrets(raw: &[String]) -> Result<Vec<Variable>, UsageError> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let Some((k, v)) = item.split_once('=') else {
            return Err(UsageError(format!(
                "invalid --secret \"{item}\": expected KEY=VALUE"
            )));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(UsageError(format!(
                "invalid --secret \"{item}\": key cannot be empty"
            )));
        }
        let mut var = Variable::new(key, v);
        var.secret = true;
        out.push(var);
    }
    Ok(out)
}

fn run(args: RunArgs) -> Result<ExitCode, UsageError> {
    let layout = resolve_workspace_layout(args.data_dir, args.workspace.as_deref())?;
    let mut loaded = load_all_readonly(&layout);
    for err in &loaded.errors {
        eprintln!("warning: skipped {}: {}", err.path.display(), err.message);
    }
    let mut collections = loaded.collections.take().unwrap_or_default();
    let mut sets = loaded.variables.take().unwrap_or_default();
    // 旧版分类数据：只在内存里迁移（应用下次启动会自己迁移并落盘）
    migrate_groups(&mut collections, &mut loaded.requests, &mut sets);

    // Overlay local variable overrides + decrypted team secrets + CLI --secret flags (read-only).
    let local_overrides = loaded.local_overrides.take().unwrap_or_default();
    let team_secrets = if layout.secrets_shared_path().is_file() {
        match load_cli_identity(args.identity_file.as_deref())? {
            Some(identity) => {
                TeamSecrets::load_encrypted(&layout.secrets_shared_path(), None, &identity)
                    .map_err(|e| UsageError(format!("failed to decrypt secrets.shared.enc: {e}")))?
            }
            None => TeamSecrets::default(),
        }
    } else {
        TeamSecrets::default()
    };
    let mut local_secrets = getcat_core::crypto::vault::LocalSecrets::default();
    for secret in parse_cli_secrets(&args.secrets)? {
        local_secrets.set_global(secret.key, secret.value);
    }
    sets =
        compose_effective_variables(&sets, &local_overrides, &local_secrets, &team_secrets, None)
            .sets;

    let (mut items, label) = if let Some(req_spec) = &args.request {
        let trimmed = req_spec.trim();
        let req_id = trimmed.parse::<getcat_core::model::Ulid>().ok();
        let found = loaded
            .requests
            .iter()
            .find(|r| {
                if let Some(id) = req_id {
                    r.id == id
                } else {
                    r.name.trim().eq_ignore_ascii_case(trimmed)
                }
            })
            .ok_or_else(|| UsageError(format!("request \"{req_spec}\" not found")))?;
        let kind = found.draft.resolved_kind();
        if !matches!(kind, RequestKind::Http | RequestKind::Grpc) {
            return Err(UsageError(format!(
                "request \"{}\" is not an HTTP or gRPC request",
                found.name
            )));
        }
        if let Some(stream_kind) = runner::is_grpc_streaming(&found.draft) {
            return Err(UsageError(format!(
                "gRPC streaming method \"{}/{}\" ({}) is not supported by the runner (unary only)",
                found.draft.grpc.service,
                found.draft.grpc.method,
                stream_kind.label()
            )));
        }
        let item = runner::RunItem {
            id: found.id,
            name: found.name.clone(),
            folder: found.folder,
            draft: found.draft.clone(),
        };
        (vec![item], found.name.clone())
    } else {
        let folder_path = args.folder.as_deref().unwrap_or_default();
        let folder = runner::find_folder_by_path(&collections, folder_path)
            .ok_or_else(|| UsageError(format!("folder \"{folder_path}\" not found")))?;
        let items = runner::plan_folder(&collections, &loaded.requests, folder);
        let skipped_total = runner::skipped_non_http(&collections, &loaded.requests, folder);
        let skipped_streaming =
            runner::skipped_grpc_streaming(&collections, &loaded.requests, folder);
        let skipped_other = skipped_total.saturating_sub(skipped_streaming);
        if skipped_other > 0 {
            eprintln!(
                "Skipped {skipped_other} non-HTTP/gRPC request(s) (not supported by the runner)"
            );
        }
        if skipped_streaming > 0 {
            eprintln!(
                "Skipped {skipped_streaming} streaming gRPC request(s) (only unary gRPC is supported by the runner)"
            );
        }
        (items, folder_path.to_string())
    };
    if args.insecure {
        for item in &mut items {
            if item.draft.resolved_kind() == RequestKind::Grpc
                && item.draft.options.verify_tls.is_none()
            {
                item.draft.options.verify_tls = Some(false);
            }
        }
    }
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

    let base_settings = loaded.settings.take().unwrap_or_default().request;
    let ws_overrides = loaded.workspace_overrides.take().unwrap_or_default();
    let shared_defaults = loaded.workspace_meta.as_ref().map(|m| &m.default_request);
    let global_headers = shared_defaults
        .map(|d| d.headers.clone())
        .unwrap_or_default();
    let mut settings = ws_overrides.apply(&base_settings, shared_defaults);
    if args.insecure {
        settings.verify_tls = false;
    }
    // Expand `{{var}}` in workspace/global proxy and DNS settings using global + active environment.
    {
        let ctx = sets.context(&[]);
        let mut resolver = Resolver::new(&ctx);
        settings.resolve_network_variables(&mut resolver);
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

    let mut env = RunEnv {
        collections,
        sets,
        global_headers,
        clients,
        tokens: Some(tokens),
    };
    if items.is_empty() {
        eprintln!("warning: \"{label}\" has no requests");
    }

    let is_load_test = args.concurrency > 1 || args.duration.is_some();
    if is_load_test {
        let item_count = items.len().max(1) as u64;
        let total_requests = match (args.iterations, args.duration) {
            (Some(n), _) => Some((n as u64).saturating_mul(item_count)),
            (None, Some(_)) => None,
            (None, None) => Some((args.concurrency as u64).saturating_mul(item_count)),
        };
        let load_opts = LoadTestOptions {
            concurrency: args.concurrency,
            total_requests,
            duration: args.duration.map(Duration::from_secs),
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let summary = runtime.block_on(Box::pin(runner::run_load_test(
            &items, &load_opts, &env, cancel,
        )))?;

        let rendered = match args.reporter {
            Reporter::Cli => loadtest::format_cli(&summary, &label),
            Reporter::Json => loadtest::to_json(&summary),
            Reporter::Junit => loadtest::to_junit(&summary, &label),
            Reporter::Html => loadtest::to_html(&summary, &label),
        };
        if let Some(path) = &args.out {
            write_report(path, &rendered)?;
            print!("{}", loadtest::format_cli(&summary, &label));
        } else if args.reporter == Reporter::Cli {
            print!("{rendered}");
        } else {
            println!("{rendered}");
        }
        return Ok(if summary.failed == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        });
    }

    let opts = RunOptions {
        iterations: args.iterations.unwrap_or(1),
        delay: Duration::from_millis(args.delay),
        stop_on_failure: args.bail,
        data,
        ..Default::default()
    };
    // 报告写到标准输出时不再逐条打印，免得混进 JSON / XML / HTML
    let live = args.reporter == Reporter::Cli || args.out.is_some();
    let multi = opts.iteration_count() > 1;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let cancel = AtomicBool::new(false);
    let summary = runtime.block_on(Box::pin(runner::run(
        &items,
        &opts,
        &mut env,
        &cancel,
        |event| {
            if let (true, RunEvent::Finished(result)) = (live, &event) {
                print_result(result, multi);
            }
        },
    )));

    let output = match args.reporter {
        Reporter::Cli => None,
        Reporter::Json => Some(report::to_json(&summary)),
        Reporter::Junit => Some(report::to_junit(&summary, &label)),
        Reporter::Html => Some(report::to_html(&summary, &label)),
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

fn run_stun(args: StunArgs) -> Result<ExitCode, UsageError> {
    if args.url.trim().is_empty() {
        return Err(UsageError("STUN/TURN URL cannot be empty".into()));
    }
    let settings = StunTurnSettings {
        transport: args.transport.into(),
        auth_mode: args.auth.into(),
        username: args.username,
        credential: args.credential,
        rest_ttl_secs: args.rest_ttl,
        timeout_ms: args.timeout,
        run_nat_mapping_check: !args.no_nat_check,
        run_relay_loopback: !args.no_loopback,
        extra_servers: Vec::new(),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let res = runtime.block_on(Box::pin(stun::run_probe(
        &args.url,
        &settings,
        !args.insecure,
        None,
    )));
    match res {
        Ok(report) => {
            let text = match args.reporter {
                ProbeReporter::Cli => stun::format_report(&report),
                ProbeReporter::Json => serde_json::to_string_pretty(&report)
                    .map_err(|e| UsageError(format!("JSON serialization failed: {e}")))?,
            };
            if let Some(path) = &args.out {
                write_report(path, &text)?;
            } else {
                println!("{text}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => {
            match args.reporter {
                ProbeReporter::Cli => eprintln!("✗ STUN/TURN probe failed: {err}"),
                ProbeReporter::Json => {
                    let payload = serde_json::json!({
                        "target": args.url,
                        "ok": false,
                        "error": err.to_string(),
                    });
                    let text = serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| format!("{{\"ok\":false,\"error\":\"{err}\"}}"));
                    if let Some(path) = &args.out {
                        write_report(path, &text)?;
                    } else {
                        println!("{text}");
                    }
                }
            }
            Ok(ExitCode::from(1))
        }
    }
}

fn run_webrtc(args: WebRtcArgs) -> Result<ExitCode, UsageError> {
    if args.url.trim().is_empty() {
        return Err(UsageError("WebRTC signaling URL cannot be empty".into()));
    }
    let mut parsed_headers = Vec::new();
    for raw in &args.headers {
        let Some((k, v)) = raw.split_once(':') else {
            return Err(UsageError(format!(
                "invalid --header \"{raw}\": expected KEY:VALUE"
            )));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(UsageError(format!(
                "invalid --header \"{raw}\": header name cannot be empty"
            )));
        }
        parsed_headers.push(KeyValue::new(key, v.trim()));
    }

    let ice_servers = args
        .ice_servers
        .into_iter()
        .filter(|u| !u.trim().is_empty())
        .map(|urls| IceServerEntry {
            urls,
            username: String::new(),
            credential: String::new(),
            enabled: true,
        })
        .collect();

    let mode = match args.mode {
        CliWebRtcMode::Whip => WebRtcMode::Whip,
        CliWebRtcMode::Whep => WebRtcMode::Whep,
    };

    let cfg = WebRtcSessionConfig {
        url: args.url,
        settings: WebRtcSettings {
            mode,
            ice_servers,
            enable_data_channel: !args.no_data_channel,
            synthetic_audio: args.synthetic_audio,
            synthetic_video: args.synthetic_video,
            bearer_token: args.token,
            ..Default::default()
        },
        headers: parsed_headers,
        verify_tls: !args.insecure,
        timeout: Duration::from_millis(args.timeout.clamp(1000, 60_000)),
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let report = runtime.block_on(Box::pin(webrtc::whip_health_check(cfg)));

    let text = match args.reporter {
        ProbeReporter::Cli => {
            let mark = if report.ok { "✓" } else { "✗" };
            let mut out = format!(
                "{mark} {} ({})  {} ms\n",
                report.url,
                report.mode.label(),
                report.handshake_ms
            );
            if let Some(res_url) = &report.resource_url {
                out.push_str(&format!("  Resource: {res_url}\n"));
            }
            if let Some(fp) = &report.local_dtls_fingerprint {
                out.push_str(&format!("  DTLS Fingerprint: {fp}\n"));
            }
            out.push_str(&format!(
                "  DataChannel: {}\n",
                if report.data_channel_open {
                    "open"
                } else {
                    "closed/disabled"
                }
            ));
            if let Some(err) = &report.error {
                out.push_str(&format!("  Error: {err}\n"));
            }
            out
        }
        ProbeReporter::Json => serde_json::to_string_pretty(&report)
            .map_err(|e| UsageError(format!("JSON serialization failed: {e}")))?,
    };
    if let Some(path) = &args.out {
        write_report(path, &text)?;
    } else {
        print!("{text}");
    }

    Ok(if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn run_mcp(args: McpArgs) -> Result<ExitCode, UsageError> {
    let extra_secrets = parse_cli_secrets(&args.secrets)?;
    let config = McpServerConfig {
        data_dir: args.data_dir,
        workspace: args.workspace,
        identity_file: args.identity_file,
        extra_secrets,
        allow_protected: args.allow_protected,
        allow_write: args.allow_write,
        insecure: args.insecure,
        max_body_bytes: args.max_body_bytes,
    };
    let mut server = McpServer::new(config);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = std::io::BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut line = String::new();
    loop {
        line.clear();
        let n = std::io::BufRead::read_line(&mut reader, &mut line)
            .map_err(|e| UsageError(format!("MCP stdin read error: {e}")))?;
        if n == 0 {
            break;
        }
        if let Some(response) = runtime.block_on(Box::pin(server.handle_line(&line))) {
            let mut encoded = serde_json::to_string(&response)
                .map_err(|e| UsageError(format!("MCP JSON encode error: {e}")))?;
            encoded.push('\n');
            std::io::Write::write_all(&mut writer, encoded.as_bytes())
                .and_then(|()| std::io::Write::flush(&mut writer))
                .map_err(|e| UsageError(format!("MCP stdout write error: {e}")))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_mock(args: MockArgs) -> Result<ExitCode, UsageError> {
    let layout = resolve_workspace_layout(args.data_dir, args.workspace.as_deref())?;
    let mut loaded = load_all_readonly(&layout);
    for err in &loaded.errors {
        eprintln!("warning: skipped {}: {}", err.path.display(), err.message);
    }
    let mut collections = loaded.collections.take().unwrap_or_default();
    let mut sets = loaded.variables.take().unwrap_or_default();
    migrate_groups(&mut collections, &mut loaded.requests, &mut sets);

    let local_overrides = loaded.local_overrides.take().unwrap_or_default();
    let local_secrets = getcat_core::crypto::vault::LocalSecrets::default();
    let team_secrets = TeamSecrets::default();
    sets =
        compose_effective_variables(&sets, &local_overrides, &local_secrets, &team_secrets, None)
            .sets;

    let folder_id = match &args.folder {
        Some(folder_path) => {
            let id = runner::find_folder_by_path(&collections, folder_path)
                .ok_or_else(|| UsageError(format!("folder \"{folder_path}\" not found")))?;
            Some(id)
        }
        None => None,
    };

    if let Some(name) = &args.environment {
        let env = sets
            .environments
            .iter()
            .find(|e| e.name.trim().eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| UsageError(format!("environment \"{name}\" not found")))?;
        sets.active_environment = Some(env.id);
    }

    let router = MockRouter::compile(
        &collections,
        &loaded.requests,
        &sets,
        folder_id,
        sets.active_environment,
    );
    let route_count = router.routes().len();
    if route_count == 0 {
        eprintln!("warning: no HTTP mock routes compiled");
    }

    let config = MockServerConfig {
        port: args.port,
        cors: !args.no_cors,
        delay_ms: 0,
        ..MockServerConfig::default()
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    runtime.block_on(Box::pin(async move {
        let (handle, mut hits) = MockServer::start(config, router).await?;
        println!(
            "Mock server listening on {} ({route_count} route(s))",
            handle.url()
        );
        let _ = std::io::Write::flush(&mut std::io::stdout());

        let ctrl_c = tokio::signal::ctrl_c();
        tokio::pin!(ctrl_c);

        loop {
            tokio::select! {
                _ = &mut ctrl_c => {
                    eprintln!("Shutting down mock server...");
                    handle.shutdown().await;
                    break;
                }
                maybe_hit = hits.recv() => {
                    let Some(hit) = maybe_hit else {
                        break;
                    };
                    let matched = hit
                        .matched_request_name
                        .as_deref()
                        .unwrap_or("unmatched");
                    println!(
                        "{} {} -> {} ({matched}) [{} ms]",
                        hit.method, hit.path, hit.status, hit.duration_ms
                    );
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }
            }
        }
        Ok(ExitCode::SUCCESS)
    }))
}

#[cfg(test)]
mod mock_cli_tests {
    use super::*;

    #[test]
    fn mock_subcommand_parses_all_flags_and_defaults() {
        let cli = Cli::try_parse_from([
            "getcat-cli",
            "mock",
            "API/Users",
            "--port",
            "9090",
            "--env",
            "Staging",
            "--data-dir",
            "/tmp/getcat-data",
            "--workspace",
            "Main",
            "--no-cors",
        ])
        .expect("should parse mock args");

        match cli.command {
            Command::Mock(args) => {
                assert_eq!(args.folder.as_deref(), Some("API/Users"));
                assert_eq!(args.port, 9090);
                assert_eq!(args.environment.as_deref(), Some("Staging"));
                assert_eq!(args.data_dir, Some(PathBuf::from("/tmp/getcat-data")));
                assert_eq!(args.workspace.as_deref(), Some("Main"));
                assert!(args.no_cors);
            }
            _ => panic!("expected Command::Mock"),
        }

        let defaults = Cli::try_parse_from(["getcat-cli", "mock"]).expect("defaults");
        match defaults.command {
            Command::Mock(args) => {
                assert!(args.folder.is_none());
                assert_eq!(args.port, DEFAULT_MOCK_PORT);
                assert!(args.environment.is_none());
                assert!(!args.no_cors);
            }
            _ => panic!("expected Command::Mock"),
        }
    }

    #[test]
    fn mock_subcommand_rejects_unknown_folder_without_writing_to_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = MockArgs {
            folder: Some("DoesNotExist".to_string()),
            port: 0,
            environment: None,
            data_dir: Some(dir.path().to_path_buf()),
            workspace: None,
            no_cors: false,
        };
        let err = run_mock(args).expect_err("unknown folder should fail");
        assert!(err.0.contains("not found"), "unexpected error: {}", err.0);
        // Strictly read-only: temp dir must remain completely empty.
        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(entries.is_empty(), "mock command must never write to disk");
    }
}
