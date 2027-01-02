//! Tool definitions and execution handlers for GetCat's local MCP server.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::auth::oauth2::TokenStore;
use crate::codegen::{self, CodeTarget};
use crate::cookies::{GLOBAL_SCOPE, SharedJar};
use crate::crypto::leak_guard::{self, LeakFinding, LeakKind};
use crate::diag::{self, DiagEvent, DiagSnapshot, DiagWarning};
use crate::folders::effective::compose_with_globals;
use crate::folders::{Collections, Folder, normalize_folder_name};
use crate::fuzzy;
use crate::grpc::{self, GrpcCallRequest, GrpcSchema};
use crate::http::{self, HttpResponse, ProbeOutcome, RequestError};
use crate::import::{
    self,
    bundle::{ImportFormat, WarningKind},
};
use crate::model::{
    AuthConfig, BodyKind, FormField, FormValue, KeyValue, Method, PostOp, RawFormat, RequestDraft,
    RequestKind, SavedRequest, ScriptSlot, Ulid, Variable, VariableSets, now_ms,
};
use crate::ops::{self, PostReport};
use crate::pipeline;
use crate::runner::{self, RunEnv, RunOptions, report};
use crate::script::{self, ConsoleLevel, ScriptRunOutcome};
use crate::storage::{
    self, StorageEntry,
    s3::{S3Client, S3ClientConfig, S3Operation, compute_endpoint},
    webdav::{WebDavAuthMode, WebDavClient, WebDavClientConfig, WebDavMethod},
};
use crate::stun;
use crate::vars::{self, Resolver};
use crate::webrtc::{self, WebRtcSessionConfig};

use super::loader::{
    WorkspaceSnapshot, WritableWorkspace, find_request, folder_path_slash, is_mutating_method,
    is_workspace_writable, list_workspaces, load_workspace_snapshot, load_writable_workspace,
    parse_variable_overrides, request_full_path,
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

/// Returns MCP `tools/list` definitions. Write tools are included ONLY when
/// `config.allow_write` is true and the target workspace is not mounted read-only.
pub fn tool_definitions(config: &McpServerConfig) -> Value {
    let mut tools = vec![
        json!({
            "name": "list_workspaces",
            "description": "List all GetCat workspaces available locally (read-only).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_environments",
            "description": "List global variables and environments in a workspace. Secret variable values are always redacted as [REDACTED].",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "search_requests",
            "description": "Search saved requests and folders in a workspace by fuzzy query, folder path, HTTP method, or protocol kind.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "query": { "type": "string", "description": "Fuzzy search query matching request name, folder path, or URL." },
                    "folder": { "type": "string", "description": "Filter to requests inside this folder path (e.g. \"API/Users\")." },
                    "method": { "type": "string", "description": "Filter by HTTP method (GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS)." },
                    "kind": { "type": "string", "description": "Filter by request kind (http, websocket, mcp, diagnostics, grpc, socketio, mqtt, stun_turn, webrtc, s3, webdav)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT, "default": DEFAULT_SEARCH_LIMIT }
                },
                "additionalProperties": false
            }
        }),
        json!({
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
        }),
        json!({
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
        }),
        json!({
            "name": "run_request",
            "description": "Execute a saved request (HTTP, unary gRPC, Diagnostics, S3, or WebDAV) using GetCat's engine (folder inheritance, variables, auth, pre/post ops, QuickJS scripts, assertions). Secrets stay local and are redacted in the response.",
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
        }),
        json!({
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
        }),
        json!({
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
        }),
    ];

    if config.allow_write && is_workspace_writable(config, None) {
        tools.extend(write_tool_definitions());
    }

    Value::Array(tools)
}

fn write_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "upsert_request",
            "description": "Create or update a saved request (HTTP, GraphQL, gRPC, etc.) atomically on disk. Returns the saved request ID and any Leak Guard hardcoded-secret warnings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "id": { "type": "string", "description": "Optional existing request ULID to update." },
                    "name": { "type": "string", "description": "Request name (required when creating a new request)." },
                    "folder_path": { "type": "string", "description": "Optional folder path separated by '/' (e.g. \"API/Billing\"); missing folders are created automatically." },
                    "kind": { "type": "string", "description": "Optional protocol kind (http, graphql, grpc, websocket, mcp, diagnostics, socketio, mqtt, stun_turn, webrtc, s3, webdav)." },
                    "method": { "type": "string", "description": "HTTP method (GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS)." },
                    "url": { "type": "string", "description": "Request URL or target." },
                    "headers": {
                        "description": "Request headers as an array of {key, value, enabled?, description?} objects or a key-value map."
                    },
                    "params": {
                        "description": "Query parameters as an array of {key, value, enabled?, description?} objects or a key-value map."
                    },
                    "body": {
                        "description": "Request body string or structured object ({kind: \"none\"|\"raw\"|\"json\"|\"text\"|\"xml\"|\"graphql\"|\"form_url_encoded\"|\"form_data\", ...})."
                    },
                    "description": { "type": "string", "description": "Optional Markdown documentation for this request." },
                    "pre_script": { "description": "Optional JavaScript pre-request script string or {enabled, code} object." },
                    "post_script": { "description": "Optional JavaScript post-response script string or {enabled, code} object." },
                    "grpc": {
                        "type": "object",
                        "description": "Optional gRPC settings (service, method, message, use_reflection, use_tls, compression_gzip, timeout_ms, proto_files, import_paths)."
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_folder",
            "description": "Create a nested folder path (e.g. \"API/Billing\") in the workspace atomically, with optional inherited base_url and description.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "path": { "type": "string", "description": "Folder path separated by '/' (e.g. \"API/Billing\")." },
                    "base_url": { "type": "string", "description": "Optional base URL inherited by requests inside this folder." },
                    "description": { "type": "string", "description": "Optional Markdown description for the folder." }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "set_variable",
            "description": "Create or update a non-secret Global, Folder, or Environment variable atomically. Refuses to modify protected environments unless --allow-protected is enabled, and refuses to overwrite secret variables.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "scope": {
                        "type": "string",
                        "enum": ["global", "folder", "environment"],
                        "description": "Target variable scope."
                    },
                    "key": { "type": "string", "description": "Variable name." },
                    "value": { "type": "string", "description": "Non-secret variable value." },
                    "environment": { "type": "string", "description": "Environment name (required when scope is \"environment\")." },
                    "folder": { "type": "string", "description": "Folder path (required when scope is \"folder\")." },
                    "description": { "type": "string", "description": "Optional variable description." },
                    "enabled": { "type": "boolean", "default": true, "description": "Whether the variable is enabled." }
                },
                "required": ["scope", "key", "value"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "import_collection",
            "description": "Import OpenAPI 3, Swagger 2, Postman v2.1, Bruno, Insomnia v4, or HAR text into the workspace atomically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace name or external directory path." },
                    "content": { "type": "string", "description": "Raw specification or collection text (JSON, YAML, or .bru)." },
                    "spec_path": { "type": "string", "description": "Optional source path or URL recorded on imported folders/requests." },
                    "target_folder": { "type": "string", "description": "Optional parent folder path under which to mount imported items." }
                },
                "required": ["content"],
                "additionalProperties": false
            }
        }),
    ]
}

/// Returns true if `name` is one of the opt-in workspace authoring tools.
pub fn is_write_tool(name: &str) -> bool {
    matches!(
        name,
        "upsert_request" | "create_folder" | "set_variable" | "import_collection"
    )
}

/// Returns true if `name` is one of the registered tools under the current write permission.
pub fn is_known_tool(name: &str, allow_write: bool) -> bool {
    let is_read_tool = matches!(
        name,
        "list_workspaces"
            | "list_environments"
            | "search_requests"
            | "get_request"
            | "generate_code"
            | "run_request"
            | "run_folder"
            | "probe_network"
    );
    is_read_tool || (allow_write && is_write_tool(name))
}

/// Dispatches an MCP `tools/call` invocation.
/// Returns `Ok(payload)` for successful execution or `Err(message)` for domain/runtime failures
/// (which the caller encodes as MCP `isError: true`).
pub async fn call_tool(
    config: &McpServerConfig,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    if is_write_tool(name) && !config.allow_write {
        return Err(format!(
            "permission denied: tool \"{name}\" requires --allow-write mode (read-only by default)"
        ));
    }
    match name {
        "list_workspaces" => tool_list_workspaces(config),
        "list_environments" => tool_list_environments(config, args),
        "search_requests" => tool_search_requests(config, args),
        "get_request" => tool_get_request(config, args),
        "generate_code" => tool_generate_code(config, args),
        "run_request" => Box::pin(tool_run_request(config, args)).await,
        "run_folder" => Box::pin(tool_run_folder(config, args)).await,
        "probe_network" => Box::pin(tool_probe_network(config, args)).await,
        "upsert_request" => tool_upsert_request(config, args),
        "create_folder" => tool_create_folder(config, args),
        "set_variable" => tool_set_variable(config, args),
        "import_collection" => tool_import_collection(config, args),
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

    select_environment(&mut snapshot.sets, str_arg(args, "environment"))?;
    let overlay = parse_variable_overrides(args.get("variables"));
    let max_body_bytes = args
        .get("max_body_bytes")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(MIN_BODY_BYTES_CAP, MAX_BODY_BYTES_CAP))
        .unwrap_or_else(|| config.effective_max_body_bytes());

    let kind = req.draft.resolved_kind();
    match kind {
        RequestKind::Http => {
            Box::pin(run_http_request(
                config,
                snapshot,
                req,
                overlay,
                max_body_bytes,
            ))
            .await
        }
        RequestKind::Grpc => {
            Box::pin(run_grpc_request(
                config,
                snapshot,
                req,
                overlay,
                max_body_bytes,
            ))
            .await
        }
        RequestKind::Diagnostics => {
            Box::pin(run_diagnostics_request(config, snapshot, req, overlay)).await
        }
        RequestKind::S3 => {
            Box::pin(run_s3_request(
                config,
                snapshot,
                req,
                overlay,
                max_body_bytes,
            ))
            .await
        }
        RequestKind::WebDav => {
            Box::pin(run_webdav_request(
                config,
                snapshot,
                req,
                overlay,
                max_body_bytes,
            ))
            .await
        }
        RequestKind::StunTurn | RequestKind::WebRtc => Err(format!(
            "request \"{}\" is a {} diagnostic; use probe_network instead",
            req.name,
            request_kind_label(kind)
        )),
        other => Err(format!(
            "request \"{}\" has kind \"{}\" which is not supported by run_request (supported: http, grpc unary, diagnostics, s3, webdav)",
            req.name,
            request_kind_label(other)
        )),
    }
}

async fn run_http_request(
    config: &McpServerConfig,
    mut snapshot: WorkspaceSnapshot,
    req: SavedRequest,
    overlay: Vec<Variable>,
    max_body_bytes: usize,
) -> Result<Value, String> {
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
    } else if let Some(env_name) = protected_env_block(&snapshot.sets, draft.method, config) {
        // Re-check after pre-request scripts in case a script mutated `req.setMethod(...)`
        // from a safe method (e.g. GET) into a mutating method (POST/PUT/PATCH/DELETE).
        return Err(format!(
            "blocked mutating {} request against protected environment \"{env_name}\" (pass --allow-protected to override)",
            draft.method.as_str()
        ));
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
                let mut resolved_options = draft.options.clone();
                {
                    let ctx = snapshot.sets.context(&chain);
                    let mut resolver = Resolver::new(&ctx);
                    settings.resolve_network_variables(&mut resolver);
                    resolved_options.resolve_network_variables(&mut resolver);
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
                        let client = client_group.get(resolved_options.client_key());
                        let sent = Instant::now();
                        let outcome = Box::pin(http::execute(&client, http_req, None)).await;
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

async fn run_grpc_request(
    config: &McpServerConfig,
    snapshot: WorkspaceSnapshot,
    req: SavedRequest,
    overlay: Vec<Variable>,
    max_body_bytes: usize,
) -> Result<Value, String> {
    if !config.allow_protected
        && let Some(env_name) = snapshot
            .sets
            .protected_env_name(snapshot.sets.active_environment)
    {
        return Err(format!(
            "blocked gRPC request \"{}\" against protected environment \"{env_name}\" (pass --allow-protected to override)",
            req.name
        ));
    }

    let chain = snapshot.collections.chain(req.folder);
    let (effective, _) = compose_with_globals(
        req.draft.clone(),
        &snapshot.global_headers,
        &snapshot.collections.config_chain(req.folder),
    );
    let mut secrets = collect_secrets(&snapshot.sets, &chain, &config.extra_secrets);

    let mut url = effective.url.clone();
    let mut grpc_cfg = effective.grpc.clone();
    let mut headers = effective.headers.clone();
    let mut auth = effective.auth.clone();
    let mut settings = snapshot.settings.clone();

    let scoped_sets = if snapshot.sets.secret_host_rules.is_empty() {
        snapshot.sets.clone()
    } else {
        let unrestricted = snapshot.sets.without_host_restricted_secrets();
        let prelim_ctx = unrestricted.context(&chain).with_overlay(&overlay);
        let prelim_url = Resolver::new(&prelim_ctx).resolve(&url).into_owned();
        snapshot
            .sets
            .filter_for_target_url(&prelim_url, &chain, snapshot.sets.active_environment)
            .sets
    };

    {
        let ctx = scoped_sets.context(&chain).with_overlay(&overlay);
        let mut resolver = Resolver::new(&ctx);
        resolver.resolve_in(&mut url);
        resolver.resolve_in(&mut grpc_cfg.service);
        resolver.resolve_in(&mut grpc_cfg.method);
        resolver.resolve_in(&mut grpc_cfg.message);
        for h in &mut headers {
            if h.enabled {
                resolver.resolve_in(&mut h.key);
                resolver.resolve_in(&mut h.value);
            }
        }
        resolve_auth_secrets(&mut auth, &mut resolver, &mut secrets);
        resolver.resolve_in(&mut settings.proxy.url);
        resolver.resolve_in(&mut settings.proxy.no_proxy);
    }

    if url.trim().is_empty() {
        return Err(format!("gRPC request \"{}\" has an empty URL", req.name));
    }
    if grpc_cfg.service.trim().is_empty() || grpc_cfg.method.trim().is_empty() {
        return Err(format!(
            "gRPC request \"{}\" requires both service and method to be configured",
            req.name
        ));
    }

    let mut metadata: Vec<(String, String)> = headers
        .iter()
        .filter(|h| h.enabled && !h.key.trim().is_empty())
        .map(|h| {
            if super::redact::is_sensitive_header(&h.key) && !h.value.trim().is_empty() {
                secrets.push(h.value.clone());
            }
            (h.key.clone(), h.value.clone())
        })
        .collect();
    append_auth_metadata(&auth, &mut metadata, &mut secrets);
    dedup_secrets(&mut secrets);

    let timeout = if grpc_cfg.timeout_ms > 0 {
        Duration::from_millis(grpc_cfg.timeout_ms)
    } else {
        Duration::from_secs(settings.timeout_secs.max(1))
    };

    let schema = load_grpc_schema(
        &snapshot,
        &url,
        &grpc_cfg,
        &metadata,
        settings.verify_tls,
        timeout,
    )
    .await
    .map_err(|e| mask_str(&e, &secrets))?;

    let method_desc = schema
        .method(&grpc_cfg.service, &grpc_cfg.method)
        .map_err(|e| mask_str(&e.to_string(), &secrets))?;
    if method_desc.is_client_streaming() || method_desc.is_server_streaming() {
        let kind_label = match (
            method_desc.is_client_streaming(),
            method_desc.is_server_streaming(),
        ) {
            (false, true) => "server streaming",
            (true, false) => "client streaming",
            (true, true) => "bidirectional streaming",
            (false, false) => "unary",
        };
        return Err(format!(
            "gRPC method \"{}/{}\" is {kind_label}; run_request only supports unary gRPC calls",
            grpc_cfg.service.trim(),
            grpc_cfg.method.trim()
        ));
    }

    let call_req = GrpcCallRequest {
        url: url.clone(),
        service: grpc_cfg.service.clone(),
        method: grpc_cfg.method.clone(),
        message_json: grpc_cfg.message.clone(),
        metadata,
        use_tls: grpc_cfg.use_tls,
        verify_tls: settings.verify_tls,
        gzip: grpc_cfg.compression_gzip,
        timeout,
        proxy: settings.proxy.clone(),
        custom_ca_certs: settings.custom_ca_certs.clone(),
        client_certs: settings.client_certs.clone(),
    };

    let resp = grpc::invoke_unary(&schema, &call_req)
        .await
        .map_err(|e| mask_str(&e.to_string(), &secrets))?;

    let headers_json = redact_response_headers(&resp.headers, &secrets);
    let trailers_json = redact_response_headers(&resp.trailers, &secrets);
    let body_json = build_body_preview(
        resp.json.as_bytes(),
        resp.json.len() as u64,
        Some("application/json"),
        max_body_bytes,
        &secrets,
    );

    let mut payload = json!({
        "id": req.id.to_string(),
        "name": req.name,
        "folder_path": folder_path_slash(&snapshot.collections, req.folder),
        "kind": "grpc",
        "url": url,
        "service": grpc_cfg.service,
        "method": grpc_cfg.method,
        "environment": active_env_name(&snapshot.sets),
        "grpc_status": resp.status.0,
        "grpc_status_name": resp.status.name(),
        "grpc_message": resp.grpc_message,
        "duration_ms": resp.duration_ms,
        "headers": headers_json,
        "trailers": trailers_json,
        "body": body_json,
        "passed": resp.status.is_ok(),
    });
    mask_json(&mut payload, &secrets);
    Ok(payload)
}

async fn load_grpc_schema(
    snapshot: &WorkspaceSnapshot,
    url: &str,
    grpc_cfg: &crate::model::GrpcSettings,
    metadata: &[(String, String)],
    verify_tls: bool,
    timeout: Duration,
) -> Result<GrpcSchema, String> {
    if !grpc_cfg.proto_files.is_empty() && !grpc_cfg.use_reflection {
        let proto_files = resolve_paths(&grpc_cfg.proto_files, snapshot.layout.shared_root());
        let import_paths = resolve_paths(&grpc_cfg.import_paths, snapshot.layout.shared_root());
        return GrpcSchema::from_proto_files(&proto_files, &import_paths)
            .map_err(|e| e.to_string());
    }
    if grpc_cfg.use_reflection {
        let ep = grpc::parse_grpc_endpoint(url, grpc_cfg.use_tls).map_err(|e| e.to_string())?;
        return grpc::fetch_reflection_schema(url, metadata, ep.use_tls, verify_tls, timeout)
            .await
            .map_err(|e| e.to_string());
    }
    if !grpc_cfg.proto_files.is_empty() {
        let proto_files = resolve_paths(&grpc_cfg.proto_files, snapshot.layout.shared_root());
        let import_paths = resolve_paths(&grpc_cfg.import_paths, snapshot.layout.shared_root());
        return GrpcSchema::from_proto_files(&proto_files, &import_paths)
            .map_err(|e| e.to_string());
    }
    Err("gRPC request requires proto_files or use_reflection enabled".to_string())
}

fn resolve_paths(paths: &[PathBuf], base_dir: &std::path::Path) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|p| {
            if p.is_absolute() || p.exists() {
                p.clone()
            } else {
                base_dir.join(p)
            }
        })
        .collect()
}

fn resolve_auth_secrets(
    auth: &mut AuthConfig,
    resolver: &mut Resolver<'_>,
    secrets: &mut Vec<String>,
) {
    match auth {
        AuthConfig::Inherit | AuthConfig::None => {}
        AuthConfig::Bearer { token } => {
            resolver.resolve_in(token);
            if !token.is_empty() {
                secrets.push(token.clone());
            }
        }
        AuthConfig::Basic { username, password } | AuthConfig::Digest { username, password } => {
            resolver.resolve_in(username);
            resolver.resolve_in(password);
            if !password.is_empty() {
                secrets.push(password.clone());
            }
        }
        AuthConfig::ApiKey { key, value, .. } => {
            resolver.resolve_in(key);
            resolver.resolve_in(value);
            if !value.is_empty() {
                secrets.push(value.clone());
            }
        }
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            session_token,
            region,
            service,
        } => {
            resolver.resolve_in(access_key);
            resolver.resolve_in(secret_key);
            resolver.resolve_in(session_token);
            resolver.resolve_in(region);
            resolver.resolve_in(service);
            if !secret_key.is_empty() {
                secrets.push(secret_key.clone());
            }
            if !session_token.is_empty() {
                secrets.push(session_token.clone());
            }
        }
        AuthConfig::OAuth2 {
            client_secret,
            password,
            ..
        } => {
            resolver.resolve_in(client_secret);
            resolver.resolve_in(password);
            if !client_secret.is_empty() {
                secrets.push(client_secret.clone());
            }
            if !password.is_empty() {
                secrets.push(password.clone());
            }
        }
        AuthConfig::JwtBearer { secret, .. } => {
            resolver.resolve_in(secret);
            if !secret.is_empty() {
                secrets.push(secret.clone());
            }
        }
    }
}

fn append_auth_metadata(
    auth: &AuthConfig,
    metadata: &mut Vec<(String, String)>,
    secrets: &mut Vec<String>,
) {
    let has_header = |name: &str, list: &[(String, String)]| {
        list.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    };
    match auth {
        AuthConfig::Bearer { token }
            if !token.is_empty() && !has_header("authorization", metadata) =>
        {
            let value = format!("Bearer {token}");
            secrets.push(value.clone());
            metadata.push(("authorization".to_string(), value));
        }
        AuthConfig::Basic { username, password }
            if (!username.is_empty() || !password.is_empty())
                && !has_header("authorization", metadata) =>
        {
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
            secrets.push(encoded.clone());
            metadata.push(("authorization".to_string(), format!("Basic {encoded}")));
        }
        AuthConfig::ApiKey {
            key,
            value,
            location: crate::model::ApiKeyLocation::Header,
        } if !key.trim().is_empty() && !value.is_empty() && !has_header(key.trim(), metadata) => {
            metadata.push((key.trim().to_string(), value.clone()));
        }
        _ => {}
    }
}

async fn run_diagnostics_request(
    config: &McpServerConfig,
    snapshot: WorkspaceSnapshot,
    req: SavedRequest,
    overlay: Vec<Variable>,
) -> Result<Value, String> {
    let chain = snapshot.collections.chain(req.folder);
    let mut secrets = collect_secrets(&snapshot.sets, &chain, &config.extra_secrets);

    let mut target = req.draft.url.clone();
    let mut diag_settings = req.draft.diag.clone();
    let mut settings = snapshot.settings.clone();
    {
        let ctx = snapshot.sets.context(&chain).with_overlay(&overlay);
        let mut resolver = Resolver::new(&ctx);
        resolver.resolve_in(&mut target);
        resolver.resolve_in(&mut diag_settings.public_dns);
        resolver.resolve_in(&mut settings.proxy.url);
        resolver.resolve_in(&mut settings.proxy.no_proxy);
    }
    dedup_secrets(&mut secrets);

    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    let mut snap = DiagSnapshot::default();
    let mut diag_error: Option<String> = None;
    let started = Instant::now();

    let run_fut = diag::run_guarded(target.clone(), diag_settings, settings.proxy.clone(), tx);
    let collect_fut = async {
        while let Some(ev) = rx.recv().await {
            if let DiagEvent::Failed(ref err) = ev {
                diag_error = Some(err.to_string());
            }
            snap.apply(ev);
        }
    };
    tokio::join!(run_fut, collect_fut);
    let duration_ms = started.elapsed().as_millis() as u64;

    let report_markdown = diag::format_report(&snap);
    let mut payload = json!({
        "id": req.id.to_string(),
        "name": req.name,
        "folder_path": folder_path_slash(&snapshot.collections, req.folder),
        "kind": "diagnostics",
        "target": target,
        "environment": active_env_name(&snapshot.sets),
        "duration_ms": duration_ms,
        "resolved_target": snap.target.as_ref().map(|t| json!({
            "raw": t.raw,
            "host": t.host,
            "port": t.port,
            "tls_candidate": t.tls_candidate,
        })),
        "chosen_ip": snap.chosen_ip.map(|ip| ip.to_string()),
        "egress": snap.egress.as_ref().map(|e| json!({
            "proxy_active": e.proxy_active,
            "proxy_summary": e.proxy_summary,
            "local_ipv4": e.local_ipv4.map(|ip| ip.to_string()),
            "local_ipv6": e.local_ipv6.map(|ip| ip.to_string()),
        })),
        "dns": snap.dns.as_ref().map(|d| json!({
            "system_ips": d.system_ips.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "public_ips": d.public_ips.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "public_dns_server": d.public_dns_server,
            "system_elapsed_ms": d.system_elapsed.as_secs_f64() * 1000.0,
            "system_error": d.system_error,
            "records": d.records.iter().map(|r| json!({
                "type": r.record_type.label(),
                "name": r.name,
                "value": r.value,
                "ttl": r.ttl,
            })).collect::<Vec<_>>(),
        })),
        "reachability": snap.reachability.as_ref().map(|r| json!({
            "port": r.port,
            "tcp_v4": r.tcp_v4.as_ref().map(serialize_ping_summary),
            "tcp_v6": r.tcp_v6.as_ref().map(serialize_ping_summary),
            "icmp_v4": r.icmp_v4.as_ref().map(serialize_ping_summary),
            "icmp_v6": r.icmp_v6.as_ref().map(serialize_ping_summary),
        })),
        "tls": snap.tls.as_ref().map(|t| json!({
            "target": t.target,
            "tls12": format_probe_outcome(&t.probe.tls12),
            "tls13": format_probe_outcome(&t.probe.tls13),
            "post_quantum": format_probe_outcome(&t.probe.post_quantum),
            "http2": format_probe_outcome(&t.probe.http2),
            "http3": format_probe_outcome(&t.http3),
            "cert_chain": t.cert_chain.iter().map(|c| json!({
                "depth": c.depth,
                "subject": c.info.subject,
                "issuer": c.info.issuer,
                "not_after": c.info.not_after,
                "days_remaining": c.days_remaining,
            })).collect::<Vec<_>>(),
        })),
        "traceroute": {
            "finished": snap.trace_finished,
            "reached": snap.trace_reached,
            "total_hops": snap.trace_total_hops,
            "note": snap.trace_note,
            "hops": snap.hops.values().map(|h| json!({
                "ttl": h.ttl,
                "ips": h.ips.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "sent": h.sent,
                "received": h.received,
                "loss_pct": h.loss_pct(),
                "min_ms": h.min_ms(),
                "avg_ms": h.avg_ms(),
                "max_ms": h.max_ms(),
                "reached_dest": h.reached_dest,
            })).collect::<Vec<_>>(),
        },
        "warnings": snap.warnings.iter().map(format_diag_warning).collect::<Vec<_>>(),
        "report_markdown": report_markdown,
        "passed": diag_error.is_none(),
        "error": diag_error,
    });
    mask_json(&mut payload, &secrets);
    Ok(payload)
}

fn serialize_ping_summary(s: &diag::PingSummary) -> Value {
    json!({
        "ip": s.ip.to_string(),
        "sent": s.sent,
        "received": s.received,
        "loss_pct": s.loss_pct(),
        "min_ms": s.min_ms(),
        "avg_ms": s.avg_ms(),
        "max_ms": s.max_ms(),
        "last_error": s.last_error,
    })
}

fn format_probe_outcome(outcome: &ProbeOutcome) -> Value {
    match outcome {
        ProbeOutcome::Supported(detail) => json!({ "status": "supported", "detail": detail }),
        ProbeOutcome::Unsupported(detail) => json!({ "status": "unsupported", "detail": detail }),
        ProbeOutcome::Failed(err) => json!({ "status": "failed", "error": err }),
    }
}

fn format_diag_warning(w: &DiagWarning) -> String {
    match w {
        DiagWarning::FakeIpDetected(ip) => format!("Fake-IP detected: {ip}"),
        DiagWarning::CgnatOrTunDetected(ip) => format!("CGNAT/TUN address detected: {ip}"),
        DiagWarning::DnsMismatch { system, public } => format!(
            "DNS mismatch: system={:?}, public={:?}",
            system.iter().map(ToString::to_string).collect::<Vec<_>>(),
            public.iter().map(ToString::to_string).collect::<Vec<_>>()
        ),
        DiagWarning::Ipv6Unreachable => "IPv6 unreachable while IPv4 succeeded".to_string(),
        DiagWarning::CertIssue(c) => format!("TLS certificate warning: {c:?}"),
        DiagWarning::IntermediateRateLimited => {
            "Intermediate traceroute hop appears ICMP rate-limited".to_string()
        }
    }
}

fn is_mutating_s3_op(op: S3Operation) -> bool {
    !matches!(op.method(), "GET" | "HEAD")
}

async fn run_s3_request(
    config: &McpServerConfig,
    snapshot: WorkspaceSnapshot,
    req: SavedRequest,
    overlay: Vec<Variable>,
    max_body_bytes: usize,
) -> Result<Value, String> {
    let chain = snapshot.collections.chain(req.folder);
    let mut secrets = collect_secrets(&snapshot.sets, &chain, &config.extra_secrets);

    let mut s3 = req.draft.s3.clone();
    let mut fallback_url = req.draft.url.clone();
    let mut headers = req.draft.headers.clone();
    let mut body_text = match &req.draft.body {
        BodyKind::Raw { text, .. } => text.clone(),
        _ => String::new(),
    };
    let mut settings = snapshot.settings.clone();

    let scoped_sets = if snapshot.sets.secret_host_rules.is_empty() {
        snapshot.sets.clone()
    } else {
        let unrestricted = snapshot.sets.without_host_restricted_secrets();
        let prelim_ctx = unrestricted.context(&chain).with_overlay(&overlay);
        let prelim_endpoint = if !s3.endpoint.trim().is_empty() {
            Resolver::new(&prelim_ctx)
                .resolve(&s3.endpoint)
                .into_owned()
        } else {
            Resolver::new(&prelim_ctx)
                .resolve(&fallback_url)
                .into_owned()
        };
        snapshot
            .sets
            .filter_for_target_url(&prelim_endpoint, &chain, snapshot.sets.active_environment)
            .sets
    };

    {
        let ctx = scoped_sets.context(&chain).with_overlay(&overlay);
        let mut resolver = Resolver::new(&ctx);
        resolver.resolve_in(&mut fallback_url);
        resolver.resolve_in(&mut s3.endpoint);
        resolver.resolve_in(&mut s3.bucket);
        resolver.resolve_in(&mut s3.prefix);
        resolver.resolve_in(&mut s3.region);
        resolver.resolve_in(&mut s3.account_id);
        resolver.resolve_in(&mut s3.public_base_url);
        resolver.resolve_in(&mut s3.access_key);
        resolver.resolve_in(&mut s3.secret_key);
        resolver.resolve_in(&mut s3.session_token);
        resolver.resolve_in(&mut s3.object_key);
        resolver.resolve_in(&mut body_text);
        for h in &mut headers {
            if h.enabled {
                resolver.resolve_in(&mut h.key);
                resolver.resolve_in(&mut h.value);
            }
        }
        resolver.resolve_in(&mut settings.proxy.url);
        resolver.resolve_in(&mut settings.proxy.no_proxy);
    }

    if !s3.secret_key.is_empty() {
        secrets.push(s3.secret_key.clone());
    }
    if !s3.session_token.is_empty() {
        secrets.push(s3.session_token.clone());
    }
    if is_mutating_s3_op(s3.operation)
        && !config.allow_protected
        && let Some(env_name) = snapshot
            .sets
            .protected_env_name(snapshot.sets.active_environment)
    {
        return Err(format!(
            "blocked mutating S3 {} ({}) operation against protected environment \"{env_name}\" (pass --allow-protected to override)",
            s3.operation.label(),
            s3.operation.method()
        ));
    }

    let endpoint = if !s3.endpoint.trim().is_empty() {
        s3.endpoint.clone()
    } else if !fallback_url.trim().is_empty() {
        fallback_url
    } else {
        compute_endpoint(s3.provider, &s3.region, &s3.account_id, s3.jurisdiction)
    };

    let extra_headers: Vec<(String, String)> = headers
        .into_iter()
        .filter(|h| h.enabled && !h.key.trim().is_empty())
        .map(|h| {
            if super::redact::is_sensitive_header(&h.key) && !h.value.trim().is_empty() {
                secrets.push(h.value.clone());
            }
            (h.key, h.value)
        })
        .collect();
    dedup_secrets(&mut secrets);

    let http_client =
        storage::build_storage_client(&settings).map_err(|e| mask_str(&e.to_string(), &secrets))?;
    let client = S3Client::new(
        http_client,
        S3ClientConfig::new(
            endpoint,
            s3.bucket.clone(),
            s3.region.clone(),
            s3.path_style,
            s3.access_key.clone(),
            s3.secret_key.clone(),
            s3.session_token.clone(),
        ),
    )
    .map_err(|e| mask_str(&e.to_string(), &secrets))?;

    let body_bytes = if s3.operation.accepts_body() && !body_text.is_empty() {
        body_text.into_bytes()
    } else {
        Vec::new()
    };
    let key = (!s3.object_key.trim().is_empty()).then_some(s3.object_key.as_str());

    let resp = client
        .execute_debug(
            s3.operation,
            key,
            &s3.prefix,
            None,
            extra_headers,
            body_bytes,
        )
        .await
        .map_err(|e| mask_str(&e.to_string(), &secrets))?;

    let content_type = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str());
    let headers_json = redact_response_headers(&resp.headers, &secrets);
    let body_json = build_body_preview(
        resp.body.as_bytes(),
        resp.body.len() as u64,
        content_type,
        max_body_bytes,
        &secrets,
    );

    let mut payload = json!({
        "id": req.id.to_string(),
        "name": req.name,
        "folder_path": folder_path_slash(&snapshot.collections, req.folder),
        "kind": "s3",
        "operation": s3.operation.label(),
        "method": s3.operation.method(),
        "bucket": s3.bucket,
        "object_key": s3.object_key,
        "url": resp.trace.url,
        "environment": active_env_name(&snapshot.sets),
        "status": resp.status,
        "duration_ms": resp.elapsed_ms,
        "headers": headers_json,
        "body": body_json,
        "entries": serialize_storage_entries(&resp.parsed_entries),
        "passed": (200..300).contains(&resp.status),
    });
    mask_json(&mut payload, &secrets);
    Ok(payload)
}

fn is_mutating_webdav_method(method: WebDavMethod) -> bool {
    !matches!(
        method,
        WebDavMethod::Propfind | WebDavMethod::Get | WebDavMethod::Options
    )
}

async fn run_webdav_request(
    config: &McpServerConfig,
    snapshot: WorkspaceSnapshot,
    req: SavedRequest,
    overlay: Vec<Variable>,
    max_body_bytes: usize,
) -> Result<Value, String> {
    let chain = snapshot.collections.chain(req.folder);
    let mut secrets = collect_secrets(&snapshot.sets, &chain, &config.extra_secrets);

    let mut base_url = req.draft.url.clone();
    let mut dav = req.draft.webdav.clone();
    let mut headers = req.draft.headers.clone();
    let mut raw_body = match &req.draft.body {
        BodyKind::Raw { text, .. } => Some(text.clone()),
        _ => None,
    };
    let mut settings = snapshot.settings.clone();

    let scoped_sets = if snapshot.sets.secret_host_rules.is_empty() {
        snapshot.sets.clone()
    } else {
        let unrestricted = snapshot.sets.without_host_restricted_secrets();
        let prelim_ctx = unrestricted.context(&chain).with_overlay(&overlay);
        let prelim_url = Resolver::new(&prelim_ctx).resolve(&base_url).into_owned();
        snapshot
            .sets
            .filter_for_target_url(&prelim_url, &chain, snapshot.sets.active_environment)
            .sets
    };

    {
        let ctx = scoped_sets.context(&chain).with_overlay(&overlay);
        let mut resolver = Resolver::new(&ctx);
        resolver.resolve_in(&mut base_url);
        resolver.resolve_in(&mut dav.username);
        resolver.resolve_in(&mut dav.password);
        resolver.resolve_in(&mut dav.target_path);
        resolver.resolve_in(&mut dav.xml_body);
        if let Some(ref mut text) = raw_body {
            resolver.resolve_in(text);
        }
        for h in &mut headers {
            if h.enabled {
                resolver.resolve_in(&mut h.key);
                resolver.resolve_in(&mut h.value);
            }
        }
        resolver.resolve_in(&mut settings.proxy.url);
        resolver.resolve_in(&mut settings.proxy.no_proxy);
    }

    if !dav.password.is_empty() {
        secrets.push(dav.password.clone());
        if dav.auth_mode == WebDavAuthMode::Basic {
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{}", dav.username, dav.password));
            secrets.push(encoded);
        }
    }

    if is_mutating_webdav_method(dav.method)
        && !config.allow_protected
        && let Some(env_name) = snapshot
            .sets
            .protected_env_name(snapshot.sets.active_environment)
    {
        return Err(format!(
            "blocked mutating WebDAV {} operation against protected environment \"{env_name}\" (pass --allow-protected to override)",
            dav.method.as_str()
        ));
    }

    let extra_headers: Vec<(String, String)> = headers
        .into_iter()
        .filter(|h| h.enabled && !h.key.trim().is_empty())
        .map(|h| {
            if super::redact::is_sensitive_header(&h.key) && !h.value.trim().is_empty() {
                secrets.push(h.value.clone());
            }
            (h.key, h.value)
        })
        .collect();
    dedup_secrets(&mut secrets);

    let http_client =
        storage::build_storage_client(&settings).map_err(|e| mask_str(&e.to_string(), &secrets))?;
    let client = WebDavClient::new(
        http_client,
        WebDavClientConfig {
            base_url,
            auth_mode: dav.auth_mode,
            username: dav.username.clone(),
            password: dav.password.clone(),
        },
    )
    .map_err(|e| mask_str(&e.to_string(), &secrets))?;

    let body_bytes = if let Some(text) = raw_body.filter(|t| !t.is_empty()) {
        text.into_bytes()
    } else if matches!(
        dav.method,
        WebDavMethod::Propfind | WebDavMethod::Lock | WebDavMethod::Put
    ) && !dav.xml_body.trim().is_empty()
    {
        dav.xml_body.into_bytes()
    } else {
        Vec::new()
    };

    let resp = client
        .execute_debug(
            dav.method,
            &dav.target_path,
            dav.depth,
            extra_headers,
            body_bytes,
        )
        .await
        .map_err(|e| mask_str(&e.to_string(), &secrets))?;

    let content_type = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str());
    let headers_json = redact_response_headers(&resp.headers, &secrets);
    let body_json = build_body_preview(
        resp.body.as_bytes(),
        resp.body.len() as u64,
        content_type,
        max_body_bytes,
        &secrets,
    );

    let mut payload = json!({
        "id": req.id.to_string(),
        "name": req.name,
        "folder_path": folder_path_slash(&snapshot.collections, req.folder),
        "kind": "webdav",
        "method": dav.method.as_str(),
        "target_path": dav.target_path,
        "url": resp.trace.url,
        "environment": active_env_name(&snapshot.sets),
        "status": resp.status,
        "duration_ms": resp.elapsed_ms,
        "headers": headers_json,
        "body": body_json,
        "entries": serialize_storage_entries(&resp.parsed_entries),
        "passed": (200..300).contains(&resp.status),
    });
    mask_json(&mut payload, &secrets);
    Ok(payload)
}

fn serialize_storage_entries(entries: &[StorageEntry]) -> Vec<Value> {
    entries
        .iter()
        .map(|e| {
            json!({
                "name": e.name,
                "path": e.path,
                "is_dir": e.is_dir,
                "size": e.size,
                "etag": e.etag,
                "last_modified": e.last_modified,
                "content_type": e.content_type,
            })
        })
        .collect()
}

fn dedup_secrets(secrets: &mut Vec<String>) {
    secrets.retain(|s| !s.is_empty());
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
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

    if let Some(env_name) = snapshot
        .sets
        .protected_env_name(snapshot.sets.active_environment)
        && !config.allow_protected
    {
        if let Some(item) = items
            .iter()
            .find(|it| it.draft.resolved_kind() == RequestKind::Grpc)
        {
            return Err(format!(
                "blocked folder run containing gRPC request \"{}\" against protected environment \"{env_name}\" (pass --allow-protected to override)",
                item.name
            ));
        }
        if let Some(item) = items.iter().find(|it| is_mutating_method(it.draft.method)) {
            return Err(format!(
                "blocked folder run containing mutating {} request \"{}\" against protected environment \"{env_name}\" (pass --allow-protected to override)",
                item.draft.method.as_str(),
                item.name
            ));
        }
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
        settings.resolve_network_variables(&mut resolver);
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
        block_protected_mutations: !config.allow_protected,
    };
    let mut env = RunEnv {
        collections: snapshot.collections,
        sets: snapshot.sets,
        global_headers: snapshot.global_headers,
        clients,
        tokens: Some(tokens),
    };
    let cancel = AtomicBool::new(false);
    let summary = Box::pin(runner::run(&items, &opts, &mut env, &cancel, |_| {})).await;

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
            let report = Box::pin(stun::run_probe(&url, &st, verify_tls, None))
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
            let report = Box::pin(webrtc::whip_health_check(cfg)).await;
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
        RequestKind::Diagnostics => Some(json!({
            "ip_family": draft.diag.ip_family,
            "max_hops": draft.diag.max_hops,
            "probes_per_hop": draft.diag.probes_per_hop,
            "resolve_ptr": draft.diag.resolve_ptr,
            "public_dns": draft.diag.public_dns,
        })),
        RequestKind::S3 => Some(json!({
            "provider": draft.s3.provider,
            "endpoint": mask_str(&draft.s3.endpoint, secrets),
            "bucket": draft.s3.bucket,
            "prefix": draft.s3.prefix,
            "region": draft.s3.region,
            "path_style": draft.s3.path_style,
            "operation": draft.s3.operation,
            "object_key": draft.s3.object_key,
            "access_key": draft.s3.access_key,
            "secret_key": redact_secret_field(&draft.s3.secret_key),
            "session_token": redact_secret_field(&draft.s3.session_token),
        })),
        RequestKind::WebDav => Some(json!({
            "preset": draft.webdav.preset,
            "auth_mode": draft.webdav.auth_mode,
            "username": draft.webdav.username,
            "password": redact_secret_field(&draft.webdav.password),
            "method": draft.webdav.method,
            "depth": draft.webdav.depth,
            "target_path": draft.webdav.target_path,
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
    sets.protected_env_name(sets.active_environment)
}

// ---------------------------------------------------------------------------
// Opt-in authoring tools (enabled only when `config.allow_write == true` and
// the target workspace is not mounted read-only).
// ---------------------------------------------------------------------------

fn ensure_folder_path(
    collections: &mut Collections,
    raw_path: &str,
) -> Result<(Ulid, Vec<String>), String> {
    let raw_segments: Vec<&str> = raw_path
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if raw_segments.is_empty() {
        return Err("folder path cannot be empty".to_string());
    }

    let mut parent: Option<Ulid> = None;
    let mut created_paths = Vec::new();
    for seg in raw_segments {
        let name =
            normalize_folder_name(seg).ok_or_else(|| format!("invalid folder name \"{seg}\""))?;
        if let Some(existing) = collections
            .folders
            .iter()
            .find(|f| f.parent == parent && f.name.trim().eq_ignore_ascii_case(&name))
        {
            parent = Some(existing.id);
        } else {
            let next_order = collections
                .folders
                .iter()
                .filter(|f| f.parent == parent)
                .map(|f| f.order)
                .max()
                .map(|m| m.saturating_add(1))
                .unwrap_or(0);
            let mut folder = Folder::new(name, parent);
            folder.order = next_order;
            let id = folder.id;
            collections.folders.push(folder);
            created_paths.push(folder_path_slash(collections, Some(id)));
            parent = Some(id);
        }
    }

    let leaf = parent.ok_or_else(|| "folder path cannot be empty".to_string())?;
    Ok((leaf, created_paths))
}

fn tool_create_folder(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let path_raw = str_arg(args, "path")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "\"path\" is required".to_string())?;
    let mut ws = load_writable_workspace(config, str_arg(args, "workspace"))?;
    let (leaf_id, created_folders) = ensure_folder_path(&mut ws.collections, path_raw)?;

    if let Some(folder) = ws.collections.get_mut(leaf_id) {
        if let Some(base_url) = str_arg(args, "base_url") {
            folder.config.base_url = base_url.to_string();
        }
        if let Some(description) = str_arg(args, "description") {
            folder.config.description = description.to_string();
        }
    }

    ws.write_collections()?;

    let (base_url, description) = ws
        .collections
        .get(leaf_id)
        .map(|f| (f.config.base_url.clone(), f.config.description.clone()))
        .unwrap_or_default();

    Ok(json!({
        "workspace": ws.name,
        "id": leaf_id.to_string(),
        "path": folder_path_slash(&ws.collections, Some(leaf_id)),
        "created": !created_folders.is_empty(),
        "created_folders": created_folders,
        "base_url": base_url,
        "description": description,
    }))
}

fn tool_upsert_request(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let mut ws = load_writable_workspace(config, str_arg(args, "workspace"))?;
    let id_arg = str_arg(args, "id").map(str::trim).filter(|s| !s.is_empty());
    let name_arg = str_arg(args, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let folder_arg = args.get("folder_path").and_then(Value::as_str);

    let mut folders_changed = false;
    let resolved_folder: Option<Option<Ulid>> = match folder_arg {
        None => None,
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => {
            let (fid, created_folders) = ensure_folder_path(&mut ws.collections, raw)?;
            if !created_folders.is_empty() {
                folders_changed = true;
            }
            Some(Some(fid))
        }
    };

    let (mut req, created) = if let Some(id_raw) = id_arg {
        let existing = ws
            .requests
            .iter()
            .find(|r| r.id.to_string().eq_ignore_ascii_case(id_raw))
            .cloned()
            .ok_or_else(|| format!("request with id \"{id_raw}\" not found"))?;
        (existing, false)
    } else {
        let name = name_arg.ok_or_else(|| {
            "either \"id\" or \"name\" is required for upsert_request".to_string()
        })?;
        let target_folder = resolved_folder.unwrap_or(None);
        if let Some(existing) = ws
            .requests
            .iter()
            .find(|r| r.folder == target_folder && r.name.trim().eq_ignore_ascii_case(name))
        {
            (existing.clone(), false)
        } else {
            let mut fresh = SavedRequest::new(name, RequestDraft::default());
            fresh.folder = target_folder;
            (fresh, true)
        }
    };

    if let Some(name) = name_arg {
        req.name = name.to_string();
    }
    if let Some(target_folder) = resolved_folder {
        req.folder = target_folder;
    }

    let mut is_graphql_kind = false;
    if let Some(kind_raw) = str_arg(args, "kind")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if kind_raw.eq_ignore_ascii_case("graphql") {
            req.draft.kind = RequestKind::Http;
            is_graphql_kind = true;
        } else {
            req.draft.kind = parse_request_kind(kind_raw)
                .ok_or_else(|| format!("invalid request kind \"{kind_raw}\""))?;
        }
    }

    if let Some(method_raw) = str_arg(args, "method")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req.draft.method = Method::parse(method_raw)
            .ok_or_else(|| format!("invalid HTTP method \"{method_raw}\""))?;
    } else if is_graphql_kind && created {
        req.draft.method = Method::Post;
    }

    if let Some(url) = str_arg(args, "url") {
        req.draft.url = url.to_string();
    }
    if let Some(headers_val) = args.get("headers") {
        req.draft.headers = parse_kv_arg(headers_val, "headers")?;
    }
    if let Some(params_val) = args.get("params") {
        req.draft.params = parse_kv_arg(params_val, "params")?;
    }
    if let Some(body_val) = args.get("body") {
        req.draft.body = parse_body_arg(body_val)?;
    } else if is_graphql_kind && matches!(req.draft.body, BodyKind::None) {
        req.draft.body = BodyKind::GraphQl {
            query: String::new(),
            variables: String::new(),
            operation_name: String::new(),
        };
    }
    if let Some(description) = str_arg(args, "description") {
        req.draft.description = description.to_string();
    }
    if let Some(pre) = args.get("pre_script") {
        req.draft.pre_script = parse_script_arg(pre, "pre_script")?;
    }
    if let Some(post) = args.get("post_script") {
        req.draft.post_script = parse_script_arg(post, "post_script")?;
    }
    if let Some(grpc_val) = args.get("grpc") {
        apply_grpc_arg(&mut req.draft.grpc, grpc_val)?;
    }

    req.updated_at = now_ms();

    let leak_warnings = serialize_leak_findings(&leak_guard::scan_request_draft(&req.draft));

    if folders_changed {
        ws.write_collections()?;
    }
    ws.write_request(&req)?;

    Ok(json!({
        "workspace": ws.name,
        "id": req.id.to_string(),
        "name": req.name,
        "folder_path": folder_path_slash(&ws.collections, req.folder),
        "kind": request_kind_label(req.draft.resolved_kind()),
        "method": req.draft.method.as_str(),
        "created": created,
        "leak_warnings": leak_warnings,
    }))
}

fn tool_set_variable(config: &McpServerConfig, args: &Map<String, Value>) -> Result<Value, String> {
    let scope_raw = str_arg(args, "scope")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "\"scope\" is required (global, folder, or environment)".to_string())?;
    let key = str_arg(args, "key")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "\"key\" is required".to_string())?;
    if !vars::valid_name(key) || vars::is_dynamic(key) {
        return Err(format!("invalid variable name \"{key}\""));
    }
    let value = args
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| "\"value\" must be a string".to_string())?;
    let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let description_opt = str_arg(args, "description");

    let mut ws = load_writable_workspace(config, str_arg(args, "workspace"))?;

    let (scope_label, target_label, updated, folder_id_opt, final_var) = match scope_raw
        .to_ascii_lowercase()
        .as_str()
    {
        "global" => {
            let (updated, var) = upsert_non_secret_var(
                &mut ws.raw_sets.globals,
                key,
                value,
                enabled,
                description_opt,
            )?;
            ("global", None, updated, None, var)
        }
        "folder" => {
            let folder_path = str_arg(args, "folder")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "\"folder\" is required when scope is \"folder\"".to_string())?;
            let folder_id = runner::find_folder_by_path(&ws.collections, folder_path)
                .ok_or_else(|| format!("folder \"{folder_path}\" not found"))?;
            let list = ws.raw_sets.folders.entry(folder_id).or_default();
            let (updated, var) = upsert_non_secret_var(list, key, value, enabled, description_opt)?;
            (
                "folder",
                Some(folder_path_slash(&ws.collections, Some(folder_id))),
                updated,
                Some(folder_id),
                var,
            )
        }
        "environment" => {
            let env_name = str_arg(args, "environment")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "\"environment\" is required when scope is \"environment\"".to_string()
                })?;
            let env_idx = ws
                .raw_sets
                .environments
                .iter()
                .position(|e| e.name.trim().eq_ignore_ascii_case(env_name))
                .ok_or_else(|| format!("environment \"{env_name}\" not found"))?;
            let env_id = ws.raw_sets.environments[env_idx].id;
            let canonical_name = ws.raw_sets.environments[env_idx].name.clone();
            if !config.allow_protected
                && let Some(protected_name) = ws.raw_sets.protected_env_name(Some(env_id))
            {
                return Err(format!(
                    "blocked modifying variable \"{key}\" in protected environment \"{protected_name}\" (pass --allow-protected to override)"
                ));
            }
            let list = &mut ws.raw_sets.environments[env_idx].variables;
            let (updated, var) = upsert_non_secret_var(list, key, value, enabled, description_opt)?;
            ("environment", Some(canonical_name), updated, None, var)
        }
        other => {
            return Err(format!(
                "invalid scope \"{other}\"; expected \"global\", \"folder\", or \"environment\""
            ));
        }
    };

    let leak_warnings = serialize_leak_findings(&leak_guard::scan_shared_variables(&[final_var]));

    if let Some(folder_id) = folder_id_opt {
        ws.write_folder_variables(folder_id)?;
    } else {
        ws.write_variables()?;
    }

    Ok(json!({
        "workspace": ws.name,
        "scope": scope_label,
        "target": target_label,
        "key": key,
        "enabled": enabled,
        "updated": updated,
        "leak_warnings": leak_warnings,
    }))
}

fn upsert_non_secret_var(
    list: &mut Vec<Variable>,
    key: &str,
    value: &str,
    enabled: bool,
    description: Option<&str>,
) -> Result<(bool, Variable), String> {
    if list.iter().any(|v| v.key == key && v.secret) {
        return Err(format!(
            "refused to overwrite secret variable \"{key}\" via plain MCP"
        ));
    }
    let idx = list
        .iter()
        .position(|v| v.enabled && v.key == key)
        .or_else(|| list.iter().position(|v| v.key == key));
    if let Some(i) = idx {
        list[i].value = value.to_string();
        list[i].enabled = enabled;
        list[i].secret = false;
        if let Some(desc) = description {
            list[i].description = desc.to_string();
        }
        Ok((true, list[i].clone()))
    } else {
        let mut var = Variable::new(key, value);
        var.enabled = enabled;
        var.secret = false;
        if let Some(desc) = description {
            var.description = desc.to_string();
        }
        list.push(var.clone());
        Ok((false, var))
    }
}

fn tool_import_collection(
    config: &McpServerConfig,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let content = str_arg(args, "content")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "\"content\" is required".to_string())?;
    let spec_path = str_arg(args, "spec_path")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target_folder_arg = str_arg(args, "target_folder")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut ws = load_writable_workspace(config, str_arg(args, "workspace"))?;
    let (format, mut bundle) = import::import_collection(content, spec_path)
        .map_err(|e| format!("failed to import collection: {e}"))?;

    if let Some(parent_path) = target_folder_arg {
        let (parent_id, _) = ensure_folder_path(&mut ws.collections, parent_path)?;
        for folder in &mut bundle.folders {
            if folder.parent.is_none() {
                folder.parent = Some(parent_id);
            }
        }
        for req in &mut bundle.requests {
            if req.folder.is_none() {
                req.folder = Some(parent_id);
            }
        }
    }

    let root_folder_id = bundle.root().map(|f| f.id);
    let imported_folders = bundle.folders.len();
    let imported_requests = bundle.requests.len();
    let imported_envs = bundle.environments.len();

    ws.collections.folders.extend(bundle.folders);
    ws.collections.repair();

    let has_folder_vars = !bundle.folder_vars.is_empty();
    for (fid, vars) in bundle.folder_vars {
        ws.raw_sets.folders.insert(fid, vars);
    }

    let has_envs = !bundle.environments.is_empty();
    for mut env in bundle.environments {
        env.name = unique_env_name(&ws, &env.name);
        ws.raw_sets.environments.push(env);
    }

    let mut leak_warning_count = 0usize;
    let mut request_ids = Vec::with_capacity(bundle.requests.len());
    for req in &bundle.requests {
        leak_warning_count += leak_guard::scan_request_draft(&req.draft).len();
        ws.write_request(req)?;
        request_ids.push(req.id.to_string());
    }
    ws.write_collections()?;
    if has_envs || (has_folder_vars && !ws.use_split) {
        ws.write_variables()?;
    }

    let root_folder_path = root_folder_id.map(|id| folder_path_slash(&ws.collections, Some(id)));
    let warnings: Vec<Value> = bundle
        .warnings
        .iter()
        .map(|w| {
            let detail = match &w.kind {
                WarningKind::ScriptSkipped => "script skipped".to_string(),
                WarningKind::UnsupportedAuth(a) => format!("unsupported auth: {a}"),
                WarningKind::UnsupportedBody(b) => format!("unsupported body: {b}"),
                WarningKind::Unsupported(u) => format!("unsupported: {u}"),
            };
            json!({
                "location": w.location,
                "detail": detail,
            })
        })
        .collect();

    Ok(json!({
        "workspace": ws.name,
        "format": import_format_label(format),
        "root_folder_id": root_folder_id.map(|id| id.to_string()),
        "root_folder_path": root_folder_path,
        "folders_imported": imported_folders,
        "requests_imported": imported_requests,
        "environments_imported": imported_envs,
        "request_ids": request_ids,
        "warnings": warnings,
        "leak_warning_count": leak_warning_count,
    }))
}

fn unique_env_name(ws: &WritableWorkspace, base: &str) -> String {
    let trimmed = base.trim();
    let base_name = if trimmed.is_empty() {
        "Imported"
    } else {
        trimmed
    };
    if !ws
        .raw_sets
        .environments
        .iter()
        .any(|e| e.name.trim().eq_ignore_ascii_case(base_name))
    {
        return base_name.to_string();
    }
    for n in 2..1000 {
        let candidate = format!("{base_name} ({n})");
        if !ws
            .raw_sets
            .environments
            .iter()
            .any(|e| e.name.trim().eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
    }
    format!("{base_name} ({})", Ulid::generate())
}

fn import_format_label(fmt: ImportFormat) -> &'static str {
    match fmt {
        ImportFormat::Postman => "postman",
        ImportFormat::OpenApi3 => "openapi3",
        ImportFormat::Swagger2 => "swagger2",
        ImportFormat::Insomnia => "insomnia",
        ImportFormat::Har => "har",
        ImportFormat::Bruno => "bruno",
    }
}

fn serialize_leak_findings(findings: &[LeakFinding]) -> Vec<Value> {
    findings
        .iter()
        .map(|f| {
            let kind = match f.kind {
                LeakKind::Jwt => "jwt",
                LeakKind::AwsAccessKey => "aws_access_key",
                LeakKind::ApiKeyPrefix => "api_key_prefix",
                LeakKind::PrivateKeyPem => "private_key_pem",
                LeakKind::SensitiveAuthLiteral => "sensitive_auth_literal",
            };
            json!({
                "location": f.location,
                "kind": kind,
                "preview": f.preview,
                "suggested_var": f.suggested_var,
            })
        })
        .collect()
}

fn parse_kv_arg(val: &Value, field_name: &str) -> Result<Vec<KeyValue>, String> {
    match val {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(obj) = item.as_object() else {
                    return Err(format!("\"{field_name}\" items must be objects"));
                };
                let key = obj
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("\"{field_name}\" item missing string \"key\""))?;
                let value = match obj.get("value") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                };
                let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let description = obj
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                out.push(KeyValue {
                    key: key.to_string(),
                    value,
                    enabled,
                    description,
                });
            }
            Ok(out)
        }
        Value::Object(map) => Ok(map
            .iter()
            .map(|(k, v)| {
                let value = match v {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                KeyValue::new(k, value)
            })
            .collect()),
        _ => Err(format!(
            "\"{field_name}\" must be an array of {{key, value}} objects or a key-value map"
        )),
    }
}

fn parse_body_arg(val: &Value) -> Result<BodyKind, String> {
    match val {
        Value::Null => Ok(BodyKind::None),
        Value::String(s) => {
            if s.is_empty() {
                Ok(BodyKind::None)
            } else {
                let trimmed = s.trim();
                let format = if (trimmed.starts_with('{') || trimmed.starts_with('['))
                    && serde_json::from_str::<Value>(trimmed).is_ok()
                {
                    RawFormat::Json
                } else {
                    RawFormat::Text
                };
                Ok(BodyKind::Raw {
                    format,
                    text: s.clone(),
                })
            }
        }
        Value::Object(obj) => {
            let Some(kind) = obj.get("kind").and_then(Value::as_str) else {
                let text = serde_json::to_string_pretty(val)
                    .map_err(|e| format!("invalid JSON body: {e}"))?;
                return Ok(BodyKind::Raw {
                    format: RawFormat::Json,
                    text,
                });
            };
            match kind.trim().to_ascii_lowercase().as_str() {
                "none" => Ok(BodyKind::None),
                "raw" => {
                    let format = match obj
                        .get("format")
                        .and_then(Value::as_str)
                        .unwrap_or("json")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "json" => RawFormat::Json,
                        "text" => RawFormat::Text,
                        "xml" => RawFormat::Xml,
                        other => return Err(format!("invalid raw body format \"{other}\"")),
                    };
                    let text = obj
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    Ok(BodyKind::Raw { format, text })
                }
                "json" => {
                    let text = if let Some(s) = obj.get("text").and_then(Value::as_str) {
                        s.to_string()
                    } else if let Some(v) = obj.get("value") {
                        serde_json::to_string_pretty(v)
                            .map_err(|e| format!("invalid JSON body value: {e}"))?
                    } else {
                        String::new()
                    };
                    Ok(BodyKind::Raw {
                        format: RawFormat::Json,
                        text,
                    })
                }
                "text" => Ok(BodyKind::Raw {
                    format: RawFormat::Text,
                    text: obj
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                }),
                "xml" => Ok(BodyKind::Raw {
                    format: RawFormat::Xml,
                    text: obj
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                }),
                "graphql" => {
                    let query = obj
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let variables = match obj.get("variables") {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Null) | None => String::new(),
                        Some(other) => serde_json::to_string_pretty(other)
                            .map_err(|e| format!("invalid graphql variables: {e}"))?,
                    };
                    let operation_name = obj
                        .get("operation_name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    Ok(BodyKind::GraphQl {
                        query,
                        variables,
                        operation_name,
                    })
                }
                "form_url_encoded" | "urlencoded" => {
                    let fields = match obj.get("fields") {
                        Some(v) => parse_kv_arg(v, "body.fields")?,
                        None => Vec::new(),
                    };
                    Ok(BodyKind::FormUrlEncoded { fields })
                }
                "form_data" => {
                    let kvs = match obj.get("fields") {
                        Some(v) => parse_kv_arg(v, "body.fields")?,
                        None => Vec::new(),
                    };
                    let fields = kvs
                        .into_iter()
                        .map(|kv| FormField {
                            key: kv.key,
                            enabled: kv.enabled,
                            description: kv.description,
                            value: FormValue::Text { value: kv.value },
                        })
                        .collect();
                    Ok(BodyKind::FormData { fields })
                }
                other => Err(format!("unsupported body kind \"{other}\"")),
            }
        }
        _ => Err("\"body\" must be a string, object, or null".to_string()),
    }
}

fn parse_script_arg(val: &Value, field_name: &str) -> Result<ScriptSlot, String> {
    match val {
        Value::Null => Ok(ScriptSlot::default()),
        Value::String(code) => Ok(ScriptSlot {
            enabled: !code.trim().is_empty(),
            code: code.clone(),
        }),
        Value::Object(obj) => {
            let code = obj
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let enabled = obj
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(!code.trim().is_empty());
            Ok(ScriptSlot { enabled, code })
        }
        _ => Err(format!(
            "\"{field_name}\" must be a string or {{enabled, code}} object"
        )),
    }
}

fn apply_grpc_arg(target: &mut crate::model::GrpcSettings, val: &Value) -> Result<(), String> {
    let Some(obj) = val.as_object() else {
        return Err("\"grpc\" must be an object".to_string());
    };
    if let Some(s) = obj.get("service").and_then(Value::as_str) {
        target.service = s.to_string();
    }
    if let Some(m) = obj.get("method").and_then(Value::as_str) {
        target.method = m.to_string();
    }
    if let Some(msg) = obj.get("message") {
        target.message = match msg {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => serde_json::to_string_pretty(other)
                .map_err(|e| format!("invalid grpc.message JSON: {e}"))?,
        };
    }
    if let Some(b) = obj.get("use_reflection").and_then(Value::as_bool) {
        target.use_reflection = b;
    }
    if let Some(b) = obj.get("use_tls").and_then(Value::as_bool) {
        target.use_tls = b;
    }
    if let Some(b) = obj.get("compression_gzip").and_then(Value::as_bool) {
        target.compression_gzip = b;
    }
    if let Some(ms) = obj.get("timeout_ms").and_then(Value::as_u64) {
        target.timeout_ms = ms;
    }
    if let Some(arr) = obj.get("proto_files").and_then(Value::as_array) {
        target.proto_files = arr
            .iter()
            .filter_map(Value::as_str)
            .map(PathBuf::from)
            .collect();
    }
    if let Some(arr) = obj.get("import_paths").and_then(Value::as_array) {
        target.import_paths = arr
            .iter()
            .filter_map(Value::as_str)
            .map(PathBuf::from)
            .collect();
    }
    Ok(())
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
