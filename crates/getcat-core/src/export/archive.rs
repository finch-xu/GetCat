//! Workspace archive export and import (`.zip` and passphrase-encrypted `.getcat.enc`).
//!
//! Exports a workspace into a portable, normalized split-layout archive with explicit
//! control over team-safe secret stripping, optional local runtime backup, SHA-256 manifest
//! verification, and optional full-archive `PBKDF2-HMAC-SHA256 + ChaCha20-Poly1305` encryption.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Cursor, Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::crypto::vault::LocalSecrets;
use crate::crypto::{
    CryptoError, PassphraseEnvelope, open_passphrase_envelope, seal_passphrase_envelope,
};
use crate::model::{Ulid, now_ms};
use crate::store::codec::{StoreError, decode, encode};
use crate::store::disk::{
    COOKIES_FILE, DRAFTS_DIR, HISTORY_BODY_EXT, HISTORY_DIR, HISTORY_FILE, LOCAL_OVERRIDES_FILE,
    Layout, OAUTH_TOKENS_FILE, SECRETS_LOCAL_FILE, SECRETS_SHARED_FILE, WORKSPACE_META_FILE,
    write_atomic, write_atomic_user,
};
use crate::workspace::migrate::{
    MigrationTarget, commit_shared_files_transactional, resolve_path_readonly,
};
use crate::workspace::snapshot::{
    NormalizedWorkspaceSnapshot, read_file_shared, sanitize_archive_stem,
};
use crate::workspace::{
    DuplicateStrategy, DuplicateWorkspaceInfo, LOCAL_STATE_DIR, MANAGED_WORKSPACES_DIR,
    WorkspaceEncryptionMode, WorkspaceEntry, WorkspaceError, WorkspaceManager, WorkspaceMeta,
    WorkspaceRegistry, WorkspaceStorage, WorkspaceSyncConfig, git, next_color, normalize_name,
};

pub const ARCHIVE_MANIFEST_FILE: &str = "getcat-export.json";
pub const ARCHIVE_LOCAL_BACKUP_DIR: &str = ".getcat-backup-local";
pub const ARCHIVE_LOCAL_SECRETS_BACKUP_FILE: &str = "secrets.backup.enc";
pub const ARCHIVE_FORMAT_VERSION: u32 = 1;
const MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ARCHIVE_FILES: usize = 50_000;

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("Archive error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error("Invalid GetCat workspace archive: {0}")]
    InvalidArchive(String),
    #[error("Passphrase is required")]
    PassphraseRequired,
    #[error("Incorrect archive or backup passphrase")]
    InvalidPassphrase,
    #[error("Archive exceeds maximum allowed size (256 MiB)")]
    ArchiveTooLarge,
}

/// Export preset determining default safety and scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchivePreset {
    /// Shareable workspace package: normalized shared files only, secrets stripped by default.
    #[default]
    TeamShare,
    /// Complete backup including optional local runtime state and passphrase-wrapped local secrets.
    FullPersonalBackup,
}

/// Options controlling what gets included and encrypted in an exported workspace archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceArchiveOptions {
    pub preset: ArchivePreset,
    pub include_shared_secrets: bool,
    pub strip_plaintext_secrets: bool,
    pub include_local_overrides: bool,
    pub include_drafts: bool,
    pub include_history: bool,
    pub include_history_bodies: bool,
    pub include_cookies_and_tokens: bool,
    pub include_local_secrets: bool,
    pub local_secrets_passphrase: Option<String>,
    pub encrypt_entire_archive: bool,
    pub archive_passphrase: Option<String>,
}

impl Default for WorkspaceArchiveOptions {
    fn default() -> Self {
        Self {
            preset: ArchivePreset::TeamShare,
            include_shared_secrets: true,
            strip_plaintext_secrets: true,
            include_local_overrides: false,
            include_drafts: false,
            include_history: false,
            include_history_bodies: false,
            include_cookies_and_tokens: false,
            include_local_secrets: false,
            local_secrets_passphrase: None,
            encrypt_entire_archive: false,
            archive_passphrase: None,
        }
    }
}

/// Manifest stored at `<root>/getcat-export.json` inside every exported archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveManifest {
    pub format_version: u32,
    pub app_version: String,
    pub exported_at_ms: i64,
    pub workspace_id: Ulid,
    pub workspace_name: String,
    pub preset: ArchivePreset,
    pub encryption_mode: WorkspaceEncryptionMode,
    #[serde(default)]
    pub has_shared_secrets: bool,
    #[serde(default)]
    pub has_local_backup: bool,
    #[serde(default)]
    pub has_local_secrets_backup: bool,
    #[serde(default)]
    pub file_hashes: BTreeMap<String, String>,
}

/// Result summary of exporting a workspace archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportArchiveReport {
    pub output_path: PathBuf,
    pub file_count: usize,
    pub byte_size: u64,
    pub encrypted_archive: bool,
    pub stripped_secret_count: usize,
}

/// Read-only inspection result for a `.zip` or `.getcat.enc` workspace archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedArchive {
    pub path: PathBuf,
    pub is_encrypted_envelope: bool,
    pub locked: bool,
    pub manifest: Option<ArchiveManifest>,
    pub meta: Option<WorkspaceMeta>,
    pub workspace_name: String,
    pub encryption_mode: WorkspaceEncryptionMode,
    pub request_count: usize,
    pub folder_count: usize,
    pub environment_count: usize,
    pub has_shared_secrets: bool,
    pub has_local_backup: bool,
    pub has_local_secrets_backup: bool,
    pub duplicate_of: Option<DuplicateWorkspaceInfo>,
}

/// Options controlling archive import into a local workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportArchiveOptions {
    pub archive_path: PathBuf,
    pub archive_passphrase: Option<String>,
    pub local_secrets_passphrase: Option<String>,
    pub target: MigrationTarget,
    pub display_name: Option<String>,
    pub color: Option<String>,
    pub restore_local_backup: bool,
    pub duplicate_strategy: DuplicateStrategy,
    pub read_only: bool,
}

/// Exports the workspace described by `layout` into a `.zip` (or `.getcat.enc`) archive at `dest_path`.
pub fn export_workspace_archive(
    layout: &Layout,
    workspace_id: Ulid,
    workspace_name: &str,
    opts: &WorkspaceArchiveOptions,
    local_secrets: Option<&LocalSecrets>,
    dest_path: &Path,
) -> Result<ExportArchiveReport, ArchiveError> {
    if opts.encrypt_entire_archive && opts.archive_passphrase.as_deref().is_none_or(str::is_empty) {
        return Err(ArchiveError::PassphraseRequired);
    }

    let snapshot = NormalizedWorkspaceSnapshot::capture(layout);
    let mut meta = snapshot
        .meta
        .clone()
        .unwrap_or_else(|| WorkspaceMeta::new_unsigned(workspace_id, workspace_name));
    if meta.name.trim().is_empty() {
        meta.name = workspace_name.trim().to_string();
    }

    let encryption_mode = meta.security_policy.effective_encryption_mode();
    let strip_secrets =
        opts.strip_plaintext_secrets || meta.security_policy.strips_shared_secrets();
    let stripped_secret_count = if strip_secrets {
        snapshot.plaintext_secrets().len()
    } else {
        0
    };

    let shared_files = snapshot.render_shared_files(&meta, strip_secrets)?;
    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (rel, bytes) in shared_files {
        entries.insert(rel_path_to_unix(&rel), bytes);
    }

    let gitignore_bytes = read_file_shared(&layout.shared_root().join(".gitignore"))
        .unwrap_or_else(crate::workspace::git::default_gitignore_bytes);
    entries.insert(".gitignore".to_string(), gitignore_bytes);

    let mut has_shared_secrets = false;
    if opts.include_shared_secrets
        && let Some(raw_enc) = &snapshot.raw_shared_secrets
    {
        entries.insert(SECRETS_SHARED_FILE.to_string(), raw_enc.clone());
        has_shared_secrets = true;
    }

    let mut has_local_backup = false;
    let mut has_local_secrets_backup = false;

    if opts.preset == ArchivePreset::FullPersonalBackup {
        if opts.include_local_overrides {
            for name in [LOCAL_OVERRIDES_FILE, crate::store::WORKSPACE_OVERRIDES_FILE] {
                if let Some(bytes) = read_file_shared(&layout.local_root().join(name)) {
                    entries.insert(format!("{ARCHIVE_LOCAL_BACKUP_DIR}/{name}"), bytes);
                    has_local_backup = true;
                }
            }
        }
        if opts.include_drafts
            && let Ok(rd) = fs::read_dir(layout.drafts_dir())
        {
            for item in rd.flatten() {
                let path = item.path();
                if path.is_file()
                    && path.extension().is_some_and(|e| e == "json")
                    && let Some(bytes) = read_file_shared(&path)
                {
                    let fname = item.file_name().to_string_lossy().into_owned();
                    entries.insert(
                        format!("{ARCHIVE_LOCAL_BACKUP_DIR}/{DRAFTS_DIR}/{fname}"),
                        bytes,
                    );
                    has_local_backup = true;
                }
            }
        }
        if opts.include_history {
            if let Some(bytes) = read_file_shared(&layout.history_path()) {
                entries.insert(format!("{ARCHIVE_LOCAL_BACKUP_DIR}/{HISTORY_FILE}"), bytes);
                has_local_backup = true;
            }
            if opts.include_history_bodies
                && let Ok(rd) = fs::read_dir(layout.history_dir())
            {
                for item in rd.flatten() {
                    let path = item.path();
                    if path.is_file()
                        && path.extension().is_some_and(|e| e == HISTORY_BODY_EXT)
                        && let Some(bytes) = read_file_shared(&path)
                    {
                        let fname = item.file_name().to_string_lossy().into_owned();
                        entries.insert(
                            format!("{ARCHIVE_LOCAL_BACKUP_DIR}/{HISTORY_DIR}/{fname}"),
                            bytes,
                        );
                        has_local_backup = true;
                    }
                }
            }
        }
        if opts.include_cookies_and_tokens {
            for (name, path) in [
                (COOKIES_FILE, layout.cookies_path()),
                (OAUTH_TOKENS_FILE, layout.oauth_tokens_path()),
            ] {
                if let Some(bytes) = read_file_shared(&path) {
                    entries.insert(format!("{ARCHIVE_LOCAL_BACKUP_DIR}/{name}"), bytes);
                    has_local_backup = true;
                }
            }
        }
        if opts.include_local_secrets
            && let Some(secrets) = local_secrets
            && !secrets.is_empty()
        {
            let pass = opts
                .local_secrets_passphrase
                .as_deref()
                .filter(|p| !p.is_empty())
                .ok_or(ArchiveError::PassphraseRequired)?;
            let plain = serde_json::to_vec(secrets)
                .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            let envelope = seal_passphrase_envelope(meta.id, pass, &plain)?;
            let enc_bytes = encode(&envelope)?;
            entries.insert(
                format!("{ARCHIVE_LOCAL_BACKUP_DIR}/{ARCHIVE_LOCAL_SECRETS_BACKUP_FILE}"),
                enc_bytes,
            );
            has_local_backup = true;
            has_local_secrets_backup = true;
        }
    }

    let mut file_hashes = BTreeMap::new();
    for (rel, bytes) in &entries {
        file_hashes.insert(rel.clone(), sha256_hex(bytes));
    }

    let manifest = ArchiveManifest {
        format_version: ARCHIVE_FORMAT_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        exported_at_ms: now_ms(),
        workspace_id: meta.id,
        workspace_name: meta.name.clone(),
        preset: opts.preset,
        encryption_mode,
        has_shared_secrets,
        has_local_backup,
        has_local_secrets_backup,
        file_hashes,
    };
    let manifest_bytes = encode(&manifest)?;
    entries.insert(ARCHIVE_MANIFEST_FILE.to_string(), manifest_bytes);

    let root_folder = sanitize_archive_stem(&meta.name);
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let zip_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (rel, bytes) in &entries {
            writer.start_file(format!("{root_folder}/{rel}"), zip_opts)?;
            writer.write_all(bytes)?;
        }
        writer.finish()?;
    }
    let zip_bytes = cursor.into_inner();

    let output_bytes = if opts.encrypt_entire_archive {
        let pass = opts
            .archive_passphrase
            .as_deref()
            .filter(|p| !p.is_empty())
            .ok_or(ArchiveError::PassphraseRequired)?;
        let envelope = seal_passphrase_envelope(meta.id, pass, &zip_bytes)?;
        encode(&envelope)?
    } else {
        zip_bytes
    };

    write_atomic_user(dest_path, &output_bytes)?;
    Ok(ExportArchiveReport {
        output_path: dest_path.to_path_buf(),
        file_count: entries.len(),
        byte_size: output_bytes.len() as u64,
        encrypted_archive: opts.encrypt_entire_archive,
        stripped_secret_count,
    })
}

/// Inspects a `.zip` or `.getcat.enc` workspace archive without writing anything to disk.
pub fn inspect_workspace_archive(
    mgr: &WorkspaceManager,
    registry: &WorkspaceRegistry,
    archive_path: &Path,
    archive_passphrase: Option<&str>,
) -> Result<InspectedArchive, ArchiveError> {
    let raw = fs::read(archive_path)?;
    let (is_encrypted_envelope, zip_bytes_opt) =
        decode_archive_container(&raw, archive_passphrase)?;

    let Some(zip_bytes) = zip_bytes_opt else {
        let fallback_name = archive_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Workspace")
            .to_string();
        return Ok(InspectedArchive {
            path: archive_path.to_path_buf(),
            is_encrypted_envelope: true,
            locked: true,
            manifest: None,
            meta: None,
            workspace_name: fallback_name,
            encryption_mode: WorkspaceEncryptionMode::Passphrase,
            request_count: 0,
            folder_count: 0,
            environment_count: 0,
            has_shared_secrets: false,
            has_local_backup: false,
            has_local_secrets_backup: false,
            duplicate_of: None,
        });
    };

    let entries = read_zip_entries(&zip_bytes)?;
    let manifest = entries
        .get(ARCHIVE_MANIFEST_FILE)
        .map(|b| decode::<ArchiveManifest>(b))
        .transpose()?;
    let meta = entries
        .get(WORKSPACE_META_FILE)
        .map(|b| decode::<WorkspaceMeta>(b))
        .transpose()?;

    if manifest.is_none() && meta.is_none() && !entries.keys().any(|k| k.starts_with("requests/")) {
        return Err(ArchiveError::InvalidArchive(
            "archive does not contain GetCat workspace files".into(),
        ));
    }

    let request_count = entries
        .keys()
        .filter(|k| k.starts_with("requests/") && k.ends_with(".json"))
        .count();
    let folder_count = entries
        .keys()
        .filter(|k| k.starts_with("folders/") && k.ends_with(".json"))
        .count();
    let environment_count = entries
        .keys()
        .filter(|k| k.starts_with("environments/") && k.ends_with(".json"))
        .count();
    let has_shared_secrets = entries.contains_key(SECRETS_SHARED_FILE);
    let local_prefix = format!("{ARCHIVE_LOCAL_BACKUP_DIR}/");
    let has_local_backup = entries.keys().any(|k| k.starts_with(&local_prefix));
    let has_local_secrets_backup = entries.contains_key(&format!(
        "{ARCHIVE_LOCAL_BACKUP_DIR}/{ARCHIVE_LOCAL_SECRETS_BACKUP_FILE}"
    ));

    let ws_id = meta
        .as_ref()
        .map(|m| m.id)
        .or_else(|| manifest.as_ref().map(|m| m.workspace_id));
    let duplicate_of = ws_id.and_then(|id| {
        registry
            .find_by_workspace_id(id)
            .map(|w| DuplicateWorkspaceInfo {
                existing_local_state_id: w.local_state_id,
                existing_name: w.name.clone(),
                existing_path: w.shared_root(mgr.app_root()),
            })
    });

    let workspace_name = meta
        .as_ref()
        .map(|m| m.name.clone())
        .or_else(|| manifest.as_ref().map(|m| m.workspace_name.clone()))
        .unwrap_or_else(|| {
            archive_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Workspace")
                .to_string()
        });
    let encryption_mode = meta
        .as_ref()
        .map(|m| m.security_policy.effective_encryption_mode())
        .or_else(|| manifest.as_ref().map(|m| m.encryption_mode))
        .unwrap_or(WorkspaceEncryptionMode::LocalOnly);

    Ok(InspectedArchive {
        path: archive_path.to_path_buf(),
        is_encrypted_envelope,
        locked: false,
        manifest,
        meta,
        workspace_name,
        encryption_mode,
        request_count,
        folder_count,
        environment_count,
        has_shared_secrets,
        has_local_backup,
        has_local_secrets_backup,
        duplicate_of,
    })
}

/// Imports a `.zip` or `.getcat.enc` workspace archive into `opts.target` and registers it.
pub fn import_workspace_archive(
    mgr: &WorkspaceManager,
    registry: &mut WorkspaceRegistry,
    opts: &ImportArchiveOptions,
    local_master_key: Option<&[u8; 32]>,
) -> Result<WorkspaceEntry, ArchiveError> {
    let raw = fs::read(&opts.archive_path)?;
    let (is_encrypted, zip_bytes_opt) =
        decode_archive_container(&raw, opts.archive_passphrase.as_deref())?;
    let zip_bytes = match zip_bytes_opt {
        Some(b) => b,
        None if is_encrypted => return Err(ArchiveError::PassphraseRequired),
        None => unreachable!(),
    };

    let entries = read_zip_entries(&zip_bytes)?;
    let manifest = entries
        .get(ARCHIVE_MANIFEST_FILE)
        .map(|b| decode::<ArchiveManifest>(b))
        .transpose()?;
    if let Some(ref mf) = manifest {
        if mf.format_version > ARCHIVE_FORMAT_VERSION {
            return Err(ArchiveError::InvalidArchive(format!(
                "unsupported archive format version {}",
                mf.format_version
            )));
        }
        for (rel, expected_hash) in &mf.file_hashes {
            let Some(bytes) = entries.get(rel) else {
                return Err(ArchiveError::InvalidArchive(format!(
                    "manifest file missing from archive: {rel}"
                )));
            };
            if sha256_hex(bytes) != *expected_hash {
                return Err(ArchiveError::InvalidArchive(format!(
                    "checksum mismatch for {rel}"
                )));
            }
        }
    }

    let meta = entries
        .get(WORKSPACE_META_FILE)
        .map(|b| decode::<WorkspaceMeta>(b))
        .transpose()?;
    if manifest.is_none() && meta.is_none() && !entries.keys().any(|k| k.starts_with("requests/")) {
        return Err(ArchiveError::InvalidArchive(
            "archive does not contain GetCat workspace files".into(),
        ));
    }

    let workspace_id = meta
        .as_ref()
        .map(|m| m.id)
        .or_else(|| manifest.as_ref().map(|m| m.workspace_id))
        .unwrap_or_else(Ulid::generate);

    let default_name = meta
        .as_ref()
        .map(|m| m.name.clone())
        .or_else(|| manifest.as_ref().map(|m| m.workspace_name.clone()))
        .unwrap_or_else(|| "Imported Workspace".into());
    let display_name = match opts.display_name.as_deref().map(str::trim) {
        Some(n) if !n.is_empty() => normalize_name(n)?,
        _ => normalize_name(&default_name)?,
    };

    let existing_dup_id = registry
        .find_by_workspace_id(workspace_id)
        .map(|w| w.local_state_id);
    let relinking_id = match (existing_dup_id, opts.duplicate_strategy) {
        (Some(id), DuplicateStrategy::RelinkExisting) => Some(id),
        _ => None,
    };

    let managed_collision = matches!(opts.target, MigrationTarget::Managed)
        && opts.duplicate_strategy == DuplicateStrategy::OpenAsIndependentCopy
        && (existing_dup_id.is_some()
            || super::super::workspace::has_shared_workspace_data(
                &mgr.app_root()
                    .join(MANAGED_WORKSPACES_DIR)
                    .join(workspace_id.to_string()),
            ));

    let (workspace_id, local_state_id, id_rotated) = if managed_collision {
        let fresh = Ulid::generate();
        (fresh, fresh, true)
    } else {
        let lsid = match relinking_id {
            Some(id) => id,
            None if registry.get(workspace_id).is_some() => Ulid::generate(),
            None => workspace_id,
        };
        (workspace_id, lsid, false)
    };

    let target_shared_root = match &opts.target {
        MigrationTarget::Managed => mgr
            .app_root()
            .join(MANAGED_WORKSPACES_DIR)
            .join(workspace_id.to_string()),
        MigrationTarget::External(dir) => resolve_path_readonly(dir)?,
    };

    if target_shared_root.exists()
        && super::super::workspace::has_shared_workspace_data(&target_shared_root)
    {
        return Err(WorkspaceError::TargetNotEmpty(target_shared_root).into());
    }

    // Separate shared files from manifest & local backup files.
    let local_prefix = format!("{ARCHIVE_LOCAL_BACKUP_DIR}/");
    let mut shared_files: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
    for (rel, bytes) in &entries {
        if rel == ARCHIVE_MANIFEST_FILE || rel.starts_with(&local_prefix) {
            continue;
        }
        shared_files.insert(PathBuf::from(rel), bytes.clone());
    }
    if id_rotated {
        let mut updated_meta =
            meta.unwrap_or_else(|| WorkspaceMeta::new_unsigned(workspace_id, &display_name));
        updated_meta.id = workspace_id;
        updated_meta.name = display_name.clone();
        // Old signature covered the previous workspace_id; clear it so policy isn't flagged invalid.
        updated_meta.policy_signature = None;
        shared_files.insert(PathBuf::from(WORKSPACE_META_FILE), encode(&updated_meta)?);
    } else if !shared_files.contains_key(Path::new(WORKSPACE_META_FILE)) {
        let fallback_meta = WorkspaceMeta::new_unsigned(workspace_id, &display_name);
        shared_files.insert(PathBuf::from(WORKSPACE_META_FILE), encode(&fallback_meta)?);
    }

    let is_external = matches!(opts.target, MigrationTarget::External(_));
    fs::create_dir_all(&target_shared_root)?;
    let target_shared_root = fs::canonicalize(&target_shared_root)?;
    commit_shared_files_transactional(&target_shared_root, &shared_files, is_external)?;

    let is_git = is_external && git::detect_git_root(&target_shared_root).is_some();
    if is_git {
        let _ = git::ensure_gitignore(&target_shared_root);
    }

    // Restore optional local backup files into `local-state/<local_state_id>/`.
    let local_root = mgr
        .app_root()
        .join(LOCAL_STATE_DIR)
        .join(local_state_id.to_string());
    fs::create_dir_all(&local_root)?;

    if opts.restore_local_backup {
        for (rel, bytes) in &entries {
            let Some(sub_rel) = rel.strip_prefix(&local_prefix) else {
                continue;
            };
            if sub_rel == ARCHIVE_LOCAL_SECRETS_BACKUP_FILE {
                if let Some(pass) = opts
                    .local_secrets_passphrase
                    .as_deref()
                    .filter(|p| !p.is_empty())
                {
                    let envelope: PassphraseEnvelope = decode(bytes)?;
                    let plain = open_passphrase_envelope(&envelope, pass)
                        .map_err(|_| ArchiveError::InvalidPassphrase)?;
                    let secrets: LocalSecrets = serde_json::from_slice(&plain)
                        .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
                    if let Some(master) = local_master_key {
                        secrets.save_encrypted(&local_root.join(SECRETS_LOCAL_FILE), master)?;
                    }
                }
                continue;
            }
            let dest = local_root.join(sub_rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            write_atomic(&dest, bytes)?;
        }
    }

    let new_storage = match &opts.target {
        MigrationTarget::Managed => WorkspaceStorage::Managed,
        MigrationTarget::External(_) => WorkspaceStorage::External {
            path: target_shared_root,
        },
    };
    let new_sync = if is_git {
        WorkspaceSyncConfig::GitWatch
    } else {
        WorkspaceSyncConfig::None
    };

    let entry = if let Some(existing_id) = relinking_id {
        let slot = registry
            .get_mut(existing_id)
            .ok_or(WorkspaceError::NotFound(existing_id))?;
        slot.storage = new_storage;
        slot.sync = new_sync;
        slot.name = display_name;
        if opts.color.is_some() {
            slot.color = opts.color.clone();
        }
        slot.read_only = opts.read_only;
        slot.last_opened_at = now_ms();
        slot.clone()
    } else {
        let entry = WorkspaceEntry {
            local_state_id,
            workspace_id,
            name: display_name,
            color: opts
                .color
                .clone()
                .or_else(|| Some(next_color(registry.workspaces.len()))),
            storage: new_storage,
            sync: new_sync,
            read_only: opts.read_only,
            is_default: false,
            last_opened_at: now_ms(),
        };
        registry.workspaces.push(entry.clone());
        entry
    };
    registry.active_workspace_id = Some(entry.local_state_id);
    mgr.save_registry(registry)?;
    Ok(entry)
}

fn decode_archive_container(
    raw: &[u8],
    passphrase: Option<&str>,
) -> Result<(bool, Option<Vec<u8>>), ArchiveError> {
    if raw.starts_with(b"PK\x03\x04") || raw.starts_with(b"PK\x05\x06") {
        return Ok((false, Some(raw.to_vec())));
    }
    let envelope: PassphraseEnvelope = decode(raw).map_err(|_| {
        ArchiveError::InvalidArchive(
            "file is neither a valid ZIP nor an encrypted GetCat archive".into(),
        )
    })?;
    let Some(pass) = passphrase.filter(|p| !p.is_empty()) else {
        return Ok((true, None));
    };
    let plain =
        open_passphrase_envelope(&envelope, pass).map_err(|_| ArchiveError::InvalidPassphrase)?;
    Ok((true, Some(plain.to_vec())))
}

fn read_zip_entries(zip_bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, ArchiveError> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))?;
    if archive.len() > MAX_ARCHIVE_FILES {
        return Err(ArchiveError::ArchiveTooLarge);
    }

    let mut raw_entries: Vec<(Vec<String>, Vec<u8>)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for i in 0..archive.len() {
        let file = archive.by_index(i)?;
        if file.is_dir() {
            continue;
        }
        let entry_name = file.name()?.into_owned();
        let segments = validate_zip_segments(&entry_name)?;
        if segments.is_empty() {
            continue;
        }
        let remaining = MAX_ARCHIVE_UNCOMPRESSED_BYTES.saturating_sub(total_bytes);
        if file.size() > remaining {
            return Err(ArchiveError::ArchiveTooLarge);
        }
        let mut buf = Vec::new();
        let mut limited = file.take(remaining + 1);
        limited.read_to_end(&mut buf)?;
        if buf.len() as u64 > remaining {
            return Err(ArchiveError::ArchiveTooLarge);
        }
        total_bytes += buf.len() as u64;
        raw_entries.push((segments, buf));
    }

    if raw_entries.is_empty() {
        return Err(ArchiveError::InvalidArchive("archive is empty".into()));
    }

    // Strip a single common top-level wrapper folder when present (e.g., `<workspace-name>/...`).
    let first_segments: BTreeSet<&str> = raw_entries
        .iter()
        .filter(|(segs, _)| segs.len() >= 2)
        .map(|(segs, _)| segs[0].as_str())
        .collect();
    let all_nested = raw_entries.iter().all(|(segs, _)| segs.len() >= 2);
    let strip_root = all_nested && first_segments.len() == 1;

    let mut out = BTreeMap::new();
    for (segs, bytes) in raw_entries {
        let rel = if strip_root {
            segs[1..].join("/")
        } else {
            segs.join("/")
        };
        if out.contains_key(&rel) {
            return Err(ArchiveError::InvalidArchive(format!(
                "duplicate archive entry: {rel}"
            )));
        }
        out.insert(rel, bytes);
    }
    Ok(out)
}

fn validate_zip_segments(name: &str) -> Result<Vec<String>, ArchiveError> {
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(ArchiveError::InvalidArchive(format!(
            "absolute path not allowed: {name}"
        )));
    }
    let mut segments = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." || seg.contains(':') || seg.contains('\0') {
            return Err(ArchiveError::InvalidArchive(format!(
                "unsafe archive entry path: {name}"
            )));
        }
        segments.push(seg.to_string());
    }
    Ok(segments)
}

fn rel_path_to_unix(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::encode_hex(&Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;
    use crate::model::{Environment, RequestDraft, SavedRequest, Variable, VariableSets};
    use crate::store::Store;
    use std::time::Duration;

    #[test]
    fn team_share_export_strips_secrets_and_roundtrips_into_external_git_dir() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();
        let ws = mgr
            .create_managed(&mut reg, "API / Team", None, "Alice", None, None)
            .unwrap();
        let layout = ws.layout(&app_root);
        let store = Store::open_layout_with_delay(layout.clone(), Duration::ZERO).unwrap();

        let folder = Folder::new("Orders", None);
        let mut req = SavedRequest::new("Get Orders", RequestDraft::default());
        req.folder = Some(folder.id);
        store.write_request(req.clone());
        store.write_collections_split(
            crate::folders::Collections {
                folders: vec![folder.clone()],
            },
            &BTreeMap::new(),
            true,
        );

        let mut env = Environment::new("prod");
        let mut sec = Variable::new("SECRET_KEY", "plain-should-be-stripped");
        sec.secret = true;
        env.variables.push(sec);
        env.variables
            .push(Variable::new("BASE_URL", "https://orders.example.com"));
        store.write_variables_split(
            VariableSets {
                globals: vec![],
                environments: vec![env.clone()],
                active_environment: Some(env.id),
                folders: BTreeMap::new(),
                groups: BTreeMap::new(),
                ..Default::default()
            },
            false,
        );
        store.write_cookies(crate::cookies::CookieFile::default());
        assert!(store.flush());

        let zip_path = dir.path().join("team.zip");
        let report = export_workspace_archive(
            &layout,
            ws.workspace_id,
            &ws.name,
            &WorkspaceArchiveOptions::default(),
            None,
            &zip_path,
        )
        .unwrap();
        assert!(!report.encrypted_archive);
        assert_eq!(report.stripped_secret_count, 1);

        let inspected = inspect_workspace_archive(&mgr, &reg, &zip_path, None).unwrap();
        assert!(!inspected.locked);
        assert_eq!(inspected.request_count, 1);
        assert_eq!(inspected.folder_count, 1);
        assert_eq!(inspected.environment_count, 1);
        assert!(!inspected.has_local_backup);
        assert!(inspected.duplicate_of.is_some());

        // Import into a Git external directory as an independent copy.
        let git_repo = dir.path().join("cloned-repo");
        fs::create_dir_all(git_repo.join(".git")).unwrap();
        let ext_target = git_repo.join(".getcat");
        let imported = import_workspace_archive(
            &mgr,
            &mut reg,
            &ImportArchiveOptions {
                archive_path: zip_path,
                archive_passphrase: None,
                local_secrets_passphrase: None,
                target: MigrationTarget::External(ext_target.clone()),
                display_name: Some("API Team (Imported)".into()),
                color: None,
                restore_local_backup: false,
                duplicate_strategy: DuplicateStrategy::OpenAsIndependentCopy,
                read_only: false,
            },
            None,
        )
        .unwrap();
        assert_ne!(imported.local_state_id, ws.local_state_id);
        assert_eq!(imported.sync, WorkspaceSyncConfig::GitWatch);
        assert!(!ext_target.join(ARCHIVE_MANIFEST_FILE).exists());
        let env_raw = fs::read_to_string(
            ext_target
                .join("environments")
                .join(format!("{}.json", env.id)),
        )
        .unwrap();
        assert!(!env_raw.contains("plain-should-be-stripped"));
    }

    #[test]
    fn full_encrypted_backup_roundtrips_local_secrets_and_rejects_wrong_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();
        let ws = mgr
            .create_managed(&mut reg, "Personal Backup", None, "Alice", None, None)
            .unwrap();
        let layout = ws.layout(&app_root);
        let store = Store::open_layout_with_delay(layout.clone(), Duration::ZERO).unwrap();
        store.write_request(SavedRequest::new("Ping", RequestDraft::default()));
        assert!(store.flush());

        let mut local_secrets = LocalSecrets::default();
        local_secrets.set_global("MY_PAT", "pat-xyz-999");

        let enc_path = dir.path().join("backup.getcat.enc");
        let opts = WorkspaceArchiveOptions {
            preset: ArchivePreset::FullPersonalBackup,
            include_shared_secrets: true,
            strip_plaintext_secrets: true,
            include_local_overrides: false,
            include_drafts: false,
            include_history: false,
            include_history_bodies: false,
            include_cookies_and_tokens: false,
            include_local_secrets: true,
            local_secrets_passphrase: Some("vault-pass-1".into()),
            encrypt_entire_archive: true,
            archive_passphrase: Some("outer-pass-2".into()),
        };
        let report = export_workspace_archive(
            &layout,
            ws.workspace_id,
            &ws.name,
            &opts,
            Some(&local_secrets),
            &enc_path,
        )
        .unwrap();
        assert!(report.encrypted_archive);

        // Inspect without passphrase returns locked=true.
        let locked_insp = inspect_workspace_archive(&mgr, &reg, &enc_path, None).unwrap();
        assert!(locked_insp.is_encrypted_envelope);
        assert!(locked_insp.locked);

        // Wrong passphrase fails.
        assert!(matches!(
            inspect_workspace_archive(&mgr, &reg, &enc_path, Some("wrong")),
            Err(ArchiveError::InvalidPassphrase)
        ));

        // Correct passphrase unlocks metadata & detects local backup.
        let unlocked =
            inspect_workspace_archive(&mgr, &reg, &enc_path, Some("outer-pass-2")).unwrap();
        assert!(!unlocked.locked);
        assert!(unlocked.has_local_backup);
        assert!(unlocked.has_local_secrets_backup);

        // Import into a second app root with a new master key.
        let app_root_2 = dir.path().join("app2");
        let mgr2 = WorkspaceManager::new(app_root_2.clone());
        let mut reg2 = mgr2.load_or_init().unwrap();
        let new_master = [42u8; 32];
        let imported = import_workspace_archive(
            &mgr2,
            &mut reg2,
            &ImportArchiveOptions {
                archive_path: enc_path,
                archive_passphrase: Some("outer-pass-2".into()),
                local_secrets_passphrase: Some("vault-pass-1".into()),
                target: MigrationTarget::Managed,
                display_name: None,
                color: None,
                restore_local_backup: true,
                duplicate_strategy: DuplicateStrategy::OpenAsIndependentCopy,
                read_only: false,
            },
            Some(&new_master),
        )
        .unwrap();

        let restored = LocalSecrets::load_encrypted(
            &imported.local_root(&app_root_2).join(SECRETS_LOCAL_FILE),
            &new_master,
        )
        .unwrap();
        assert_eq!(restored.get_global("MY_PAT"), Some("pat-xyz-999"));
    }

    #[test]
    fn rejects_zip_slip_paths() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let mgr = WorkspaceManager::new(app_root);
        let reg = mgr.load_or_init().unwrap();

        let malicious = dir.path().join("evil.zip");
        {
            let file = fs::File::create(&malicious).unwrap();
            let mut writer = ZipWriter::new(file);
            writer
                .start_file("../evil.json", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"{}").unwrap();
            writer.finish().unwrap();
        }
        assert!(matches!(
            inspect_workspace_archive(&mgr, &reg, &malicious, None),
            Err(ArchiveError::InvalidArchive(_))
        ));
    }

    #[test]
    fn managed_side_by_side_backup_import_assigns_fresh_workspace_id() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();
        let ws = mgr
            .create_managed(&mut reg, "Original Managed", None, "Alice", None, None)
            .unwrap();
        let layout = ws.layout(&app_root);
        let store = Store::open_layout_with_delay(layout.clone(), Duration::ZERO).unwrap();
        store.write_request(SavedRequest::new("Health", RequestDraft::default()));
        assert!(store.flush());

        let zip_path = dir.path().join("managed-backup.zip");
        export_workspace_archive(
            &layout,
            ws.workspace_id,
            &ws.name,
            &WorkspaceArchiveOptions::default(),
            None,
            &zip_path,
        )
        .unwrap();

        let restored = import_workspace_archive(
            &mgr,
            &mut reg,
            &ImportArchiveOptions {
                archive_path: zip_path,
                archive_passphrase: None,
                local_secrets_passphrase: None,
                target: MigrationTarget::Managed,
                display_name: Some("Restored Copy".into()),
                color: None,
                restore_local_backup: false,
                duplicate_strategy: DuplicateStrategy::OpenAsIndependentCopy,
                read_only: false,
            },
            None,
        )
        .unwrap();

        assert_ne!(restored.workspace_id, ws.workspace_id);
        assert_ne!(restored.local_state_id, ws.local_state_id);
        assert_eq!(restored.storage, WorkspaceStorage::Managed);
        assert_ne!(restored.shared_root(&app_root), ws.shared_root(&app_root));
        assert!(restored.shared_root(&app_root).join("requests").is_dir());
    }
}
