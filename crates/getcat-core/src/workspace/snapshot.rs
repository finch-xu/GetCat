//! Read-only normalized workspace snapshot, secret extraction, leak scanning, and
//! canonical split-layout rendering shared by archive export and directory migration.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use crate::crypto::leak_guard::{
    LeakFinding, scan_headers, scan_request_draft, scan_shared_variables,
};
use crate::folders::Collections;
use crate::model::{Environment, SavedRequest, Ulid, Variable, VariableSets};
use crate::store::codec::encode;
use crate::store::disk::{
    COLLECTIONS_FILE, ENVIRONMENTS_DIR, FOLDERS_DIR, FolderFile, GLOBALS_FILE, GlobalsFile, Layout,
    LoadError, REQUESTS_DIR, VARIABLES_FILE, WORKSPACE_META_FILE, load_all_readonly,
};
use crate::store::location::open_shared;

use super::{WorkspaceError, WorkspaceMeta};

/// Scope of a secret variable found in workspace shared files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretScope {
    Global,
    Environment(Ulid),
    Folder(Ulid),
}

/// A variable marked `secret: true` that still carries a non-empty value in shared JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaintextSecretRef {
    pub scope: SecretScope,
    pub key: String,
    pub value: String,
}

/// One credential leak finding paired with a human-readable entity label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceLeakItem {
    pub entity_label: String,
    pub finding: LeakFinding,
}

/// Strictly read-only, normalized snapshot of a workspace's shareable state.
#[derive(Debug, Clone)]
pub struct NormalizedWorkspaceSnapshot {
    pub meta: Option<WorkspaceMeta>,
    pub requests: Vec<SavedRequest>,
    pub collections: Collections,
    pub variables: VariableSets,
    pub has_shared_secrets_file: bool,
    pub raw_shared_secrets: Option<Vec<u8>>,
    pub is_legacy_layout: bool,
    pub load_errors: Vec<LoadError>,
}

impl NormalizedWorkspaceSnapshot {
    /// Captures a read-only snapshot from `layout` without modifying or quarantining any file.
    pub fn capture(layout: &Layout) -> Self {
        let loaded = load_all_readonly(layout);
        let has_split_folders = dir_has_json(&layout.folders_dir());
        let has_split_envs = dir_has_json(&layout.environments_dir());
        let has_split_globals = layout.globals_path().is_file();
        let is_legacy_layout = !layout.is_split()
            || (layout.shared_root().join(COLLECTIONS_FILE).is_file() && !has_split_folders)
            || (layout.shared_root().join(VARIABLES_FILE).is_file()
                && !has_split_envs
                && !has_split_globals);

        let raw_shared_secrets = read_file_shared(&layout.secrets_shared_path());
        let has_shared_secrets_file = raw_shared_secrets.is_some();

        Self {
            meta: loaded.workspace_meta,
            requests: loaded.requests,
            collections: loaded.collections.unwrap_or_default(),
            variables: loaded.variables.unwrap_or_default(),
            has_shared_secrets_file,
            raw_shared_secrets,
            is_legacy_layout,
            load_errors: loaded.errors,
        }
    }

    /// Collects all variables marked `secret: true` that still contain non-empty plaintext values.
    pub fn plaintext_secrets(&self) -> Vec<PlaintextSecretRef> {
        let mut out = Vec::new();
        for v in &self.variables.globals {
            if v.secret && !v.value.is_empty() {
                out.push(PlaintextSecretRef {
                    scope: SecretScope::Global,
                    key: v.key.clone(),
                    value: v.value.clone(),
                });
            }
        }
        for env in &self.variables.environments {
            for v in &env.variables {
                if v.secret && !v.value.is_empty() {
                    out.push(PlaintextSecretRef {
                        scope: SecretScope::Environment(env.id),
                        key: v.key.clone(),
                        value: v.value.clone(),
                    });
                }
            }
        }
        for (fid, vars) in &self.variables.folders {
            for v in vars {
                if v.secret && !v.value.is_empty() {
                    out.push(PlaintextSecretRef {
                        scope: SecretScope::Folder(*fid),
                        key: v.key.clone(),
                        value: v.value.clone(),
                    });
                }
            }
        }
        out
    }

    /// Scans all requests and non-secret variables in the snapshot for hardcoded credentials.
    pub fn scan_leaks(&self) -> Vec<WorkspaceLeakItem> {
        let mut out = Vec::new();
        for req in &self.requests {
            let label = match req.folder {
                Some(fid) => {
                    let path = self.collections.path_label(fid);
                    if path.is_empty() {
                        req.name.clone()
                    } else {
                        format!("{path} / {}", req.name)
                    }
                }
                None => req.name.clone(),
            };
            for finding in scan_request_draft(&req.draft) {
                out.push(WorkspaceLeakItem {
                    entity_label: label.clone(),
                    finding,
                });
            }
        }
        for finding in scan_shared_variables(&self.variables.globals) {
            out.push(WorkspaceLeakItem {
                entity_label: "Globals".into(),
                finding,
            });
        }
        for env in &self.variables.environments {
            let label = format!("Env: {}", env.name);
            for finding in scan_shared_variables(&env.variables) {
                out.push(WorkspaceLeakItem {
                    entity_label: label.clone(),
                    finding,
                });
            }
        }
        for (fid, vars) in &self.variables.folders {
            let path = self.collections.path_label(*fid);
            let label = if path.is_empty() {
                format!("Folder: {fid}")
            } else {
                format!("Folder: {path}")
            };
            for finding in scan_shared_variables(vars) {
                out.push(WorkspaceLeakItem {
                    entity_label: label.clone(),
                    finding,
                });
            }
        }
        if let Some(meta) = &self.meta {
            for finding in scan_headers(&meta.default_request.headers) {
                out.push(WorkspaceLeakItem {
                    entity_label: "Workspace Global Headers".into(),
                    finding,
                });
            }
        }
        out
    }

    /// Renders canonical split-layout shared files in memory (`workspace.meta.json`,
    /// `globals.json`, `folders/*.json`, `environments/*.json`, `requests/*.json`).
    ///
    /// When `strip_secret_values` is true, variables marked `secret: true` have their values
    /// cleared so plaintext secrets never hit Git or shared exports.
    pub fn render_shared_files(
        &self,
        meta: &WorkspaceMeta,
        strip_secret_values: bool,
    ) -> Result<BTreeMap<PathBuf, Vec<u8>>, WorkspaceError> {
        let mut files = BTreeMap::new();
        files.insert(PathBuf::from(WORKSPACE_META_FILE), encode(meta)?);

        let globals = GlobalsFile {
            globals: sanitize_vars(&self.variables.globals, strip_secret_values),
        };
        files.insert(PathBuf::from(GLOBALS_FILE), encode(&globals)?);

        for folder in &self.collections.folders {
            let vars = self
                .variables
                .folders
                .get(&folder.id)
                .map(|v| sanitize_vars(v, strip_secret_values))
                .unwrap_or_default();
            let file = FolderFile {
                folder: folder.clone(),
                variables: vars,
            };
            files.insert(
                Path::new(FOLDERS_DIR).join(format!("{}.json", folder.id)),
                encode(&file)?,
            );
        }

        for env in &self.variables.environments {
            let sanitized_env = Environment {
                id: env.id,
                name: env.name.clone(),
                variables: sanitize_vars(&env.variables, strip_secret_values),
                color: env.color.clone(),
                protected: env.protected,
                parent_id: env.parent_id,
            };
            files.insert(
                Path::new(ENVIRONMENTS_DIR).join(format!("{}.json", env.id)),
                encode(&sanitized_env)?,
            );
        }

        for req in &self.requests {
            files.insert(
                Path::new(REQUESTS_DIR).join(format!("{}.json", req.id)),
                encode(req)?,
            );
        }

        Ok(files)
    }

    /// Counts `(requests, environments, folders)`.
    pub fn counts(&self) -> (usize, usize, usize) {
        (
            self.requests.len(),
            self.variables.environments.len(),
            self.collections.folders.len(),
        )
    }
}

pub(crate) fn read_file_shared(path: &Path) -> Option<Vec<u8>> {
    let mut file = open_shared(path).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn dir_has_json(dir: &Path) -> bool {
    std::fs::read_dir(dir).ok().is_some_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().is_some_and(|ext| ext == "json") && e.path().is_file())
    })
}

fn sanitize_vars(vars: &[Variable], strip_secret_values: bool) -> Vec<Variable> {
    vars.iter()
        .map(|v| {
            let mut copy = v.clone();
            if strip_secret_values && copy.secret {
                copy.value.clear();
            }
            copy
        })
        .collect()
}

/// Converts an arbitrary workspace name into a cross-platform safe file/folder stem.
pub fn sanitize_archive_stem(name: &str) -> String {
    const RESERVED_STEMS: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut trimmed = cleaned
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();
    if trimmed.is_empty() {
        return "workspace".to_string();
    }
    if trimmed.len() > 80 {
        let mut cut = 80;
        while !trimmed.is_char_boundary(cut) {
            cut -= 1;
        }
        trimmed.truncate(cut);
        trimmed = trimmed
            .trim_matches(|c: char| c == '.' || c.is_whitespace())
            .to_string();
        if trimmed.is_empty() {
            return "workspace".to_string();
        }
    }
    let prefix = trimmed.split('.').next().unwrap_or(&trimmed);
    if RESERVED_STEMS
        .iter()
        .any(|r| r.eq_ignore_ascii_case(prefix))
    {
        return format!("_{trimmed}");
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;
    use crate::model::{AuthConfig, RequestDraft, Variable};
    use crate::store::Store;
    use std::time::Duration;

    #[test]
    fn captures_legacy_layout_normalizes_and_strips_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_with_delay(dir.path().to_path_buf(), Duration::ZERO).unwrap();

        let folder = Folder::new("Orders", None);
        let mut req = SavedRequest::new("List Orders", RequestDraft::default());
        req.folder = Some(folder.id);
        req.draft.url = "https://api.example.com/orders".into();
        req.draft.auth = AuthConfig::Bearer {
            token: "ghp_1234567890abcdef1234567890abcdef1234".into(),
        };
        store.write_request(req.clone());
        store.write_collections(Collections {
            folders: vec![folder.clone()],
        });

        let mut env = Environment::new("prod");
        let mut sec = Variable::new("API_TOKEN", "super-secret-value");
        sec.secret = true;
        env.variables.push(sec);
        env.variables
            .push(Variable::new("BASE_URL", "https://api.example.com"));

        let mut f_sec = Variable::new("FOLDER_SECRET", "folder-secret-val");
        f_sec.secret = true;
        let mut fvars = BTreeMap::new();
        fvars.insert(folder.id, vec![f_sec]);

        let mut g_sec = Variable::new("GLOBAL_SECRET", "global-secret-val");
        g_sec.secret = true;

        store.write_variables(VariableSets {
            globals: vec![g_sec],
            environments: vec![env.clone()],
            active_environment: Some(env.id),
            folders: fvars,
            groups: BTreeMap::new(),
            ..Default::default()
        });
        assert!(store.flush());

        let layout = Layout::new(dir.path().to_path_buf());
        let snap = NormalizedWorkspaceSnapshot::capture(&layout);
        assert!(snap.is_legacy_layout);
        assert_eq!(snap.counts(), (1, 1, 1));
        assert_eq!(snap.plaintext_secrets().len(), 3);

        let leaks = snap.scan_leaks();
        assert!(!leaks.is_empty());
        assert_eq!(leaks[0].entity_label, "Orders / List Orders");

        let meta = WorkspaceMeta::new_unsigned(Ulid::generate(), "Orders WS");
        let rendered = snap.render_shared_files(&meta, true).unwrap();
        let env_bytes = rendered
            .get(&PathBuf::from(format!("environments/{}.json", env.id)))
            .unwrap();
        let env_str = std::str::from_utf8(env_bytes).unwrap();
        assert!(!env_str.contains("super-secret-value"));
        assert!(env_str.contains("API_TOKEN"));
        let folder_bytes = rendered
            .get(&PathBuf::from(format!("folders/{}.json", folder.id)))
            .unwrap();
        assert!(
            !std::str::from_utf8(folder_bytes)
                .unwrap()
                .contains("folder-secret-val")
        );
        let globals_bytes = rendered.get(&PathBuf::from("globals.json")).unwrap();
        assert!(
            !std::str::from_utf8(globals_bytes)
                .unwrap()
                .contains("global-secret-val")
        );
    }

    #[test]
    fn sanitizes_cross_platform_archive_stems() {
        assert_eq!(
            sanitize_archive_stem("My Team / API:v1"),
            "My Team _ API_v1"
        );
        assert_eq!(sanitize_archive_stem("CON"), "_CON");
        assert_eq!(sanitize_archive_stem("...   "), "workspace");
    }

    #[test]
    fn scan_leaks_flags_hardcoded_secret_in_workspace_global_headers() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_with_delay(dir.path().to_path_buf(), Duration::ZERO).unwrap();
        let mut meta = WorkspaceMeta::new_unsigned(Ulid::generate(), "WS");
        meta.default_request.headers = vec![
            crate::model::KeyValue::new("X-Template", "Bearer {{api_token}}"),
            crate::model::KeyValue::new(
                "X-Leaked-Jwt",
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature123456",
            ),
        ];
        store.write_workspace_meta(meta);
        assert!(store.flush());

        let layout = Layout::new(dir.path().to_path_buf());
        let snap = NormalizedWorkspaceSnapshot::capture(&layout);
        let leaks = snap.scan_leaks();
        assert_eq!(leaks.len(), 1, "{leaks:?}");
        assert_eq!(leaks[0].entity_label, "Workspace Global Headers");
        assert_eq!(leaks[0].finding.location, "Header: X-Leaked-Jwt");
    }
}
