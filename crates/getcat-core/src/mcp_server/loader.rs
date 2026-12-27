//! Workspace and request loading (plus opt-in atomic persistence) for the local MCP server.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::crypto::{HybridKemKeyPair, decode_b64, vault::LocalSecrets, vault::TeamSecrets};
use crate::folders::Collections;
use crate::folders::migrate::migrate_groups;
use crate::model::{
    Environment, Method, RequestSettings, SavedRequest, Ulid, Variable, VariableSets,
};
use crate::store::Store;
use crate::store::codec::encode;
use crate::store::disk::{
    FolderFile, GlobalsFile, Layout, load_all_readonly, write_atomic, write_atomic_user,
};
use crate::store::location::DataLocation;
use crate::vars::compose_effective_variables;
use crate::workspace::{WorkspaceManager, WorkspaceStorage};

use super::McpServerConfig;

/// Resolved workspace identity, disk layout, and mount writability flag.
#[derive(Debug, Clone)]
pub struct ResolvedWorkspace {
    pub name: String,
    pub layout: Layout,
    pub read_only: bool,
}

/// Summary of a workspace visible to MCP clients.
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceInfo {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub active: bool,
    pub read_only: bool,
    pub path: String,
}

/// In-memory read-only snapshot of a workspace reloaded per tool call.
pub struct WorkspaceSnapshot {
    pub workspace_name: String,
    pub layout: Layout,
    pub collections: Collections,
    pub requests: Vec<SavedRequest>,
    pub sets: VariableSets,
    pub settings: RequestSettings,
    pub global_headers: Vec<crate::model::KeyValue>,
    pub cookies: crate::cookies::CookieFile,
    pub oauth_tokens: crate::auth::oauth2::TokenFile,
    pub warnings: Vec<String>,
}

/// Raw on-disk workspace state loaded for opt-in atomic authoring tools.
///
/// Unlike [`WorkspaceSnapshot`], `raw_sets` intentionally excludes machine-local overrides,
/// decrypted team secrets, and `--secret` CLI injections so writes never copy plaintext secrets
/// back into shared workspace files.
pub struct WritableWorkspace {
    pub name: String,
    pub layout: Layout,
    pub collections: Collections,
    pub requests: Vec<SavedRequest>,
    pub raw_sets: VariableSets,
    pub use_split: bool,
    pub strips_shared_secrets: bool,
}

impl WritableWorkspace {
    /// Atomically writes a single saved request file under `requests/<id>.json`.
    pub fn write_request(&self, request: &SavedRequest) -> Result<(), String> {
        let bytes = encode(request).map_err(|e| format!("failed to encode request: {e}"))?;
        let path = self.layout.request_path(request.id);
        write_shared_atomic(&self.layout, &path, &bytes)
    }

    /// Atomically persists the folder tree (and folder variables when in split layout).
    pub fn write_collections(&self) -> Result<(), String> {
        if self.use_split {
            for folder in &self.collections.folders {
                let vars = sanitize_shared_vars(
                    self.raw_sets.folder_vars(folder.id),
                    self.strips_shared_secrets,
                );
                let file = FolderFile {
                    folder: folder.clone(),
                    variables: vars,
                };
                let bytes = encode(&file).map_err(|e| format!("failed to encode folder: {e}"))?;
                let path = self.layout.folder_path(folder.id);
                write_shared_atomic(&self.layout, &path, &bytes)?;
            }
            Ok(())
        } else {
            let bytes = encode(&self.collections)
                .map_err(|e| format!("failed to encode collections: {e}"))?;
            write_shared_atomic(&self.layout, &self.layout.collections_path(), &bytes)
        }
    }

    /// Atomically persists globals and environments (plus folder variables in legacy layout).
    pub fn write_variables(&self) -> Result<(), String> {
        if self.use_split {
            let globals = GlobalsFile {
                globals: sanitize_shared_vars(&self.raw_sets.globals, self.strips_shared_secrets),
            };
            let g_bytes = encode(&globals).map_err(|e| format!("failed to encode globals: {e}"))?;
            write_shared_atomic(&self.layout, &self.layout.globals_path(), &g_bytes)?;

            for env in &self.raw_sets.environments {
                let sanitized = Environment {
                    id: env.id,
                    name: env.name.clone(),
                    variables: sanitize_shared_vars(&env.variables, self.strips_shared_secrets),
                    color: env.color.clone(),
                    protected: env.protected,
                    parent_id: env.parent_id,
                };
                let e_bytes =
                    encode(&sanitized).map_err(|e| format!("failed to encode environment: {e}"))?;
                let path = self.layout.environment_path(env.id);
                write_shared_atomic(&self.layout, &path, &e_bytes)?;
            }
            Ok(())
        } else {
            let bytes =
                encode(&self.raw_sets).map_err(|e| format!("failed to encode variables: {e}"))?;
            write_shared_atomic(&self.layout, &self.layout.variables_path(), &bytes)
        }
    }

    /// Atomically persists folder-scoped variables for `folder_id`.
    pub fn write_folder_variables(&self, folder_id: Ulid) -> Result<(), String> {
        if self.use_split {
            let folder = self
                .collections
                .get(folder_id)
                .ok_or_else(|| format!("folder \"{folder_id}\" not found"))?;
            let vars = sanitize_shared_vars(
                self.raw_sets.folder_vars(folder_id),
                self.strips_shared_secrets,
            );
            let file = FolderFile {
                folder: folder.clone(),
                variables: vars,
            };
            let bytes = encode(&file).map_err(|e| format!("failed to encode folder: {e}"))?;
            let path = self.layout.folder_path(folder_id);
            write_shared_atomic(&self.layout, &path, &bytes)
        } else {
            self.write_variables()
        }
    }
}

fn sanitize_shared_vars(vars: &[Variable], strip_secrets: bool) -> Vec<Variable> {
    vars.iter()
        .map(|v| {
            let mut copy = v.clone();
            if strip_secrets && copy.secret {
                copy.value.clear();
            }
            copy
        })
        .collect()
}

fn write_shared_atomic(layout: &Layout, path: &Path, bytes: &[u8]) -> Result<(), String> {
    let res = if layout.is_external() {
        write_atomic_user(path, bytes)
    } else {
        write_atomic(path, bytes)
    };
    res.map_err(|e| format!("failed to write {}: {e}", path.display()))
}

fn dir_has_json(dir: &Path) -> bool {
    std::fs::read_dir(dir).ok().is_some_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().is_some_and(|ext| ext == "json") && e.path().is_file())
    })
}

/// Resolves the GetCat app root strictly without creating directories or modifying files.
pub fn resolve_app_root(data_dir: Option<&Path>) -> Result<PathBuf, String> {
    let root = match data_dir {
        Some(dir) => dir.to_path_buf(),
        None => {
            let system = Store::default_root()
                .ok_or_else(|| "couldn't determine the GetCat data directory".to_string())?;
            DataLocation::new(system, None)
                .peek()
                .map_err(|e| e.to_string())?
        }
    };
    if !root.is_dir() {
        return Err(format!("data directory {} does not exist", root.display()));
    }
    Ok(root)
}

/// Lists all workspaces registered in `workspaces.json`, or a single Default entry if absent.
pub fn list_workspaces(config: &McpServerConfig) -> Result<Vec<WorkspaceInfo>, String> {
    let app_root = resolve_app_root(config.data_dir.as_deref())?;
    let mgr = WorkspaceManager::new(app_root.clone());
    let reg = mgr
        .peek_registry()
        .map_err(|e| format!("couldn't read workspaces registry: {e}"))?;
    let Some(reg) = reg else {
        return Ok(vec![WorkspaceInfo {
            id: "default".to_string(),
            name: "Default".to_string(),
            kind: "legacy_root",
            active: true,
            read_only: false,
            path: app_root.display().to_string(),
        }]);
    };
    let active_id = reg.active().map(|w| w.local_state_id);
    let list = reg
        .workspaces
        .iter()
        .map(|entry| {
            let kind = match entry.storage {
                WorkspaceStorage::LegacyRoot => "legacy_root",
                WorkspaceStorage::Managed => "managed",
                WorkspaceStorage::External { .. } => "external",
            };
            let path = entry.shared_root(&app_root);
            WorkspaceInfo {
                id: entry.workspace_id.to_string(),
                name: entry.name.clone(),
                kind,
                active: Some(entry.local_state_id) == active_id,
                read_only: entry.read_only,
                path: path.display().to_string(),
            }
        })
        .collect();
    Ok(list)
}

/// Returns `true` when `config.allow_write` is enabled and the target workspace resolves and is
/// not mounted read-only (fails closed when workspace resolution fails).
pub fn is_workspace_writable(config: &McpServerConfig, workspace_override: Option<&str>) -> bool {
    if !config.allow_write {
        return false;
    }
    match resolve_workspace(config, workspace_override) {
        Ok(ws) => !ws.read_only,
        Err(_) => false,
    }
}

/// Resolves workspace identity, layout, and read-only mount status.
pub fn resolve_workspace(
    config: &McpServerConfig,
    workspace_override: Option<&str>,
) -> Result<ResolvedWorkspace, String> {
    let spec = workspace_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            config
                .workspace
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    resolve_workspace_layout(config.data_dir.as_deref(), spec)
}

/// Loads raw on-disk workspace state for opt-in atomic write tools, enforcing `allow_write` and
/// workspace `read_only` mount status.
pub fn load_writable_workspace(
    config: &McpServerConfig,
    workspace_override: Option<&str>,
) -> Result<WritableWorkspace, String> {
    if !config.allow_write {
        return Err(
            "permission denied: write tools require --allow-write mode (read-only by default)"
                .to_string(),
        );
    }
    let resolved = resolve_workspace(config, workspace_override)?;
    if resolved.read_only {
        return Err(format!(
            "workspace \"{}\" is mounted read-only; write operation refused",
            resolved.name
        ));
    }
    let mut loaded = load_all_readonly(&resolved.layout);
    let mut collections = loaded.collections.take().unwrap_or_default();
    let mut raw_sets = loaded.variables.take().unwrap_or_default();
    migrate_groups(&mut collections, &mut loaded.requests, &mut raw_sets);

    let use_split = resolved.layout.is_split()
        || dir_has_json(&resolved.layout.folders_dir())
        || dir_has_json(&resolved.layout.environments_dir())
        || resolved.layout.globals_path().is_file();
    let strips_shared_secrets = loaded
        .workspace_meta
        .as_ref()
        .is_some_and(|m| m.security_policy.strips_shared_secrets());

    Ok(WritableWorkspace {
        name: resolved.name,
        layout: resolved.layout,
        collections,
        requests: loaded.requests,
        raw_sets,
        use_split,
        strips_shared_secrets,
    })
}

/// Loads a fresh read-only snapshot using precedence:
/// `workspace_override` -> `config.workspace` -> active workspace in registry -> legacy root.
pub fn load_workspace_snapshot(
    config: &McpServerConfig,
    workspace_override: Option<&str>,
) -> Result<WorkspaceSnapshot, String> {
    let resolved = resolve_workspace(config, workspace_override)?;
    let workspace_name = resolved.name;
    let layout = resolved.layout;
    let mut loaded = load_all_readonly(&layout);
    let mut warnings: Vec<String> = loaded
        .errors
        .iter()
        .map(|e| format!("skipped {}: {}", e.path.display(), e.message))
        .collect();

    let mut collections = loaded.collections.take().unwrap_or_default();
    let mut sets = loaded.variables.take().unwrap_or_default();
    migrate_groups(&mut collections, &mut loaded.requests, &mut sets);

    let local_overrides = loaded.local_overrides.take().unwrap_or_default();
    let team_secrets = load_team_secrets(config, &layout, &mut warnings)?;
    let mut local_secrets = LocalSecrets::default();
    for secret in &config.extra_secrets {
        if secret.enabled && !secret.key.trim().is_empty() {
            local_secrets.set_global(secret.key.clone(), secret.value.clone());
        }
    }
    sets =
        compose_effective_variables(&sets, &local_overrides, &local_secrets, &team_secrets, None)
            .sets;

    let base_settings = loaded.settings.take().unwrap_or_default().request;
    let ws_overrides = loaded.workspace_overrides.take().unwrap_or_default();
    let shared_defaults = loaded.workspace_meta.as_ref().map(|m| &m.default_request);
    let global_headers = shared_defaults
        .map(|d| d.headers.clone())
        .unwrap_or_default();
    let mut settings = ws_overrides.apply(&base_settings, shared_defaults);
    if config.insecure {
        settings.verify_tls = false;
    }

    Ok(WorkspaceSnapshot {
        workspace_name,
        layout,
        collections,
        requests: loaded.requests,
        sets,
        settings,
        global_headers,
        cookies: loaded.cookies.take().unwrap_or_default(),
        oauth_tokens: loaded.oauth_tokens.take().unwrap_or_default(),
        warnings,
    })
}

fn resolve_workspace_layout(
    data_dir: Option<&Path>,
    spec: Option<&str>,
) -> Result<ResolvedWorkspace, String> {
    if let Some(spec) = spec {
        let candidate = PathBuf::from(spec);
        if candidate.is_dir() {
            let name = candidate
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| spec.to_string());
            let read_only = resolve_app_root(data_dir)
                .ok()
                .and_then(|app_root| {
                    WorkspaceManager::new(app_root.clone())
                        .peek_registry()
                        .ok()?
                })
                .is_some_and(|reg| {
                    let cand_canon = candidate
                        .canonicalize()
                        .unwrap_or_else(|_| candidate.clone());
                    reg.workspaces.iter().any(|entry| {
                        let entry_path = match &entry.storage {
                            WorkspaceStorage::External { path } => path.clone(),
                            _ => return false,
                        };
                        let entry_canon = entry_path.canonicalize().unwrap_or(entry_path);
                        entry_canon == cand_canon && entry.read_only
                    })
                });
            return Ok(ResolvedWorkspace {
                name,
                layout: Layout::split(candidate.clone(), candidate, true),
                read_only,
            });
        }
        let app_root = resolve_app_root(data_dir)?;
        let mgr = WorkspaceManager::new(app_root.clone());
        let reg = mgr
            .peek_registry()
            .map_err(|e| format!("couldn't read workspaces registry: {e}"))?
            .ok_or_else(|| format!("workspace \"{spec}\" not found"))?;
        let entry = reg
            .find_by_name(spec)
            .ok_or_else(|| format!("workspace \"{spec}\" not found"))?;
        let layout = entry.layout(&app_root);
        if !layout.shared_root().is_dir() {
            return Err(format!(
                "workspace directory {} does not exist",
                layout.shared_root().display()
            ));
        }
        return Ok(ResolvedWorkspace {
            name: entry.name.clone(),
            layout,
            read_only: entry.read_only,
        });
    }

    let app_root = resolve_app_root(data_dir)?;
    let mgr = WorkspaceManager::new(app_root.clone());
    if let Ok(Some(reg)) = mgr.peek_registry()
        && let Some(active) = reg.active()
    {
        let layout = active.layout(&app_root);
        if layout.shared_root().is_dir() {
            return Ok(ResolvedWorkspace {
                name: active.name.clone(),
                layout,
                read_only: active.read_only,
            });
        }
    }
    Ok(ResolvedWorkspace {
        name: "Default".to_string(),
        layout: Layout::new(app_root),
        read_only: false,
    })
}

fn load_team_secrets(
    config: &McpServerConfig,
    layout: &Layout,
    warnings: &mut Vec<String>,
) -> Result<TeamSecrets, String> {
    if !layout.secrets_shared_path().is_file() {
        return Ok(TeamSecrets::default());
    }
    match load_identity(config.identity_file.as_deref())? {
        Some(identity) => {
            TeamSecrets::load_encrypted(&layout.secrets_shared_path(), None, &identity)
                .map_err(|e| format!("failed to decrypt secrets.shared.enc: {e}"))
        }
        None => {
            warnings.push(
                "secrets.shared.enc present but no identity key configured; shared secrets skipped"
                    .to_string(),
            );
            Ok(TeamSecrets::default())
        }
    }
}

fn load_identity(path: Option<&Path>) -> Result<Option<HybridKemKeyPair>, String> {
    if let Some(p) = path {
        let bytes =
            std::fs::read(p).map_err(|e| format!("couldn't read identity {}: {e}", p.display()))?;
        let kp = HybridKemKeyPair::from_secret_bytes(&bytes)
            .or_else(|_| {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|e| crate::crypto::CryptoError::InvalidEncoding(e.to_string()))?;
                let decoded = decode_b64(text)?;
                HybridKemKeyPair::from_secret_bytes(&decoded)
            })
            .map_err(|e| format!("invalid identity file {}: {e}", p.display()))?;
        return Ok(Some(kp));
    }
    if let Ok(b64) = std::env::var("GETCAT_IDENTITY_KEY")
        && !b64.trim().is_empty()
    {
        let decoded = decode_b64(&b64).map_err(|e| format!("invalid GETCAT_IDENTITY_KEY: {e}"))?;
        let kp = HybridKemKeyPair::from_secret_bytes(&decoded)
            .map_err(|e| format!("invalid GETCAT_IDENTITY_KEY: {e}"))?;
        return Ok(Some(kp));
    }
    Ok(None)
}

/// Formats a request's folder path using `/` separators (e.g. `"API/Users"`).
pub fn folder_path_slash(collections: &Collections, folder: Option<crate::model::Ulid>) -> String {
    let Some(id) = folder else {
        return String::new();
    };
    collections
        .chain(Some(id))
        .into_iter()
        .filter_map(|fid| collections.get(fid).map(|f| f.name.as_str()))
        .collect::<Vec<_>>()
        .join("/")
}

/// Formats a request's full path (`"API/Users/List Users"` or `"List Users"` if ungrouped).
pub fn request_full_path(collections: &Collections, req: &SavedRequest) -> String {
    let folder = folder_path_slash(collections, req.folder);
    if folder.is_empty() {
        req.name.clone()
    } else {
        format!("{folder}/{}", req.name)
    }
}

/// Resolves a saved request by `id` (ULID string) or `path` (`"Folder/Sub/Name"` or unique name).
pub fn find_request<'a>(
    collections: &Collections,
    requests: &'a [SavedRequest],
    id: Option<&str>,
    path: Option<&str>,
) -> Result<&'a SavedRequest, String> {
    if let Some(id_raw) = id.map(str::trim).filter(|s| !s.is_empty()) {
        return requests
            .iter()
            .find(|r| r.id.to_string().eq_ignore_ascii_case(id_raw))
            .ok_or_else(|| format!("request with id \"{id_raw}\" not found"));
    }

    let Some(path_raw) = path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("either \"id\" or \"path\" is required".to_string());
    };

    let normalized_query = normalize_slash_path(path_raw);
    if normalized_query.is_empty() {
        return Err("request path cannot be empty".to_string());
    }

    // First try exact full path match (`Folder/Sub/Request Name`).
    let exact_matches: Vec<&SavedRequest> = requests
        .iter()
        .filter(|r| normalize_slash_path(&request_full_path(collections, r)) == normalized_query)
        .collect();
    if exact_matches.len() == 1 {
        return Ok(exact_matches[0]);
    }
    if exact_matches.len() > 1 {
        return Err(format_ambiguous_error(
            path_raw,
            collections,
            &exact_matches,
        ));
    }

    // Fallback: unique request name match when the caller passed a bare name without `/`.
    if !normalized_query.contains('/') {
        let name_matches: Vec<&SavedRequest> = requests
            .iter()
            .filter(|r| r.name.trim().to_lowercase() == normalized_query)
            .collect();
        if name_matches.len() == 1 {
            return Ok(name_matches[0]);
        }
        if name_matches.len() > 1 {
            return Err(format_ambiguous_error(path_raw, collections, &name_matches));
        }
    }

    Err(format!("request \"{path_raw}\" not found"))
}

fn normalize_slash_path(raw: &str) -> String {
    raw.split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("/")
}

fn format_ambiguous_error(
    query: &str,
    collections: &Collections,
    matches: &[&SavedRequest],
) -> String {
    let options: Vec<String> = matches
        .iter()
        .take(10)
        .map(|r| format!("{} ({})", request_full_path(collections, r), r.id))
        .collect();
    format!(
        "request \"{query}\" is ambiguous; specify \"id\" from: {}",
        options.join(", ")
    )
}

/// Returns true for HTTP methods that mutate server state (blocked on protected environments).
pub fn is_mutating_method(method: Method) -> bool {
    matches!(
        method,
        Method::Post | Method::Put | Method::Patch | Method::Delete
    )
}

/// Converts a JSON object of string overrides into runtime overlay variables.
pub fn parse_variable_overrides(val: Option<&serde_json::Value>) -> Vec<Variable> {
    let Some(map) = val.and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(k, v)| {
            let key = k.trim();
            if key.is_empty() {
                return None;
            }
            let value = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Null => String::new(),
                other => other.to_string(),
            };
            Some(Variable::new(key, value))
        })
        .collect()
}
