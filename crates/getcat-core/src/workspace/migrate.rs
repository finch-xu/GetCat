//! Guided, transactional workspace directory migration with simultaneous encryption
//! configuration, secret migration, layout normalization, and Git repository setup.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::crypto::vault::{LocalSecrets, TeamSecretEntry, TeamSecrets};
use crate::crypto::{
    AdminSigningKeyPair, HybridKemKeyPair, seal_envelope, seal_passphrase_envelope,
};
use crate::model::{Ulid, now_ms};
use crate::store::codec::encode;
use crate::store::disk::{
    ENVIRONMENTS_DIR, FOLDERS_DIR, FilePerms, REQUESTS_DIR, SECRETS_SHARED_FILE, temp_file_in,
};
use crate::workspace::snapshot::{NormalizedWorkspaceSnapshot, SecretScope, WorkspaceLeakItem};
use crate::workspace::{
    LOCAL_STATE_DIR, MANAGED_WORKSPACES_DIR, RecipientRole, WorkspaceEncryptionMode,
    WorkspaceEntry, WorkspaceError, WorkspaceManager, WorkspaceMeta, WorkspaceRegistry,
    WorkspaceStorage, WorkspaceSyncConfig, copy_local_runtime_files, dir_is_writable, git,
    has_shared_workspace_data, next_color, normalize_name,
};

const MIGRATION_MARKER: &str = ".getcat-migration-in-progress";

/// Destination storage target for workspace migration or archive import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationTarget {
    External(PathBuf),
    Managed,
}

/// Whether migration moves the existing workspace entry or clones into a brand-new workspace ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MigrationMode {
    #[default]
    MoveAndSwitch,
    CloneAsNew,
}

/// How plaintext `secret: true` variables (and existing local secrets) are handled during migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretMigrationPolicy {
    /// Strip plaintext secrets from shared JSON files and store them in machine-local `secrets.enc`.
    KeepLocalOnly,
    /// Strip plaintext secrets from shared JSON files and encrypt them into `secrets.shared.enc`.
    PromoteToTeamSecrets {
        allowed_hosts: Vec<String>,
        include_existing_local_secrets: bool,
    },
    /// Leave secret variable values in shared JSON (only valid for `WorkspaceEncryptionMode::Plaintext`).
    KeepPlaintext,
}

/// Optional initial team recipient to authorize during migration into `PostQuantumTeam` mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialRecipient {
    pub label: String,
    pub kem_public_key_b64: String,
    pub role: RecipientRole,
}

/// Read-only pre-flight report before executing workspace migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationPreflight {
    pub source_storage: WorkspaceStorage,
    pub source_shared_root: PathBuf,
    pub target_shared_root: PathBuf,
    pub is_git_repo: bool,
    pub git_root: Option<PathBuf>,
    pub git_branch: Option<String>,
    pub target_is_git_root_with_files: bool,
    pub suggested_subdir: Option<PathBuf>,
    pub target_writable: bool,
    pub target_has_workspace_data: bool,
    pub overlapping: bool,
    pub is_legacy_layout: bool,
    pub request_count: usize,
    pub folder_count: usize,
    pub environment_count: usize,
    pub plaintext_secret_count: usize,
    pub has_shared_secrets_file: bool,
    pub has_local_secrets_file: bool,
    pub leak_findings: Vec<WorkspaceLeakItem>,
}

/// Options controlling transactional workspace migration.
#[derive(Clone, PartialEq, Eq)]
pub struct MigrationOptions {
    pub target: MigrationTarget,
    pub mode: MigrationMode,
    pub target_encryption_mode: WorkspaceEncryptionMode,
    pub creator_label: String,
    pub passphrase: Option<String>,
    pub initial_recipients: Vec<InitialRecipient>,
    pub secret_policy: SecretMigrationPolicy,
    pub enable_git_watch: bool,
    pub write_gitignore: bool,
    pub cleanup_source_managed: bool,
    pub new_name: Option<String>,
}

impl std::fmt::Debug for MigrationOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrationOptions")
            .field("target", &self.target)
            .field("mode", &self.mode)
            .field("target_encryption_mode", &self.target_encryption_mode)
            .field("creator_label", &self.creator_label)
            .field(
                "passphrase",
                &self.passphrase.as_deref().map(crate::model::redact_secret),
            )
            .field("initial_recipients", &self.initial_recipients)
            .field("secret_policy", &self.secret_policy)
            .field("enable_git_watch", &self.enable_git_watch)
            .field("write_gitignore", &self.write_gitignore)
            .field("cleanup_source_managed", &self.cleanup_source_managed)
            .field("new_name", &self.new_name)
            .finish()
    }
}

/// Outcome summary of a completed workspace migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    pub entry: WorkspaceEntry,
    pub target_shared_root: PathBuf,
    pub files_written: usize,
    pub migrated_to_local_secrets: usize,
    pub promoted_to_team_secrets: usize,
    pub cleaned_source: bool,
    pub git_branch: Option<String>,
}

impl WorkspaceManager {
    /// Performs a strictly read-only pre-flight check for migrating `local_state_id` to `target`.
    pub fn preflight_migration(
        &self,
        registry: &WorkspaceRegistry,
        local_state_id: Ulid,
        target: &MigrationTarget,
    ) -> Result<MigrationPreflight, WorkspaceError> {
        let entry = registry
            .get(local_state_id)
            .ok_or(WorkspaceError::NotFound(local_state_id))?;
        let layout = entry.layout(&self.app_root);
        let source_shared_root = resolve_path_readonly(&entry.shared_root(&self.app_root))
            .unwrap_or_else(|_| entry.shared_root(&self.app_root));

        let target_shared_root = match target {
            MigrationTarget::Managed => self
                .app_root
                .join(MANAGED_WORKSPACES_DIR)
                .join(entry.workspace_id.to_string()),
            MigrationTarget::External(path) => resolve_path_readonly(path)?,
        };

        let overlapping = match target {
            MigrationTarget::Managed => matches!(entry.storage, WorkspaceStorage::Managed),
            MigrationTarget::External(_) => {
                directories_overlap(&source_shared_root, &target_shared_root)
            }
        };

        let target_has_workspace_data =
            target_shared_root.is_dir() && has_shared_workspace_data(&target_shared_root);
        let target_writable = check_target_writable_readonly(&target_shared_root);

        let git_root = match target {
            MigrationTarget::External(_) => detect_git_root_for_target(&target_shared_root),
            MigrationTarget::Managed => None,
        };
        let is_git_repo = git_root.is_some();
        let git_branch = git_root.as_deref().and_then(git::current_git_branch);
        let target_is_git_root_with_files = git_root.as_ref().is_some_and(|root| {
            let root_canon = resolve_path_readonly(root).unwrap_or_else(|_| root.clone());
            root_canon == target_shared_root && dir_has_non_git_entries(&target_shared_root)
        });
        let suggested_subdir = if target_is_git_root_with_files {
            Some(target_shared_root.join(".getcat"))
        } else {
            None
        };

        let snapshot = NormalizedWorkspaceSnapshot::capture(&layout);
        let (request_count, environment_count, folder_count) = snapshot.counts();
        let plaintext_secret_count = snapshot.plaintext_secrets().len();
        let leak_findings = snapshot.scan_leaks();
        let has_local_secrets_file = layout.secrets_local_path().is_file();

        Ok(MigrationPreflight {
            source_storage: entry.storage.clone(),
            source_shared_root,
            target_shared_root,
            is_git_repo,
            git_root,
            git_branch,
            target_is_git_root_with_files,
            suggested_subdir,
            target_writable,
            target_has_workspace_data,
            overlapping,
            is_legacy_layout: snapshot.is_legacy_layout,
            request_count,
            folder_count,
            environment_count,
            plaintext_secret_count,
            has_shared_secrets_file: snapshot.has_shared_secrets_file,
            has_local_secrets_file,
            leak_findings,
        })
    }

    /// Executes a transactional workspace migration: normalizes layout, updates encryption policy,
    /// migrates/strips secrets, commits files via staging + rollback, and updates `workspaces.json`.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_migration(
        &self,
        registry: &mut WorkspaceRegistry,
        local_state_id: Ulid,
        opts: &MigrationOptions,
        existing_local_secrets: &LocalSecrets,
        existing_team_secrets: &TeamSecrets,
        local_master_key: Option<&[u8; 32]>,
        admin_signing: Option<&AdminSigningKeyPair>,
        creator_kem: Option<&HybridKemKeyPair>,
    ) -> Result<MigrationReport, WorkspaceError> {
        let entry = registry
            .get(local_state_id)
            .ok_or(WorkspaceError::NotFound(local_state_id))?
            .clone();

        if opts.target_encryption_mode.strips_shared_secrets()
            && matches!(opts.secret_policy, SecretMigrationPolicy::KeepPlaintext)
        {
            return Err(WorkspaceError::AdminRequired);
        }
        if matches!(
            opts.secret_policy,
            SecretMigrationPolicy::PromoteToTeamSecrets { .. }
        ) && !opts.target_encryption_mode.supports_team_secrets()
        {
            return Err(WorkspaceError::AdminRequired);
        }
        if opts.target_encryption_mode == WorkspaceEncryptionMode::Passphrase
            && opts.passphrase.as_deref().is_none_or(str::is_empty)
        {
            return Err(WorkspaceError::PassphraseRequired);
        }

        let src_layout = entry.layout(&self.app_root);
        let src_shared_root = resolve_path_readonly(&entry.shared_root(&self.app_root))
            .unwrap_or_else(|_| entry.shared_root(&self.app_root));

        let new_workspace_id = match opts.mode {
            MigrationMode::MoveAndSwitch => entry.workspace_id,
            MigrationMode::CloneAsNew => Ulid::generate(),
        };
        let new_local_state_id = match opts.mode {
            MigrationMode::MoveAndSwitch => entry.local_state_id,
            MigrationMode::CloneAsNew => Ulid::generate(),
        };

        let target_shared_root = match &opts.target {
            MigrationTarget::External(dir) => {
                let resolved = resolve_path_readonly(dir)?;
                if directories_overlap(&src_shared_root, &resolved) {
                    return Err(WorkspaceError::OverlappingDirectories);
                }
                if resolved.exists() && has_shared_workspace_data(&resolved) {
                    return Err(WorkspaceError::TargetNotEmpty(resolved));
                }
                resolved
            }
            MigrationTarget::Managed => {
                if opts.mode == MigrationMode::MoveAndSwitch
                    && matches!(entry.storage, WorkspaceStorage::Managed)
                {
                    return Err(WorkspaceError::OverlappingDirectories);
                }
                let dir = self
                    .app_root
                    .join(MANAGED_WORKSPACES_DIR)
                    .join(new_workspace_id.to_string());
                if dir.exists() && has_shared_workspace_data(&dir) {
                    return Err(WorkspaceError::TargetNotEmpty(dir));
                }
                dir
            }
        };

        let snapshot = NormalizedWorkspaceSnapshot::capture(&src_layout);
        let target_name = match opts.mode {
            MigrationMode::MoveAndSwitch => entry.name.clone(),
            MigrationMode::CloneAsNew => match opts.new_name.as_deref() {
                Some(n) => normalize_name(n)?,
                None => format!("{} (Copy)", entry.name),
            },
        };
        let creator_label = if opts.creator_label.trim().is_empty() {
            "admin".to_string()
        } else {
            opts.creator_label.trim().to_string()
        };

        let meta = build_migrated_meta(
            &snapshot.meta,
            new_workspace_id,
            &target_name,
            &creator_label,
            opts,
            admin_signing,
            creator_kem,
        )?;

        // Migrate plaintext secrets according to policy.
        let plaintext_refs = snapshot.plaintext_secrets();
        let mut updated_local_secrets = existing_local_secrets.clone();
        let mut updated_team_secrets = existing_team_secrets.clone();
        let mut migrated_to_local_secrets = 0usize;
        let mut promoted_to_team_secrets = 0usize;

        match &opts.secret_policy {
            SecretMigrationPolicy::KeepLocalOnly => {
                for sec in &plaintext_refs {
                    let already_set = match sec.scope {
                        SecretScope::Global => updated_local_secrets
                            .get_global(&sec.key)
                            .is_some_and(|v| !v.is_empty()),
                        SecretScope::Environment(eid) => updated_local_secrets
                            .get_env(eid, &sec.key)
                            .is_some_and(|v| !v.is_empty()),
                        SecretScope::Folder(fid) => updated_local_secrets
                            .get_folder(fid, &sec.key)
                            .is_some_and(|v| !v.is_empty()),
                    };
                    if !already_set {
                        match sec.scope {
                            SecretScope::Global => {
                                updated_local_secrets.set_global(&sec.key, &sec.value);
                            }
                            SecretScope::Environment(eid) => {
                                updated_local_secrets.set_env(eid, &sec.key, &sec.value);
                            }
                            SecretScope::Folder(fid) => {
                                updated_local_secrets.set_folder(fid, &sec.key, &sec.value);
                            }
                        }
                        migrated_to_local_secrets += 1;
                    }
                }
            }
            SecretMigrationPolicy::PromoteToTeamSecrets {
                allowed_hosts,
                include_existing_local_secrets,
            } => {
                for sec in &plaintext_refs {
                    upsert_team_secret(
                        &mut updated_team_secrets,
                        sec.scope,
                        &sec.key,
                        &sec.value,
                        allowed_hosts,
                    );
                    promoted_to_team_secrets += 1;
                }
                if *include_existing_local_secrets {
                    for (k, v) in &existing_local_secrets.globals {
                        if !v.is_empty()
                            && upsert_team_secret(
                                &mut updated_team_secrets,
                                SecretScope::Global,
                                k,
                                v,
                                allowed_hosts,
                            )
                        {
                            promoted_to_team_secrets += 1;
                        }
                    }
                    for (eid, map) in &existing_local_secrets.environments {
                        for (k, v) in map {
                            if !v.is_empty()
                                && upsert_team_secret(
                                    &mut updated_team_secrets,
                                    SecretScope::Environment(*eid),
                                    k,
                                    v,
                                    allowed_hosts,
                                )
                            {
                                promoted_to_team_secrets += 1;
                            }
                        }
                    }
                    for (fid, map) in &existing_local_secrets.folders {
                        for (k, v) in map {
                            if !v.is_empty()
                                && upsert_team_secret(
                                    &mut updated_team_secrets,
                                    SecretScope::Folder(*fid),
                                    k,
                                    v,
                                    allowed_hosts,
                                )
                            {
                                promoted_to_team_secrets += 1;
                            }
                        }
                    }
                }
            }
            SecretMigrationPolicy::KeepPlaintext => {}
        }

        // Render normalized shared files in memory (never touching disk with unstripped secrets).
        let strip_secrets = meta.security_policy.strips_shared_secrets();
        let mut file_map = snapshot.render_shared_files(&meta, strip_secrets)?;

        // Seal team secrets into `secrets.shared.enc` when applicable.
        if opts.target_encryption_mode.supports_team_secrets() && !updated_team_secrets.is_empty() {
            let plaintext = serde_json::to_vec(&updated_team_secrets)
                .map_err(|e| WorkspaceError::Crypto(e.into()))?;
            let enc_bytes = match opts.target_encryption_mode {
                WorkspaceEncryptionMode::PostQuantumTeam => {
                    let recipients = meta.decoded_recipients()?;
                    if recipients.is_empty() {
                        return Err(WorkspaceError::AdminRequired);
                    }
                    let envelope = seal_envelope(meta.id, &recipients, &plaintext)?;
                    encode(&envelope)?
                }
                WorkspaceEncryptionMode::Passphrase => {
                    let pass = opts
                        .passphrase
                        .as_deref()
                        .filter(|p| !p.is_empty())
                        .ok_or(WorkspaceError::PassphraseRequired)?;
                    let envelope = seal_passphrase_envelope(meta.id, pass, &plaintext)?;
                    encode(&envelope)?
                }
                WorkspaceEncryptionMode::LocalOnly | WorkspaceEncryptionMode::Plaintext => {
                    unreachable!("checked supports_team_secrets")
                }
            };
            file_map.insert(PathBuf::from(SECRETS_SHARED_FILE), enc_bytes);
        }

        // Prepare target directory & commit shared files transactionally.
        let is_external = matches!(opts.target, MigrationTarget::External(_));
        fs::create_dir_all(&target_shared_root)?;
        let target_shared_root = fs::canonicalize(&target_shared_root)?;
        let files_written =
            commit_shared_files_transactional(&target_shared_root, &file_map, is_external)?;

        if is_external && opts.write_gitignore {
            let _ = git::ensure_gitignore(&target_shared_root);
        }

        // Update machine-local runtime files & local secrets vault.
        let new_local_root = self
            .app_root
            .join(LOCAL_STATE_DIR)
            .join(new_local_state_id.to_string());
        if opts.mode == MigrationMode::MoveAndSwitch
            && matches!(entry.storage, WorkspaceStorage::LegacyRoot)
        {
            copy_local_runtime_files(&src_shared_root, &new_local_root)?;
        } else {
            fs::create_dir_all(&new_local_root)?;
        }

        let need_local_vault_write = !updated_local_secrets.is_empty()
            && (updated_local_secrets != *existing_local_secrets
                || opts.mode == MigrationMode::CloneAsNew);
        if need_local_vault_write && let Some(master) = local_master_key {
            updated_local_secrets.save_encrypted(&new_local_root.join("secrets.enc"), master)?;
        }

        // Update registry atomically.
        let is_git = is_external && git::detect_git_root(&target_shared_root).is_some();
        let git_branch = if is_git {
            git::current_git_branch(&target_shared_root)
        } else {
            None
        };
        let new_storage = match &opts.target {
            MigrationTarget::External(_) => WorkspaceStorage::External {
                path: target_shared_root.clone(),
            },
            MigrationTarget::Managed => WorkspaceStorage::Managed,
        };
        let new_sync = match &entry.sync {
            WorkspaceSyncConfig::Remote(cfg) => WorkspaceSyncConfig::Remote(cfg.clone()),
            _ if is_git && opts.enable_git_watch => WorkspaceSyncConfig::GitWatch,
            _ => WorkspaceSyncConfig::None,
        };

        let result_entry = match opts.mode {
            MigrationMode::MoveAndSwitch => {
                let slot = registry
                    .get_mut(local_state_id)
                    .ok_or(WorkspaceError::NotFound(local_state_id))?;
                slot.storage = new_storage;
                slot.sync = new_sync;
                slot.last_opened_at = now_ms();
                slot.clone()
            }
            MigrationMode::CloneAsNew => {
                let new_entry = WorkspaceEntry {
                    local_state_id: new_local_state_id,
                    workspace_id: new_workspace_id,
                    name: target_name,
                    color: entry
                        .color
                        .clone()
                        .or_else(|| Some(next_color(registry.workspaces.len()))),
                    storage: new_storage,
                    sync: new_sync,
                    read_only: false,
                    is_default: false,
                    last_opened_at: now_ms(),
                };
                registry.active_workspace_id = Some(new_entry.local_state_id);
                registry.workspaces.push(new_entry.clone());
                new_entry
            }
        };
        self.save_registry(registry)?;

        // Only remove old managed shared files AFTER registry save succeeds, and never for LegacyRoot/External/Default.
        let cleaned_source = if opts.cleanup_source_managed
            && opts.mode == MigrationMode::MoveAndSwitch
            && matches!(entry.storage, WorkspaceStorage::Managed)
            && !entry.is_default_workspace()
            && src_shared_root != target_shared_root
        {
            fs::remove_dir_all(&src_shared_root).is_ok()
        } else {
            false
        };

        Ok(MigrationReport {
            entry: result_entry,
            target_shared_root,
            files_written,
            migrated_to_local_secrets,
            promoted_to_team_secrets,
            cleaned_source,
            git_branch,
        })
    }
}

fn build_migrated_meta(
    existing: &Option<WorkspaceMeta>,
    workspace_id: Ulid,
    name: &str,
    creator_label: &str,
    opts: &MigrationOptions,
    admin_signing: Option<&AdminSigningKeyPair>,
    creator_kem: Option<&HybridKemKeyPair>,
) -> Result<WorkspaceMeta, WorkspaceError> {
    let mut meta = match (opts.mode, existing) {
        (MigrationMode::MoveAndSwitch, Some(m)) => m.clone(),
        _ => {
            let mut base = WorkspaceMeta::new_unsigned(workspace_id, name);
            if let Some(old) = existing {
                base.description = old.description.clone();
                base.default_request = old.default_request.clone();
            }
            base
        }
    };
    meta.id = workspace_id;
    meta.name = name.to_string();

    let current_mode = meta.security_policy.effective_encryption_mode();
    let mode_changed = existing.is_none()
        || opts.mode == MigrationMode::CloneAsNew
        || current_mode != opts.target_encryption_mode
        || opts.target_encryption_mode == WorkspaceEncryptionMode::Passphrase;
    let has_new_recipients = !opts.initial_recipients.is_empty();

    if opts.target_encryption_mode == WorkspaceEncryptionMode::PostQuantumTeam
        && meta.security_policy.admins.is_empty()
    {
        let sig = admin_signing.ok_or(WorkspaceError::AdminRequired)?;
        let kem = creator_kem.ok_or(WorkspaceError::AdminRequired)?;
        let mut signed = WorkspaceMeta::new_signed(name, creator_label, sig, kem)?;
        signed.id = meta.id;
        signed.description = meta.description.clone();
        signed.default_request = meta.default_request.clone();
        signed.sign_policy(signed.security_policy.admins[0].id, sig)?;
        meta = signed;
    }

    if mode_changed || has_new_recipients {
        if opts.target_encryption_mode == WorkspaceEncryptionMode::PostQuantumTeam
            && let Some(kem) = creator_kem
        {
            let already_recipient = meta
                .security_policy
                .recipients
                .iter()
                .any(|r| r.kem_public_key == kem.public_key_b64());
            if !already_recipient {
                let sig = admin_signing.ok_or(WorkspaceError::AdminRequired)?;
                meta.add_recipient(
                    creator_label,
                    &kem.public_key_b64(),
                    RecipientRole::Member,
                    sig,
                )?;
            }
        }

        if mode_changed {
            let pass_ref = opts.passphrase.as_deref().filter(|p| !p.is_empty());
            meta.set_encryption_mode(opts.target_encryption_mode, pass_ref, admin_signing)?;
        }

        for rec in &opts.initial_recipients {
            let key = rec.kem_public_key_b64.trim();
            if key.is_empty()
                || meta
                    .security_policy
                    .recipients
                    .iter()
                    .any(|r| r.kem_public_key == key)
            {
                continue;
            }
            let sig = admin_signing.ok_or(WorkspaceError::AdminRequired)?;
            meta.add_recipient(rec.label.trim(), key, rec.role, sig)?;
        }
    }

    Ok(meta)
}

fn upsert_team_secret(
    secrets: &mut TeamSecrets,
    scope: SecretScope,
    key: &str,
    value: &str,
    allowed_hosts: &[String],
) -> bool {
    let list = match scope {
        SecretScope::Global => &mut secrets.globals,
        SecretScope::Environment(eid) => secrets.environments.entry(eid).or_default(),
        SecretScope::Folder(fid) => secrets.folders.entry(fid).or_default(),
    };
    if let Some(existing) = list.iter_mut().find(|e| e.key == key) {
        existing.value = value.to_string();
        if !allowed_hosts.is_empty() {
            existing.allowed_hosts = allowed_hosts.to_vec();
        }
        false
    } else {
        list.push(TeamSecretEntry {
            key: key.to_string(),
            value: value.to_string(),
            allowed_hosts: allowed_hosts.to_vec(),
            conceal_in_ui: true,
            description: String::new(),
        });
        true
    }
}

/// Writes `files` into `target_dir` transactionally using a staging tempdir, `sync_all`,
/// `persist_noclobber`, and an incomplete-migration marker with full rollback on error.
pub(crate) fn commit_shared_files_transactional(
    target_dir: &Path,
    files: &BTreeMap<PathBuf, Vec<u8>>,
    external: bool,
) -> Result<usize, WorkspaceError> {
    if target_dir.join(MIGRATION_MARKER).exists() {
        return Err(WorkspaceError::TargetNotEmpty(target_dir.to_path_buf()));
    }
    fs::create_dir_all(target_dir)?;
    for sub in [REQUESTS_DIR, FOLDERS_DIR, ENVIRONMENTS_DIR] {
        fs::create_dir_all(target_dir.join(sub))?;
    }

    let marker_path = target_dir.join(MIGRATION_MARKER);
    let marker = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker_path)?;
    marker.sync_all()?;

    let perms = if external {
        FilePerms::User
    } else {
        FilePerms::Private
    };
    let mut created: Vec<PathBuf> = Vec::new();
    let result: Result<usize, WorkspaceError> = (|| {
        let staging = tempfile::tempdir_in(target_dir)?;
        let mut staged = Vec::with_capacity(files.len());
        for (rel, bytes) in files {
            let dest = target_dir.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut tmp = temp_file_in(staging.path(), perms)?;
            tmp.write_all(bytes)?;
            tmp.as_file().sync_all()?;
            staged.push((tmp, dest));
        }
        for (tmp, dest) in staged {
            tmp.persist_noclobber(&dest).map_err(|e| e.error)?;
            created.push(dest);
        }
        Ok(created.len())
    })();

    if result.is_err() {
        let mut rollback_complete = true;
        for path in &created {
            if fs::remove_file(path).is_err() {
                rollback_complete = false;
            }
        }
        if !rollback_complete {
            return result;
        }
    }
    drop(marker);
    fs::remove_file(marker_path)?;
    result
}

/// Resolves `path` to a canonical form even when the final component(s) do not yet exist.
pub(crate) fn resolve_path_readonly(path: &Path) -> io::Result<PathBuf> {
    if path.exists() {
        return fs::canonicalize(path);
    }
    let mut missing = Vec::new();
    let mut cursor = Some(path);
    while let Some(cur) = cursor {
        if cur.exists() {
            let mut resolved = fs::canonicalize(cur)?;
            for seg in missing.into_iter().rev() {
                resolved.push(seg);
            }
            return Ok(resolved);
        }
        let Some(name) = cur.file_name() else {
            break;
        };
        missing.push(name.to_os_string());
        cursor = cur.parent();
    }
    Ok(path.to_path_buf())
}

fn check_target_writable_readonly(path: &Path) -> bool {
    let mut cursor = Some(path);
    while let Some(cur) = cursor {
        if cur.exists() {
            return cur.is_dir() && dir_is_writable(cur);
        }
        cursor = cur.parent();
    }
    false
}

fn detect_git_root_for_target(path: &Path) -> Option<PathBuf> {
    let mut cursor = Some(path);
    while let Some(cur) = cursor {
        if cur.exists() {
            return git::detect_git_root(cur);
        }
        cursor = cur.parent();
    }
    None
}

fn dir_has_non_git_entries(dir: &Path) -> bool {
    fs::read_dir(dir).ok().is_some_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name();
            let s = name.to_string_lossy();
            s != ".git" && s != ".gitignore" && s != ".gitattributes"
        })
    })
}

fn directories_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;
    use crate::model::{Environment, RequestDraft, SavedRequest, Variable, VariableSets};
    use crate::store::Store;
    use crate::store::disk::WORKSPACE_META_FILE;
    use crate::workspace::PolicyVerification;
    use std::time::Duration;

    #[test]
    fn migrates_legacy_root_to_git_with_pq_encryption_and_promoted_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let repo_root = dir.path().join("team-repo");
        fs::create_dir_all(repo_root.join(".git")).unwrap();
        fs::write(repo_root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(repo_root.join("README.md"), "# Team Repo\n").unwrap();

        // Populate legacy root data (Default workspace).
        let legacy_store = Store::open_with_delay(app_root.clone(), Duration::ZERO).unwrap();
        let folder = Folder::new("Payments", None);
        let mut req = SavedRequest::new("Charge", RequestDraft::default());
        req.folder = Some(folder.id);
        req.draft.url = "https://api.payments.example/charge".into();
        legacy_store.write_request(req.clone());
        legacy_store.write_collections(crate::folders::Collections {
            folders: vec![folder.clone()],
        });
        let mut env = Environment::new("prod");
        let mut secret = Variable::new("STRIPE_KEY", "sk_live_secret_999");
        secret.secret = true;
        env.variables.push(secret);
        env.variables
            .push(Variable::new("BASE_URL", "https://api.payments.example"));
        legacy_store.write_variables(VariableSets {
            globals: vec![],
            environments: vec![env.clone()],
            active_environment: Some(env.id),
            folders: BTreeMap::new(),
            groups: BTreeMap::new(),
            ..Default::default()
        });
        legacy_store.write_cookies(crate::cookies::CookieFile::default());
        assert!(legacy_store.flush());

        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();
        let ws_id = reg.workspaces[0].local_state_id;
        assert!(matches!(
            reg.workspaces[0].storage,
            WorkspaceStorage::LegacyRoot
        ));

        // Preflight on repo root warns and suggests `.getcat`.
        let root_pf = mgr
            .preflight_migration(&reg, ws_id, &MigrationTarget::External(repo_root.clone()))
            .unwrap();
        assert!(root_pf.is_git_repo);
        assert_eq!(root_pf.git_branch.as_deref(), Some("main"));
        assert!(root_pf.target_is_git_root_with_files);
        assert_eq!(
            root_pf.suggested_subdir.unwrap(),
            fs::canonicalize(&repo_root).unwrap().join(".getcat")
        );

        let target_dir = repo_root.join(".getcat");
        let admin_sig = AdminSigningKeyPair::generate().unwrap();
        let alice_kem = HybridKemKeyPair::generate().unwrap();
        let bob_kem = HybridKemKeyPair::generate().unwrap();
        let master = [7u8; 32];

        let opts = MigrationOptions {
            target: MigrationTarget::External(target_dir.clone()),
            mode: MigrationMode::MoveAndSwitch,
            target_encryption_mode: WorkspaceEncryptionMode::PostQuantumTeam,
            creator_label: "Alice".into(),
            passphrase: None,
            initial_recipients: vec![InitialRecipient {
                label: "Bob".into(),
                kem_public_key_b64: bob_kem.public_key_b64(),
                role: RecipientRole::Member,
            }],
            secret_policy: SecretMigrationPolicy::PromoteToTeamSecrets {
                allowed_hosts: vec!["*.payments.example".into()],
                include_existing_local_secrets: false,
            },
            enable_git_watch: true,
            write_gitignore: true,
            cleanup_source_managed: true,
            new_name: None,
        };

        let report = mgr
            .execute_migration(
                &mut reg,
                ws_id,
                &opts,
                &LocalSecrets::default(),
                &TeamSecrets::default(),
                Some(&master),
                Some(&admin_sig),
                Some(&alice_kem),
            )
            .unwrap();

        assert!(!report.cleaned_source, "LegacyRoot must never be deleted");
        assert!(report.entry.is_default_workspace());
        assert_eq!(report.entry.sync, WorkspaceSyncConfig::GitWatch);
        assert_eq!(report.promoted_to_team_secrets, 1);
        assert_eq!(report.git_branch.as_deref(), Some("main"));

        // Normalized split layout on disk, no plaintext secret leaked.
        assert!(
            target_dir
                .join("folders")
                .join(format!("{}.json", folder.id))
                .is_file()
        );
        let env_raw = fs::read_to_string(
            target_dir
                .join("environments")
                .join(format!("{}.json", env.id)),
        )
        .unwrap();
        assert!(!env_raw.contains("sk_live_secret_999"));
        assert!(env_raw.contains("STRIPE_KEY"));
        assert!(target_dir.join(".gitignore").is_file());

        // Signed policy verifies cleanly and Bob can decrypt team secrets.
        let meta: WorkspaceMeta =
            crate::store::codec::decode(&fs::read(target_dir.join(WORKSPACE_META_FILE)).unwrap())
                .unwrap();
        assert_eq!(meta.verify_policy(), PolicyVerification::Valid);
        assert_eq!(meta.security_policy.recipients.len(), 2);
        let team =
            TeamSecrets::load_encrypted(&target_dir.join(SECRETS_SHARED_FILE), None, &bob_kem)
                .unwrap();
        assert_eq!(
            team.environments.get(&env.id).unwrap()[0].value,
            "sk_live_secret_999"
        );
        // Local runtime cookies migrated to local-state/<id>/.
        assert!(
            report
                .entry
                .local_root(&app_root)
                .join("cookies.json")
                .is_file()
        );
    }

    #[test]
    fn migrates_external_to_git_with_passphrase_and_local_secrets_and_supports_clone() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let src_dir = dir.path().join("local-ext");
        let git_dir = dir.path().join("git-repo/.getcat");
        fs::create_dir_all(dir.path().join("git-repo/.git")).unwrap();

        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();
        let opts_create = crate::workspace::CreateWorkspaceOptions {
            name: "Local Ext".into(),
            encryption_mode: WorkspaceEncryptionMode::Plaintext,
            ..Default::default()
        };
        let (entry, _) = mgr
            .create_external_with_options(&mut reg, &src_dir, &opts_create, None, None)
            .unwrap();
        let layout = entry.layout(&app_root);
        let store = Store::open_layout_with_delay(layout, Duration::ZERO).unwrap();
        let mut env = Environment::new("staging");
        let mut sec = Variable::new("DB_PASS", "local-only-secret");
        sec.secret = true;
        env.variables.push(sec);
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
        assert!(store.flush());

        let master = [9u8; 32];
        let mig_opts = MigrationOptions {
            target: MigrationTarget::External(git_dir.clone()),
            mode: MigrationMode::MoveAndSwitch,
            target_encryption_mode: WorkspaceEncryptionMode::Passphrase,
            creator_label: "admin".into(),
            passphrase: Some("team-pass-123".into()),
            initial_recipients: vec![],
            secret_policy: SecretMigrationPolicy::KeepLocalOnly,
            enable_git_watch: true,
            write_gitignore: true,
            cleanup_source_managed: false,
            new_name: None,
        };
        let report = mgr
            .execute_migration(
                &mut reg,
                entry.local_state_id,
                &mig_opts,
                &LocalSecrets::default(),
                &TeamSecrets::default(),
                Some(&master),
                None,
                None,
            )
            .unwrap();
        assert_eq!(report.migrated_to_local_secrets, 1);

        // Source external directory was preserved untouched; target stripped plaintext.
        let src_env = fs::read_to_string(
            src_dir
                .join("environments")
                .join(format!("{}.json", env.id)),
        )
        .unwrap();
        assert!(src_env.contains("local-only-secret"));
        let dst_env = fs::read_to_string(
            git_dir
                .join("environments")
                .join(format!("{}.json", env.id)),
        )
        .unwrap();
        assert!(!dst_env.contains("local-only-secret"));

        let local_loaded = LocalSecrets::load_encrypted(
            &report.entry.local_root(&app_root).join("secrets.enc"),
            &master,
        )
        .unwrap();
        assert_eq!(
            local_loaded.get_env(env.id, "DB_PASS"),
            Some("local-only-secret")
        );

        let meta: WorkspaceMeta =
            crate::store::codec::decode(&fs::read(git_dir.join(WORKSPACE_META_FILE)).unwrap())
                .unwrap();
        assert!(meta.verify_passphrase("team-pass-123"));
        assert!(!meta.verify_passphrase("wrong"));

        // CloneAsNew back to Managed creates a separate workspace_id and local_state_id.
        let clone_opts = MigrationOptions {
            target: MigrationTarget::Managed,
            mode: MigrationMode::CloneAsNew,
            target_encryption_mode: WorkspaceEncryptionMode::LocalOnly,
            creator_label: "admin".into(),
            passphrase: None,
            initial_recipients: vec![],
            secret_policy: SecretMigrationPolicy::KeepLocalOnly,
            enable_git_watch: false,
            write_gitignore: false,
            cleanup_source_managed: false,
            new_name: Some("Managed Clone".into()),
        };
        let clone_report = mgr
            .execute_migration(
                &mut reg,
                report.entry.local_state_id,
                &clone_opts,
                &local_loaded,
                &TeamSecrets::default(),
                Some(&master),
                None,
                None,
            )
            .unwrap();
        assert_ne!(clone_report.entry.workspace_id, report.entry.workspace_id);
        assert_ne!(
            clone_report.entry.local_state_id,
            report.entry.local_state_id
        );
        assert_eq!(clone_report.entry.storage, WorkspaceStorage::Managed);
        assert_eq!(reg.workspaces.len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn failed_commit_rolls_back_target_and_keeps_registry_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();
        let ws = mgr
            .create_managed(&mut reg, "Scratch", None, "Alice", None, None)
            .unwrap();
        let store = Store::open_layout_with_delay(ws.layout(&app_root), Duration::ZERO).unwrap();
        store.write_request(SavedRequest::new("Ping", RequestDraft::default()));
        assert!(store.flush());

        let target = dir.path().join("ro-target");
        fs::create_dir_all(target.join("requests")).unwrap();
        fs::set_permissions(target.join("requests"), fs::Permissions::from_mode(0o555)).unwrap();
        if tempfile::NamedTempFile::new_in(target.join("requests")).is_ok() {
            fs::set_permissions(target.join("requests"), fs::Permissions::from_mode(0o755))
                .unwrap();
            return;
        }

        let opts = MigrationOptions {
            target: MigrationTarget::External(target.clone()),
            mode: MigrationMode::MoveAndSwitch,
            target_encryption_mode: WorkspaceEncryptionMode::LocalOnly,
            creator_label: "Alice".into(),
            passphrase: None,
            initial_recipients: vec![],
            secret_policy: SecretMigrationPolicy::KeepLocalOnly,
            enable_git_watch: false,
            write_gitignore: true,
            cleanup_source_managed: true,
            new_name: None,
        };
        let res = mgr.execute_migration(
            &mut reg,
            ws.local_state_id,
            &opts,
            &LocalSecrets::default(),
            &TeamSecrets::default(),
            None,
            None,
            None,
        );
        fs::set_permissions(target.join("requests"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(res.is_err());
        assert!(!target.join(WORKSPACE_META_FILE).exists());
        assert!(!target.join(MIGRATION_MARKER).exists());
        assert_eq!(
            reg.get(ws.local_state_id).unwrap().storage,
            WorkspaceStorage::Managed
        );
    }
}
