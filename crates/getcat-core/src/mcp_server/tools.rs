//! Tool definitions and execution handlers for GetCat's read-only local MCP server.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::auth::oauth2::TokenStore;
use crate::codegen::{self, CodeTarget};
use crate::cookies::{GLOBAL_SCOPE, SharedJar};
use crate::folders::Collections;
use crate::folders::effective::compose_with_globals;
use crate::fuzzy;
use crate::http::{self, HttpResponse, RequestError};
use crate::model::{
    BodyKind, FormValue, KeyValue, Method, PostOp, RequestDraft, RequestKind, SavedRequest, Ulid,
    Variable, VariableSets,
};
use crate::ops::{self, PostReport};
use crate::pipeline;
use crate::runner::{self, RunEnv, RunOptions, report};
use crate::script::{self, ConsoleLevel, ScriptRunOutcome};
use crate::stun;
use crate::vars::Resolver;
use crate::webrtc::{self, WebRtcSessionConfig};

use super::loader::{
    WorkspaceSnapshot, find_request, folder_path_slash, is_mutating_method, list_workspaces,
    load_workspace_snapshot, parse_variable_overrides, request_full_path,
};
use super::redact::{
    REDACTED, build_body_preview, collect_secrets, mask_json, mask_str, redact_auth,
    redact_request_headers, redact_response_headers, redact_secret_field,
    sanitize_auth_for_codegen,
};
use super::{MAX_BODY_BYTES_CAP, MIN_BODY_BYTES_CAP, McpServerConfig};

const DEFAULT_SEARCH_LIMIT: usize = 50;
const MAX_SEARCH_LIMIT: usize = 200;
const MAX_RUN_ITERATIONS: u32 = 100;
const MAX_RUN_DELAY_MS: u64 = 10_000;

/// Returns MCP `tools/list` definitions for all Phase 1 read-only tools.
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_workspaces",
            "description": "List all GetCat workspaces available locally (read-only).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "list_environments",
            "description": "List global variables and environments in a workspace. Secret variable values are always redacted as [REDACTED].",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "search_requests",
            "description": "Search saved requests and folders in a workspace by fuzzy query, folder path, HTTP method, or protocol kind.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "query": { "type": "string", "description": "Fuzzy search query matching request name, folder path, or URL." },
                    "folder": { "type": "string", "description": "Filter to requests inside this folder path (e.g. \"API/Users\")." },
                    "method": { "type": "string", "description": "Filter by HTTP method (GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS)." },
                    "kind": { "type": "string", "description": "Filter by request kind (http, websocket, mcp, diagnostics, grpc, socketio, mqtt, stun_turn, webrtc)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT, "default": DEFAULT_SEARCH_LIMIT }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "get_request",
            "description": "Get the sanitized definition of a saved request by ID or folder path. Hardcoded secrets and sensitive headers are redacted; pure {{var}} references stay visible.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "id": { "type": "string", "description": "Saved request ULID." },
                    "path": { "type": "string", "description": "Folder path plus request name (e.g. \"API/Users/List Users\") or unique request name." },
                    "include_inherited": { "type": "boolean", "default": true, "description": "Include effective folder-inherited base URL, headers, and auth preview." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "generate_code",
            "description": "Generate sanitized client code (curl, curl_windows, httpie, javascript_fetch, node_axios, python, go, rust, java, swift, powershell, mcp_json, claude_cli) for a saved request without exposing secrets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "id": { "type": "string", "description": "Saved request ULID." },
                    "path": { "type": "string", "description": "Folder path plus request name or unique request name." },
                    "target": {
                        "type": "string",
                        "enum": [
                            "curl",
                            "curl_windows",
                            "httpie",
                            "javascript_fetch",
                            "node_axios",
                            "python",
                            "go",
                            "rust",
                            "java",
                            "swift",
                            "powershell",
                            "mcp_json",
                            "claude_cli"
                        ],
                        "default": "curl"
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "run_request",
            "description": "Execute a saved HTTP request using GetCat's engine (folder inheritance, variables, auth, pre/post ops, QuickJS scripts, assertions). Secrets stay local and are redacted in the response.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "id": { "type": "string", "description": "Saved request ULID." },
                    "path": { "type": "string", "description": "Folder path plus request name or unique request name." },
                    "environment": { "type": "string", "description": "Optional environment name (case-insensitive)." },
                    "variables": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional in-memory variable overrides." },
                    "max_body_bytes": { "type": "integer", "minimum": MIN_BODY_BYTES_CAP, "maximum": MAX_BODY_BYTES_CAP }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "run_folder",
            "description": "Run all HTTP requests in a folder (including subfolders in sidebar order) in memory and return a secret-masked summary report.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "folder": { "type": "string", "description": "Folder path as shown in the sidebar (e.g. \"API/Users\")." },
                    "environment": { "type": "string", "description": "Optional environment name (case-insensitive)." },
                    "iterations": { "type": "integer", "minimum": 1, "maximum": MAX_RUN_ITERATIONS, "default": 1 },
                    "delay_ms": { "type": "integer", "minimum": 0, "maximum": MAX_RUN_DELAY_MS, "default": 0 },
                    "stop_on_failure": { "type": "boolean", "default": false },
                    "variables": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional in-memory variable overrides." }
                },
                "required": ["folder"],
                "additionalProperties": false
            }
        },
        {
            "name": "probe_network",
            "description": "Run a saved STUN/TURN or WebRTC WHIP/WHEP diagnostic request from the workspace (arbitrary URLs are not accepted).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "id": { "type": "string", "description": "Saved request ULID." },
                    "path": { "type": "string", "description": "Folder path plus request name or unique request name." },
                    "environment": { "type": "string", "description": "Optional environment name (case-insensitive)." }
                },
                "additionalProperties": false
            }
        }
    ])
}

/// Returns true if `name` is one of the registered tools.
pub fn is_known_tool(name: &str) -> bool {
    matches!(
        name,
        "list_workspaces"
            | "list_environments"
            | "search_requests"
            | "get_request"
            | "generate_code"
            | "run_request"
            | "run_folder"
            | "probe_network"
    )
}

/// Dispatches an MCP `tools/call` invocation.
/// Returns `Ok(payload)` for successful execution or `Err(message)` for domain/runtime failures
/// (which the caller encodes as MCP `isError: true`).
pub async fn call_tool(
    config: &McpServerConfig,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    match name {
        "list_workspaces" => tool_list_workspaces(config),
        "list_environments" => tool_list_environments(config, args),
        "search_requests" => tool_search_requests(config, args),
        "get_request" => tool_get_request(config, args),
        "generate_code" => tool_generate_code(config, args),
        "run_request" => tool_run_request(config, args).await,
        "run_folder" => tool_run_folder(config, args).await,
        "probe_network" => tool_probe_network(config, args).await,
        _ => Err(format!("unknown tool: {name}")),
    }
}

pub(crate) fn build_workspaces_json(config: &McpServerConfig) -> Result<Value, String> {
    let workspaces = list_workspaces(config)?;
    Ok(json!({ "workspaces": workspaces }))
}

pub(crate) fn build_environments_json(
    config: &McpServerConfig,
    workspace: Option<&str>,
) -> Result<Value, String> {
    let snapshot = load_workspace_snapshot(config, workspace)?;
    let active_env_id = snapshot.sets.active_environment;
    let active_env_name = active_env_id
        .and_then(|id| snapshot.sets.environments.iter().find(|e| e.id == id))
        .map(|e| e.name.clone());

    let globals: Vec<Value> = snapshot
        .sets
        .globals
        .iter()
        .map(sanitize_variable)
        .collect();
    let environments: Vec<Value> = snapshot
        .sets
        .environments
        .iter()
        .map(|env| {
            let vars: Vec<Value> = env.variables.iter().map(sanitize_variable).collect();
            json!({
                "id": env.id.to_string(),
                "name": env.name,
                "active": active_env_id == Some(env.id),
                "protected": env.protected,
                "variables": vars,
            })
        })
        .collect();

    let mut out = json!({
        "workspace": snapshot.workspace_name,
        "active_environment": active_env_name,
        "globals": globals,
        "environments": environments,
    });
    if !snapshot.warnings.is_empty() {
        out["warnings"] = json!(snapshot.warnings);
    }
    Ok(out)
}

pub(crate) fn build_requests_index_json(
    config: &McpServerConfig,
    workspace: Option<&str>,
    query: Option<&str>,
    folder_filter: Option<&str>,
    method_filter: Option<&str>,
    kind_filter: Option<&str>,
    limit: usize,
) -> Result<Value, String> {
    let snapshot = load_workspace_snapshot(config, workspace)?;
    let limit = limit.clamp(1, MAX_SEARCH_LIMIT);

    let folder_root = match folder_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(f) => Some(
            runner::find_folder_by_path(&snapshot.collections, f)
                .ok_or_else(|| format!("folder \"{f}\" not found"))?,
        ),
        None => None,
    };
    let allowed_folders: Option<std::collections::HashSet<Ulid>> = folder_root.map(|root| {
        let mut set = std::collections::HashSet::new();
        set.insert(root);
        for d in snapshot.collections.descendants(root) {
            set.insert(d);
        }
        set
    });

    let method_wanted = method_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(Method::parse);
    if method_filter.is_some_and(|s| !s.trim().is_empty()) && method_wanted.is_none() {
        return Err(format!(
            "invalid method filter: {}",
            method_filter.unwrap_or_default()
        ));
    }

    let kind_wanted = match kind_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => Some(parse_request_kind(k).ok_or_else(|| format!("invalid kind filter: {k}"))?),
        None => None,
    };

    let query_trimmed = query.map(str::trim).unwrap_or("");
    let mut matches: Vec<(u32, String, &SavedRequest)> = Vec::new();
    for req in &snapshot.requests {
        if let Some(allowed) = &allowed_folders
            && !req.folder.is_some_and(|fid| allowed.contains(&fid))
        {
            continue;
        }
        let kind = req.draft.resolved_kind();
        if let Some(wanted) = kind_wanted
            && kind != wanted
        {
            continue;
        }
        if let Some(wanted) = method_wanted
            && (!kind.is_http() || req.draft.method != wanted)
        {
            continue;
        }
        let folder_path = folder_path_slash(&snapshot.collections, req.folder);
        let full_path = request_full_path(&snapshot.collections, req);
        let score = if query_trimmed.is_empty() {
            0
        } else {
            let haystack = format!("{full_path} {}", req.draft.url);
            let Some(m) = fuzzy::score(query_trimmed, &haystack) else {
                continue;
            };
            m.score
        };
        matches.push((score, folder_path, req));
    }

    matches.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
            .then_with(|| a.2.name.to_lowercase().cmp(&b.2.name.to_lowercase()))
    });

    let total = matches.len();
    let requests_out: Vec<Value> = matches
        .into_iter()
        .take(limit)
        .map(|(_, folder_path, req)| {
            let chain = snapshot.collections.chain(req.folder);
            let secrets = collect_secrets(&snapshot.sets, &chain, &config.extra_secrets);
            let kind = req.draft.resolved_kind();
            json!({
                "id": req.id.to_string(),
                "name": req.name,
                "folder_path": folder_path,
                "kind": request_kind_label(kind),
                "method": if kind.is_http() { Some(req.draft.method.as_str()) } else { None },
                "url": mask_str(&req.draft.url, &secrets),
            })
        })
        .collect();

    let mut folders: Vec<String> = snapshot
        .collections
        .folders
        .iter()
        .map(|f| folder_path_slash(&snapshot.collections, Some(f.id)))
        .collect();
    folders.sort_by_key(|a| a.to_lowercase());
    folders.dedup();

    Ok(json!({
        "workspace": snapshot.workspace_name,
        "total": total,
        "returned": requests_out.len(),
        "folders": folders,
        "requests": requests_out,
    }))
}

pub(crate) fn build_request_detail_json(
    config: &McpServerConfig,
    workspace: Option<&str>,
    id: Option<&str>,
    path: Option<&str>,
    include_inherited: bool,
) -> Result<Value, String> {
    let snapshot = load_workspace_snapshot(config, workspace)?;
    let req = find_request(&snapshot.collections, &snapshot.requests, id, path)?;
    Ok(serialize_request_sanitized(
        &snapshot,
        req,
        include_inherited,
        &config.extra_secrets,
    ))
}

fn tool_list_workspaces(config: &McpServerConfig) -> Result<Value, String> {
    build_workspaces_json(config)
}

fn tool_list_environments(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let workspace = str_arg(args, "workspace");
    build_environments_json(config, workspace)
}

fn tool_search_requests(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_SEARCH_LIMIT);
    build_requests_index_json(
        config,
        str_arg(args, "workspace"),
        str_arg(args, "query"),
        str_arg(args, "folder"),
        str_arg(args, "method"),
        str_arg(args, "kind"),
        limit,
    )
}

fn tool_get_request(config: &McpServerConfig, args: &Map<String, Value>) -> Result<Value, String> {
    let include_inherited = args
        .get("include_inherited")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    build_request_detail_json(
        config,
        str_arg(args, "workspace"),
        str_arg(args, "id"),
        str_arg(args, "path"),
        include_inherited,
    )
}

fn tool_generate_code(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let snapshot = load_workspace_snapshot(config, str_arg(args, "workspace"))?;
    let req = find_request(
        &snapshot.collections,
        &snapshot.requests,
        str_arg(args, "id"),
        str_arg(args, "path"),
    )?;
    let target_str = str_arg(args, "target").unwrap_or("curl");
    let target = parse_code_target(target_str)
        .ok_or_else(|| format!("unsupported target \"{target_str}\""))?;

    let chain = snapshot.collections.chain(req.folder);
    let secrets = collect_secrets(&snapshot.sets, &chain, &config.extra_secrets);
    let (mut effective, _) = compose_with_globals(
        req.draft.clone(),
        &snapshot.global_headers,
        &snapshot.collections.config_chain(req.folder),
    );
    sanitize_draft_for_codegen(&mut effective, &secrets);

    let code = codegen::generate_named(
        &effective,
        Some(&req.name),
        &snapshot.settings.disabled_default_headers,
        target,
    )
    .map_err(|e| e.to_string())?;
    let code = mask_str(&code, &secrets);

    Ok(json!({
        "id": req.id.to_string(),
        "name": req.name,
        "target": target_str,
        "language": target.editor_language(),
        "code": code,
    }))
}

async fn tool_run_request(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let mut snapshot = load_workspace_snapshot(config, str_arg(args, "workspace"))?;
    let req = find_request(
        &snapshot.collections,
        &snapshot.requests,
        str_arg(args, "id"),
        str_arg(args, "path"),
    )?
    .clone();

    let kind = req.draft.resolved_kind();
    if !kind.is_http() {
        return Err(match kind {
            RequestKind::StunTurn | RequestKind::WebRtc => format!(
                "request \"{}\" is a {} diagnostic; use probe_network instead",
                req.name,
                request_kind_label(kind)
            ),
            other => format!(
                "request \"{}\" has kind \"{}\" which is not supported by run_request (HTTP only)",
                req.name,
                request_kind_label(other)
            ),
        });
    }

    select_environment(&mut snapshot.sets, str_arg(args, "environment"))?;
    let overlay = parse_variable_overrides(args.get("variables"));
    let max_body_bytes = args
        .get("max_body_bytes")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(MIN_BODY_BYTES_CAP, MAX_BODY_BYTES_CAP))
        .unwrap_or_else(|| config.effective_max_body_bytes());

    let chain = snapshot.collections.chain(req.folder);
    let (effective, sources) = compose_with_globals(
        req.draft.clone(),
        &snapshot.global_headers,
        &snapshot.collections.config_chain(req.folder),
    );

    if let Some(env_name) = protected_env_block(&snapshot.sets, effective.method, config) {
        return Err(format!(
            "blocked mutating {} request against protected environment \"{env_name}\" (pass --allow-protected to override)",
            effective.method.as_str()
        ));
    }

    let pre_scripts = sources.effective_pre_scripts(&effective.pre_script);
    let post_scripts = sources.effective_post_scripts(&effective.post_script);

    let mut secrets = collect_secrets(&snapshot.sets, &chain, &config.extra_secrets);
    let prepared = pipeline::prepare_send_with_scripts(
        effective,
        &pre_scripts,
        &snapshot.sets,
        &chain,
        snapshot.sets.active_environment,
        &overlay,
        None,
    );

    let mut draft = prepared.resolved.draft;
    let post_ops: Vec<PostOp> = std::mem::take(&mut draft.post_ops);
    let mut pre_outcomes = prepared.pre_results;
    let mut pre_script_outcomes = prepared.pre_scripts;
    let mut post_outcomes;
    let mut post_script_outcomes = Vec::new();

    let mut status: Option<u16> = None;
    let mut status_text: Option<String> = None;
    let mut http_version: Option<String> = None;
    let mut duration_ms: u64 = 0;
    let mut ttfb_ms: Option<u64> = None;
    let mut body_len: Option<u64> = None;
    let mut content_type: Option<String> = None;
    let mut headers_json: Vec<Value> = Vec::new();
    let mut body_json = Value::Null;
    let mut error_msg: Option<String> = None;
    let mut resolved_url = draft.url.clone();

    if let Some(err) = prepared.pre_script_error {
        error_msg = Some(RequestError::PreScript(err).to_string());
        post_outcomes = ops::skip_all(&post_ops).results;
    } else {
        match http::prepare(&draft) {
            Err(e) => {
                error_msg = Some(e.to_string());
                post_outcomes = ops::skip_all(&post_ops).results;
            }
            Ok(mut http_req) => {
                if let Some(next) = prepared.next {
                    snapshot.sets = next;
                }
                resolved_url = http_req.url.to_string();

                let mut settings = snapshot.settings.clone();
                {
                    let ctx = snapshot.sets.context(&chain);
                    let mut resolver = Resolver::new(&ctx);
                    resolver.resolve_in(&mut settings.proxy.url);
                    resolver.resolve_in(&mut settings.proxy.no_proxy);
                }
                let jar = SharedJar::new(snapshot.cookies);
                jar.set_scope(
                    &snapshot
                        .sets
                        .active_environment
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| GLOBAL_SCOPE.to_string()),
                );
                let clients = http::build_client_set(&settings, Some(&jar));
                http_req.tokens = Some(TokenStore::new(snapshot.oauth_tokens));

                match clients.select(&http_req.url) {
                    Err(e) => {
                        error_msg = Some(e.to_string());
                        post_outcomes = ops::skip_all(&post_ops).results;
                    }
                    Ok(client_group) => {
                        let client = client_group.get(draft.options.client_key());
                        let sent = Instant::now();
                        let outcome = http::execute(&client, http_req, None).await;
                        duration_ms = sent.elapsed().as_millis() as u64;
                        match outcome {
                            Ok(HttpResponse { meta, body }) => {
                                status = Some(meta.status);
                                status_text = Some(meta.status_text.clone());
                                http_version = meta.http_version.clone();
                                ttfb_ms = meta.ttfb.map(|d| d.as_millis() as u64);
                                body_len = Some(meta.body_len);
                                content_type = meta.content_type.clone();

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
                                        &snapshot.sets,
                                        &chain,
                                        snapshot.sets.active_environment,
                                        &overlay,
                                        None,
                                    );
                                    report.script_outcomes = script_report.outcomes;
                                    report.script_mutations = script_report.mutations;
                                }
                                ops::apply_extracted(&mut report, &mut snapshot.sets, &chain);
                                post_outcomes = report.results;
                                post_script_outcomes = report.script_outcomes;

                                secrets.extend(collect_secrets(
                                    &snapshot.sets,
                                    &chain,
                                    &config.extra_secrets,
                                ));
                                secrets
                                    .sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
                                secrets.dedup();

                                headers_json = redact_response_headers(&meta.headers, &secrets);
                                let preview_bytes =
                                    body.memory().unwrap_or_else(|| body.head(max_body_bytes));
                                body_json = build_body_preview(
                                    preview_bytes,
                                    meta.body_len,
                                    meta.content_type.as_deref(),
                                    max_body_bytes,
                                    &secrets,
                                );
                            }
                            Err(e) => {
                                error_msg = Some(e.to_string());
                                post_outcomes = ops::skip_all(&post_ops).results;
                            }
                        }
                    }
                }
            }
        }
    }

    secrets.extend(collect_secrets(
        &snapshot.sets,
        &chain,
        &config.extra_secrets,
    ));
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();

    let script_logs = collect_script_logs(&pre_script_outcomes, &post_script_outcomes, &secrets);
    let mut run_result = runner::RequestResult {
        iteration: 0,
        id: req.id,
        name: req.name.clone(),
        method: draft.method,
        url: resolved_url.clone(),
        status,
        duration_ms,
        body_len,
        error: error_msg.clone(),
        pre: std::mem::take(&mut pre_outcomes),
        post: std::mem::take(&mut post_outcomes),
        pre_scripts: std::mem::take(&mut pre_script_outcomes),
        post_scripts: std::mem::take(&mut post_script_outcomes),
    };
    let passed = run_result.passed();
    let mut checks_json = serde_json::to_value(report::checks(&run_result)).unwrap_or(json!([]));
    mask_json(&mut checks_json, &secrets);

    run_result.url = mask_str(&run_result.url, &secrets);
    if let Some(ref mut err) = error_msg {
        *err = mask_str(err, &secrets);
    }

    let mut payload = json!({
        "id": req.id.to_string(),
        "name": req.name,
        "folder_path": folder_path_slash(&snapshot.collections, req.folder),
        "method": draft.method.as_str(),
        "url": run_result.url,
        "environment": active_env_name(&snapshot.sets),
        "status": status,
        "status_text": status_text,
        "http_version": http_version,
        "duration_ms": duration_ms,
        "ttfb_ms": ttfb_ms,
        "body_len": body_len,
        "content_type": content_type,
        "headers": headers_json,
        "body": body_json,
        "passed": passed,
        "error": error_msg,
        "checks": checks_json,
        "script_logs": script_logs,
    });
    mask_json(&mut payload, &secrets);
    Ok(payload)
}

async fn tool_run_folder(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let folder_arg = str_arg(args, "folder")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "\"folder\" is required".to_string())?;
    let mut snapshot = load_workspace_snapshot(config, str_arg(args, "workspace"))?;
    select_environment(&mut snapshot.sets, str_arg(args, "environment"))?;

    let folder_id = runner::find_folder_by_path(&snapshot.collections, folder_arg)
        .ok_or_else(|| format!("folder \"{folder_arg}\" not found"))?;
    let items = runner::plan_folder(&snapshot.collections, &snapshot.requests, folder_id);
    let skipped = runner::skipped_non_http(&snapshot.collections, &snapshot.requests, folder_id);

    if let Some(env) = snapshot.sets.active_env()
        && env.protected
        && !config.allow_protected
        && let Some(item) = items.iter().find(|it| is_mutating_method(it.draft.method))
    {
        return Err(format!(
            "blocked folder run containing mutating {} request \"{}\" against protected environment \"{}\" (pass --allow-protected to override)",
            item.draft.method.as_str(),
            item.name,
            env.name
        ));
    }

    let iterations = args
        .get("iterations")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).clamp(1, MAX_RUN_ITERATIONS))
        .unwrap_or(1);
    let delay_ms = args
        .get("delay_ms")
        .and_then(Value::as_u64)
        .map(|n| n.min(MAX_RUN_DELAY_MS))
        .unwrap_or(0);
    let stop_on_failure = args
        .get("stop_on_failure")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let overlay = parse_variable_overrides(args.get("variables"));
    let data = if overlay.is_empty() {
        Vec::new()
    } else {
        vec![overlay; iterations as usize]
    };

    let mut settings = snapshot.settings.clone();
    {
        let ctx = snapshot.sets.context(&[]);
        let mut resolver = Resolver::new(&ctx);
        resolver.resolve_in(&mut settings.proxy.url);
        resolver.resolve_in(&mut settings.proxy.no_proxy);
    }
    let jar = SharedJar::new(snapshot.cookies);
    jar.set_scope(
        &snapshot
            .sets
            .active_environment
            .map(|id| id.to_string())
            .unwrap_or_else(|| GLOBAL_SCOPE.to_string()),
    );
    let clients = http::build_client_set(&settings, Some(&jar));
    let tokens = TokenStore::new(snapshot.oauth_tokens);

    let mut secrets = collect_secrets(&snapshot.sets, &[], &config.extra_secrets);
    for item in &items {
        let chain = snapshot.collections.chain(item.folder);
        secrets.extend(collect_secrets(
            &snapshot.sets,
            &chain,
            &config.extra_secrets,
        ));
    }

    let opts = RunOptions {
        iterations,
        delay: Duration::from_millis(delay_ms),
        stop_on_failure,
        data,
    };
    let mut env = RunEnv {
        collections: snapshot.collections,
        sets: snapshot.sets,
        global_headers: snapshot.global_headers,
        clients,
        tokens: Some(tokens),
    };
    let cancel = AtomicBool::new(false);
    let summary = runner::run(&items, &opts, &mut env, &cancel, |_| {}).await;

    for item in &items {
        let chain = env.collections.chain(item.folder);
        secrets.extend(collect_secrets(&env.sets, &chain, &config.extra_secrets));
    }
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();

    let mut payload: Value = serde_json::from_str(&report::to_json(&summary))
        .map_err(|e| format!("failed to serialize run report: {e}"))?;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("folder".to_string(), Value::String(folder_arg.to_string()));
        obj.insert("environment".to_string(), json!(active_env_name(&env.sets)));
        obj.insert("skipped_non_http".to_string(), json!(skipped));
    }
    mask_json(&mut payload, &secrets);
    Ok(payload)
}

async fn tool_probe_network(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let mut snapshot = load_workspace_snapshot(config, str_arg(args, "workspace"))?;
    let req = find_request(
        &snapshot.collections,
        &snapshot.requests,
        str_arg(args, "id"),
        str_arg(args, "path"),
    )?
    .clone();
    select_environment(&mut snapshot.sets, str_arg(args, "environment"))?;

    let chain = snapshot.collections.chain(req.folder);
    let mut secrets = collect_secrets(&snapshot.sets, &chain, &config.extra_secrets);
    let kind = req.draft.resolved_kind();

    match kind {
        RequestKind::StunTurn => {
            let mut url = req.draft.url.clone();
            let mut st = req.draft.stun_turn.clone();
            {
                let ctx = snapshot.sets.context(&chain);
                let mut resolver = Resolver::new(&ctx);
                resolver.resolve_in(&mut url);
                resolver.resolve_in(&mut st.username);
                resolver.resolve_in(&mut st.credential);
            }
            if !st.credential.is_empty() {
                secrets.push(st.credential.clone());
            }
            secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
            secrets.dedup();
            let verify_tls = snapshot.settings.verify_tls;
            let report = stun::run_probe(&url, &st, verify_tls, None)
                .await
                .map_err(|e| mask_str(&e.to_string(), &secrets))?;
            let mut payload = serde_json::to_value(&report)
                .map_err(|e| format!("failed to serialize STUN/TURN report: {e}"))?;
            mask_json(&mut payload, &secrets);
            Ok(json!({
                "id": req.id.to_string(),
                "name": req.name,
                "kind": "stun_turn",
                "report": payload,
            }))
        }
        RequestKind::WebRtc => {
            let mut url = req.draft.url.clone();
            let mut ws_settings = req.draft.webrtc.clone();
            let mut headers = req.draft.headers.clone();
            {
                let ctx = snapshot.sets.context(&chain);
                let mut resolver = Resolver::new(&ctx);
                resolver.resolve_in(&mut url);
                resolver.resolve_in(&mut ws_settings.bearer_token);
                for ice in &mut ws_settings.ice_servers {
                    resolver.resolve_in(&mut ice.urls);
                    resolver.resolve_in(&mut ice.username);
                    resolver.resolve_in(&mut ice.credential);
                    if !ice.credential.is_empty() {
                        secrets.push(ice.credential.clone());
                    }
                }
                for h in &mut headers {
                    resolver.resolve_in(&mut h.key);
                    resolver.resolve_in(&mut h.value);
                }
            }
            if !ws_settings.bearer_token.is_empty() {
                secrets.push(ws_settings.bearer_token.clone());
            }
            secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
            secrets.dedup();
            let cfg = WebRtcSessionConfig {
                url,
                settings: ws_settings,
                headers,
                verify_tls: snapshot.settings.verify_tls,
                timeout: Duration::from_secs(snapshot.settings.timeout_secs.clamp(1, 60)),
            };
            let report = webrtc::whip_health_check(cfg).await;
            let mut payload = serde_json::to_value(&report)
                .map_err(|e| format!("failed to serialize WebRTC report: {e}"))?;
            mask_json(&mut payload, &secrets);
            Ok(json!({
                "id": req.id.to_string(),
                "name": req.name,
                "kind": "webrtc",
                "report": payload,
            }))
        }
        other => Err(format!(
            "request \"{}\" has kind \"{}\"; probe_network only supports saved stun_turn or webrtc requests",
            req.name,
            request_kind_label(other)
        )),
    }
}

fn sanitize_variable(v: &Variable) -> Value {
    let mut obj = Map::new();
    obj.insert("key".to_string(), Value::String(v.key.clone()));
    obj.insert(
        "value".to_string(),
        Value::String(if v.secret {
            REDACTED.to_string()
        } else {
            v.value.clone()
        }),
    );
    obj.insert("enabled".to_string(), Value::Bool(v.enabled));
    obj.insert("secret".to_string(), Value::Bool(v.secret));
    if !v.description.is_empty() {
        obj.insert(
            "description".to_string(),
            Value::String(v.description.clone()),
        );
    }
    Value::Object(obj)
}

fn serialize_request_sanitized(
    snapshot: &WorkspaceSnapshot,
    req: &SavedRequest,
    include_inherited: bool,
    extra_secrets: &[Variable],
) -> Value {
    let chain = snapshot.collections.chain(req.folder);
    let secrets = collect_secrets(&snapshot.sets, &chain, extra_secrets);
    let kind = req.draft.resolved_kind();

    let (effective, sources) = compose_with_globals(
        req.draft.clone(),
        &snapshot.global_headers,
        &snapshot.collections.config_chain(req.folder),
    );
    let effective_url_preview = include_inherited.then(|| mask_str(&effective.url, &secrets));

    let body = sanitize_body(&req.draft.body, &secrets);
    let pre_ops = sanitize_pre_ops(&req.draft.pre_ops, &secrets);
    let post_ops = sanitize_post_ops(&req.draft.post_ops, &secrets);

    let mut out = json!({
        "id": req.id.to_string(),
        "name": req.name,
        "folder_path": folder_path_slash(&snapshot.collections, req.folder),
        "kind": request_kind_label(kind),
        "method": req.draft.method.as_str(),
        "url": mask_str(&req.draft.url, &secrets),
        "path_params": sanitize_kv_list(&req.draft.path_params, &secrets),
        "params": sanitize_kv_list(&req.draft.params, &secrets),
        "headers": redact_request_headers(&req.draft.headers, &secrets),
        "auth": redact_auth(&req.draft.auth),
        "body": body,
        "pre_ops": pre_ops,
        "post_ops": post_ops,
        "pre_script": {
            "enabled": req.draft.pre_script.enabled,
            "code": mask_str(&req.draft.pre_script.code, &secrets),
        },
        "post_script": {
            "enabled": req.draft.post_script.enabled,
            "code": mask_str(&req.draft.post_script.code, &secrets),
        },
    });

    if include_inherited {
        let obj = out.as_object_mut();
        if let Some(obj) = obj {
            obj.insert(
                "effective_url_preview".to_string(),
                json!(effective_url_preview),
            );
            obj.insert(
                "effective_headers".to_string(),
                Value::Array(redact_request_headers(&effective.headers, &secrets)),
            );
            obj.insert("effective_auth".to_string(), redact_auth(&effective.auth));
            obj.insert(
                "inherited_auth_from".to_string(),
                json!(
                    sources
                        .auth_from
                        .and_then(|fid| snapshot.collections.get(fid).map(|f| f.name.clone()))
                ),
            );
        }
    }

    if let Some(extra) = protocol_summary(&req.draft, &secrets)
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("protocol".to_string(), extra);
    }

    out
}

fn protocol_summary(draft: &RequestDraft, secrets: &[String]) -> Option<Value> {
    match draft.resolved_kind() {
        RequestKind::Grpc => Some(json!({
            "service": draft.grpc.service,
            "method": draft.grpc.method,
            "message": mask_str(&draft.grpc.message, secrets),
            "use_reflection": draft.grpc.use_reflection,
            "use_tls": draft.grpc.use_tls,
            "timeout_ms": draft.grpc.timeout_ms,
        })),
        RequestKind::WebSocket => Some(json!({
            "message_templates": draft.ws_messages.len(),
        })),
        RequestKind::StunTurn => Some(json!({
            "transport": draft.stun_turn.transport,
            "auth_mode": draft.stun_turn.auth_mode,
            "username": draft.stun_turn.username,
            "credential": redact_secret_field(&draft.stun_turn.credential),
            "timeout_ms": draft.stun_turn.timeout_ms,
        })),
        RequestKind::WebRtc => Some(json!({
            "mode": draft.webrtc.mode,
            "enable_data_channel": draft.webrtc.enable_data_channel,
            "synthetic_audio": draft.webrtc.synthetic_audio,
            "synthetic_video": draft.webrtc.synthetic_video,
            "bearer_token": redact_secret_field(&draft.webrtc.bearer_token),
            "ice_servers": draft.webrtc.ice_servers.iter().map(|s| json!({
                "urls": mask_str(&s.urls, secrets),
                "username": s.username,
                "credential": redact_secret_field(&s.credential),
                "enabled": s.enabled,
            })).collect::<Vec<_>>(),
        })),
        _ => None,
    }
}

fn sanitize_kv_list(list: &[KeyValue], secrets: &[String]) -> Vec<Value> {
    list.iter()
        .map(|kv| {
            json!({
                "key": kv.key,
                "value": mask_str(&kv.value, secrets),
                "enabled": kv.enabled,
                "description": mask_str(&kv.description, secrets),
            })
        })
        .collect()
}

fn sanitize_body(body: &BodyKind, secrets: &[String]) -> Value {
    match body {
        BodyKind::None => json!({ "kind": "none" }),
        BodyKind::Raw { format, text } => json!({
            "kind": "raw",
            "format": format,
            "text": mask_str(text, secrets),
        }),
        BodyKind::FormData { fields } => json!({
            "kind": "form_data",
            "fields": fields.iter().map(|f| {
                let value = match &f.value {
                    FormValue::Text { value } => json!({ "kind": "text", "value": mask_str(value, secrets) }),
                    FormValue::File { path, content_type } => json!({
                        "kind": "file",
                        "path": path.display().to_string(),
                        "content_type": content_type,
                    }),
                };
                json!({ "key": f.key, "enabled": f.enabled, "value": value })
            }).collect::<Vec<_>>(),
        }),
        BodyKind::FormUrlEncoded { fields } => json!({
            "kind": "form_url_encoded",
            "fields": sanitize_kv_list(fields, secrets),
        }),
        BodyKind::Binary { path, content_type } => json!({
            "kind": "binary",
            "path": path.display().to_string(),
            "content_type": content_type,
        }),
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => json!({
            "kind": "graphql",
            "operation_name": operation_name,
            "query": mask_str(query, secrets),
            "variables": mask_str(variables, secrets),
        }),
    }
}

fn sanitize_pre_ops(ops: &[crate::model::PreOp], secrets: &[String]) -> Value {
    let mut val = serde_json::to_value(ops).unwrap_or(json!([]));
    mask_json(&mut val, secrets);
    val
}

fn sanitize_post_ops(ops: &[PostOp], secrets: &[String]) -> Value {
    let mut val = serde_json::to_value(ops).unwrap_or(json!([]));
    mask_json(&mut val, secrets);
    val
}

fn sanitize_draft_for_codegen(draft: &mut RequestDraft, secrets: &[String]) {
    sanitize_auth_for_codegen(&mut draft.auth);
    for h in &mut draft.headers {
        if super::redact::is_sensitive_header(&h.key) {
            h.value = redact_secret_field(&h.value);
        } else {
            h.value = mask_str(&h.value, secrets);
        }
    }
    draft.url = mask_str(&draft.url, secrets);
    match &mut draft.body {
        BodyKind::Raw { text, .. } => *text = mask_str(text, secrets),
        BodyKind::GraphQl {
            query, variables, ..
        } => {
            *query = mask_str(query, secrets);
            *variables = mask_str(variables, secrets);
        }
        BodyKind::FormUrlEncoded { fields } => {
            for f in fields {
                f.value = mask_str(&f.value, secrets);
            }
        }
        BodyKind::FormData { fields } => {
            for f in fields {
                if let FormValue::Text { value } = &mut f.value {
                    *value = mask_str(value, secrets);
                }
            }
        }
        BodyKind::None | BodyKind::Binary { .. } => {}
    }
    draft.stun_turn.credential = redact_secret_field(&draft.stun_turn.credential);
    draft.webrtc.bearer_token = redact_secret_field(&draft.webrtc.bearer_token);
    for ice in &mut draft.webrtc.ice_servers {
        ice.credential = redact_secret_field(&ice.credential);
    }
}

fn collect_script_logs(
    pre: &[ScriptRunOutcome],
    post: &[ScriptRunOutcome],
    secrets: &[String],
) -> Vec<Value> {
    let mut out = Vec::new();
    for (phase, outcomes) in [("pre", pre), ("post", post)] {
        for outcome in outcomes {
            for entry in &outcome.logs {
                let level = match entry.level {
                    ConsoleLevel::Log => "log",
                    ConsoleLevel::Warn => "warn",
                    ConsoleLevel::Error => "error",
                };
                out.push(json!({
                    "phase": phase,
                    "level": level,
                    "message": mask_str(&entry.message, secrets),
                }));
            }
        }
    }
    out
}

fn select_environment(sets: &mut VariableSets, env_name: Option<&str>) -> Result<(), String> {
    let Some(name) = env_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let env = sets
        .environments
        .iter()
        .find(|e| e.name.trim().eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("environment \"{name}\" not found"))?;
    sets.active_environment = Some(env.id);
    Ok(())
}

fn active_env_name(sets: &VariableSets) -> Option<String> {
    sets.active_env().map(|e| e.name.clone())
}

fn protected_env_block<'a>(
    sets: &'a VariableSets,
    method: Method,
    config: &McpServerConfig,
) -> Option<&'a str> {
    if config.allow_protected || !is_mutating_method(method) {
        return None;
    }
    sets.active_env()
        .filter(|e| e.protected)
        .map(|e| e.name.as_str())
}

fn str_arg<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn parse_code_target(raw: &str) -> Option<CodeTarget> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "curl" => Some(CodeTarget::Curl),
        "curl_windows" => Some(CodeTarget::CurlWindows),
        "httpie" => Some(CodeTarget::Httpie),
        "javascript_fetch" | "javascript" | "js_fetch" | "fetch" => {
            Some(CodeTarget::JavaScriptFetch)
        }
        "node_axios" | "axios" => Some(CodeTarget::NodeAxios),
        "python" | "python_requests" => Some(CodeTarget::PythonRequests),
        "go" | "go_net_http" | "golang" => Some(CodeTarget::GoNetHttp),
        "rust" | "rust_reqwest" => Some(CodeTarget::RustReqwest),
        "java" | "java_httpclient" => Some(CodeTarget::JavaHttpClient),
        "swift" | "swift_urlsession" => Some(CodeTarget::SwiftUrlSession),
        "powershell" | "ps" | "pwsh" => Some(CodeTarget::PowerShell),
        "mcp_json" => Some(CodeTarget::McpConfigJson),
        "claude_cli" => Some(CodeTarget::ClaudeCli),
        _ => None,
    }
}

fn parse_request_kind(raw: &str) -> Option<RequestKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "http" => Some(RequestKind::Http),
        "websocket" | "ws" => Some(RequestKind::WebSocket),
        "mcp" => Some(RequestKind::Mcp),
        "diagnostics" | "diag" => Some(RequestKind::Diagnostics),
        "grpc" => Some(RequestKind::Grpc),
        "socketio" | "socket_io" => Some(RequestKind::SocketIo),
        "mqtt" => Some(RequestKind::Mqtt),
        "stun_turn" | "stun" | "turn" => Some(RequestKind::StunTurn),
        "webrtc" | "rtc" => Some(RequestKind::WebRtc),
        "s3" => Some(RequestKind::S3),
        "webdav" | "dav" => Some(RequestKind::WebDav),
        _ => None,
    }
}

fn request_kind_label(kind: RequestKind) -> &'static str {
    match kind {
        RequestKind::Http => "http",
        RequestKind::WebSocket => "websocket",
        RequestKind::Mcp => "mcp",
        RequestKind::Diagnostics => "diagnostics",
        RequestKind::Grpc => "grpc",
        RequestKind::SocketIo => "socketio",
        RequestKind::Mqtt => "mqtt",
        RequestKind::StunTurn => "stun_turn",
        RequestKind::WebRtc => "webrtc",
        RequestKind::S3 => "s3",
        RequestKind::WebDav => "webdav",
    }
}

#[allow(dead_code)]
fn _collections_type_check(_: &Collections) {}
