//! Multi-workspace session manager: registry, hot-switching, three-layer vaults,
//! post-quantum security policies, external Git file watcher, and BYOS S3/WebDAV sync.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use getcat_core::crypto::{
    AdminSigningKeyPair, CryptoError, HybridKemKeyPair,
    keystore::{KeyStore, MASTER_KEY_ACCOUNT, OsKeyStore, PublicIdentity},
    vault::{LocalSecrets, TeamSecretEntry, TeamSecrets},
};
use getcat_core::model::{AppSettings, RequestSettings, Ulid, Variable, VariableSets};
use getcat_core::store::codec::{decode, encode};
use getcat_core::store::disk::{load_all, write_atomic};
use getcat_core::store::{Layout, LoadError, Loaded, Store, StoreError};
use getcat_core::sync::engine::{
    ConflictResolution, SyncConflict, SyncE2eeContext, SyncReport, SyncRunOptions,
    resolve_conflict, run_sync,
};
use getcat_core::sync::s3::S3Backend;
use getcat_core::sync::webdav::WebDavBackend;
use getcat_core::sync::{SyncConfig, SyncConnectionTemplate, SyncCredentials};
use getcat_core::vars::{self, EffectiveVariableSets};
use getcat_core::workspace::watcher::{WorkspaceFsEvent, WorkspaceWatcher};
use getcat_core::workspace::{
    APP_SETTINGS_FILE, LocalVariableOverrides, OpenExternalOutcome, PolicyVerification,
    RecipientRole, WorkspaceEntry, WorkspaceError, WorkspaceManager, WorkspaceMeta,
    WorkspaceOverrides, WorkspaceRegistry, WorkspaceSyncConfig, git,
};
use gpui_kit::{App, AppContext as _, Entity, Global, Task, Window};
use gpui_tokio::Tokio;

use crate::bridge;
use crate::state::{collections, cookies, oauth, settings, store, variables, workspace::Workspace};

const PERSONAL_KEM_ACCOUNT: &str = "personal-pq-kem-identity";
const PERSONAL_ADMIN_SIG_ACCOUNT: &str = "personal-pq-admin-sig-identity";

#[derive(Debug, Clone, Default)]
pub enum SyncUiStatus {
    #[default]
    Idle,
    Syncing,
    Synced(SyncReport),
    Error(String),
}

/// Unlock state of an encrypted vault file (`secrets.enc` or `secrets.shared.enc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VaultUnlockState {
    /// No encrypted vault file exists on disk for this workspace.
    #[default]
    Empty,
    /// Vault was decrypted and loaded into memory.
    Unlocked,
    /// Vault exists on disk but could not be decrypted non-interactively (e.g., OS keychain
    /// requires interaction or key lives in another backend). Never overwritten while locked.
    Locked,
}

/// Progress/result of toggling OS keychain integration and migrating existing keys.
#[derive(Debug, Clone, Default)]
pub enum KeychainMigrationStatus {
    #[default]
    Idle,
    Migrating,
    Done(usize),
    Error(String),
}

/// Global workspace session state.
pub struct WorkspacesHandle {
    pub app_root: PathBuf,
    pub manager: WorkspaceManager,
    pub registry: WorkspaceRegistry,
    pub active_meta: Option<WorkspaceMeta>,
    pub policy_verification: PolicyVerification,
    pub overrides: WorkspaceOverrides,
    pub local_overrides: LocalVariableOverrides,
    pub local_secrets: LocalSecrets,
    pub local_vault_state: VaultUnlockState,
    pub team_secrets: TeamSecrets,
    pub team_vault_state: VaultUnlockState,
    pub public_identity: PublicIdentity,
    pub keystore: Arc<OsKeyStore>,
    pub keychain_migration: KeychainMigrationStatus,
    pub git_branch: Option<String>,
    pub load_errors: Vec<LoadError>,
    pub external_change_pending: bool,
    pub sync_status: SyncUiStatus,
    pub sync_conflicts: Vec<SyncConflict>,
    pub notice: Option<String>,
    pub switching: bool,
    watcher: Option<WorkspaceWatcher>,
    _watcher_task: Option<Task<()>>,
}

impl Global for WorkspacesHandle {}

/// Result of opening the initial active workspace on background thread.
pub struct InitialWorkspaceOpen {
    pub handle: WorkspacesHandle,
    pub store: Result<Store, StoreError>,
    pub loaded: Loaded,
    pub app_settings: Option<AppSettings>,
}

/// Loads `app-settings.json` (falling back to legacy `settings.json`), initializes `workspaces.json`,
/// and opens the active workspace's layout + vaults on a background thread.
///
/// OS keychain integration is opt-in via `AppSettings::use_os_keychain` (default `false`);
/// passing `allow_os_keychain = false` (used in tests) always disables OS keychain access.
pub fn open_initial(app_root: PathBuf, allow_os_keychain: bool) -> InitialWorkspaceOpen {
    let manager = WorkspaceManager::new(app_root.clone());
    let app_settings = load_app_settings(&app_root);
    let use_os_keychain =
        allow_os_keychain && app_settings.as_ref().is_some_and(|s| s.use_os_keychain);
    let keystore = Arc::new(OsKeyStore::new(&app_root, use_os_keychain));

    let mut public_identity = PublicIdentity::load(&app_root);
    if !public_identity.is_complete() {
        try_backfill_public_identity_silent(&app_root, &keystore, &mut public_identity);
    }

    let registry = match manager.load_or_init() {
        Ok(reg) => reg,
        Err(err) => {
            tracing::warn!(%err, "failed to load workspaces registry; falling back to legacy root");
            let id = Ulid::generate();
            WorkspaceRegistry {
                active_workspace_id: Some(id),
                workspaces: vec![WorkspaceEntry {
                    local_state_id: id,
                    workspace_id: id,
                    name: "Default".into(),
                    color: Some(getcat_core::workspace::WORKSPACE_COLORS[0].into()),
                    storage: getcat_core::workspace::WorkspaceStorage::LegacyRoot,
                    sync: WorkspaceSyncConfig::None,
                    read_only: false,
                    is_default: true,
                    last_opened_at: getcat_core::model::now_ms(),
                }],
            }
        }
    };

    let active = registry
        .active()
        .cloned()
        .expect("workspace registry always has at least one workspace");
    let (
        opened,
        loaded,
        meta,
        policy_verification,
        overrides,
        local_overrides,
        local_secrets,
        local_vault_state,
        team_secrets,
        team_vault_state,
        git_branch,
    ) = open_workspace_bundle(&app_root, &active, &keystore);
    let load_errors = loaded.errors.clone();
    let app_settings = app_settings.or_else(|| loaded.settings.clone());

    let handle = WorkspacesHandle {
        app_root,
        manager,
        registry,
        active_meta: meta,
        policy_verification,
        overrides,
        local_overrides,
        local_secrets,
        local_vault_state,
        team_secrets,
        team_vault_state,
        public_identity,
        keystore,
        keychain_migration: KeychainMigrationStatus::Idle,
        git_branch,
        load_errors,
        external_change_pending: false,
        sync_status: SyncUiStatus::Idle,
        sync_conflicts: Vec::new(),
        notice: None,
        switching: false,
        watcher: None,
        _watcher_task: None,
    };

    InitialWorkspaceOpen {
        handle,
        store: opened,
        loaded,
        app_settings,
    }
}

#[allow(clippy::type_complexity)]
fn open_workspace_bundle(
    app_root: &Path,
    entry: &WorkspaceEntry,
    keystore: &OsKeyStore,
) -> (
    Result<Store, StoreError>,
    Loaded,
    Option<WorkspaceMeta>,
    PolicyVerification,
    WorkspaceOverrides,
    LocalVariableOverrides,
    LocalSecrets,
    VaultUnlockState,
    TeamSecrets,
    VaultUnlockState,
    Option<String>,
) {
    let layout = entry.layout(app_root);
    let loaded = load_all(&layout);
    let opened = if entry.read_only {
        // In read-only mode we still allow local runtime writes (drafts, history, cookies),
        // while shared writes are gated by `is_read_only(cx)`.
        Store::open_layout(layout.clone())
    } else {
        Store::open_layout(layout.clone())
    };
    let meta = loaded.workspace_meta.clone();
    let policy_verification = meta
        .as_ref()
        .map(WorkspaceMeta::verify_policy)
        .unwrap_or(PolicyVerification::Unsigned);
    let overrides = loaded.workspace_overrides.clone().unwrap_or_default();
    let local_overrides = loaded.local_overrides.clone().unwrap_or_default();

    // Never touch the keystore or create keys when `secrets.enc` does not exist on disk.
    // When it does exist, only attempt a non-interactive read so launching/switching never pops
    // an OS password prompt.
    let (local_secrets, local_vault_state) = if layout.secrets_local_path().is_file() {
        match keystore.get_master_key_silent() {
            Ok(Some(master)) => {
                match LocalSecrets::load_encrypted(&layout.secrets_local_path(), &master) {
                    Ok(secrets) => (secrets, VaultUnlockState::Unlocked),
                    Err(e) => {
                        tracing::warn!(%e, "failed to decrypt local secrets.enc; keeping vault locked");
                        (LocalSecrets::default(), VaultUnlockState::Locked)
                    }
                }
            }
            Ok(None) => {
                tracing::info!(
                    "secrets.enc present but no master key available in active keystore; keeping vault locked"
                );
                (LocalSecrets::default(), VaultUnlockState::Locked)
            }
            Err(CryptoError::KeystoreInteractionRequired | CryptoError::KeystoreAccessDenied) => {
                tracing::debug!(
                    "OS keychain requires interaction to decrypt secrets.enc; deferring unlock"
                );
                (LocalSecrets::default(), VaultUnlockState::Locked)
            }
            Err(e) => {
                tracing::warn!(%e, "failed to read master key for local vault; keeping vault locked");
                (LocalSecrets::default(), VaultUnlockState::Locked)
            }
        }
    } else {
        (LocalSecrets::default(), VaultUnlockState::Empty)
    };

    let (team_secrets, team_vault_state) = if layout.secrets_shared_path().is_file() {
        match load_personal_kem_silent(keystore) {
            Ok(Some(kem)) => {
                match TeamSecrets::load_encrypted(&layout.secrets_shared_path(), None, &kem) {
                    Ok(secrets) => (secrets, VaultUnlockState::Unlocked),
                    Err(e) => {
                        tracing::debug!(%e, "unable to decrypt secrets.shared.enc with current identity");
                        (TeamSecrets::default(), VaultUnlockState::Locked)
                    }
                }
            }
            Ok(None)
            | Err(CryptoError::KeystoreInteractionRequired | CryptoError::KeystoreAccessDenied) => {
                (TeamSecrets::default(), VaultUnlockState::Locked)
            }
            Err(e) => {
                tracing::debug!(%e, "failed to probe personal KEM identity for secrets.shared.enc");
                (TeamSecrets::default(), VaultUnlockState::Locked)
            }
        }
    } else {
        (TeamSecrets::default(), VaultUnlockState::Empty)
    };

    let git_branch = git::current_git_branch(layout.shared_root());
    (
        opened,
        loaded,
        meta,
        policy_verification,
        overrides,
        local_overrides,
        local_secrets,
        local_vault_state,
        team_secrets,
        team_vault_state,
        git_branch,
    )
}

fn load_app_settings(app_root: &Path) -> Option<AppSettings> {
    let path = app_root.join(APP_SETTINGS_FILE);
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(settings) = decode::<AppSettings>(&bytes)
    {
        return Some(settings);
    }
    let legacy = app_root.join(getcat_core::store::SETTINGS_FILE);
    std::fs::read(&legacy)
        .ok()
        .and_then(|bytes| decode::<AppSettings>(&bytes).ok())
}

/// Persists global device preferences (`app-settings.json`) in the app root.
pub fn write_global_app_settings(cx: &App, settings: &AppSettings) {
    let Some(h) = cx.try_global::<WorkspacesHandle>() else {
        return;
    };
    let path = h.app_root.join(APP_SETTINGS_FILE);
    if let Ok(bytes) = encode(settings) {
        let _ = write_atomic(&path, &bytes);
    }
}

pub fn handle(cx: &App) -> Option<&WorkspacesHandle> {
    cx.try_global::<WorkspacesHandle>()
}

pub fn active_entry(cx: &App) -> Option<&WorkspaceEntry> {
    handle(cx)?.registry.active()
}

pub fn active_layout(cx: &App) -> Option<Layout> {
    let h = handle(cx)?;
    let entry = h.registry.active()?;
    Some(entry.layout(&h.app_root))
}

pub fn is_read_only(cx: &App) -> bool {
    active_entry(cx).is_some_and(|e| e.read_only)
}

/// Whether secret variable values must be stripped when writing shared environment/global files.
pub fn should_strip_shared_secrets(cx: &App) -> bool {
    let Some(h) = handle(cx) else {
        return false;
    };
    if matches!(h.policy_verification, PolicyVerification::Invalid(_)) {
        // Tampered policy: fail-closed, never write plaintext secrets to shared files.
        return true;
    }
    h.active_meta
        .as_ref()
        .map(|m| m.security_policy.encryption_enabled)
        .unwrap_or(true)
}

/// Effective [`RequestSettings`] for the active workspace (global settings + shared defaults + local overrides).
pub fn effective_request_settings(cx: &App) -> RequestSettings {
    let base = &settings::current(cx).request;
    let Some(h) = handle(cx) else {
        return base.clone();
    };
    let shared_defaults = h.active_meta.as_ref().map(|m| &m.default_request);
    h.overrides.apply(base, shared_defaults)
}

/// Composes three-state variables (`Shared + TeamSecrets(host-checked) + LocalSecrets + LocalOverrides`).
pub fn effective_variables(cx: &App, target_url: Option<&str>) -> EffectiveVariableSets {
    let shared = variables::variables(cx);
    let Some(h) = handle(cx) else {
        return EffectiveVariableSets {
            sets: shared.clone(),
            missing_secrets: Vec::new(),
            blocked_team_secrets: Vec::new(),
        };
    };
    vars::compose_effective_variables(
        shared,
        &h.local_overrides,
        &h.local_secrets,
        &h.team_secrets,
        target_url,
    )
}

/// Suppresses external file watcher briefly right before GetCat writes shared files.
pub fn suppress_watcher(cx: &App) {
    if let Some(h) = handle(cx)
        && let Some(watcher) = &h.watcher
    {
        watcher.suppress_for(Duration::from_millis(800));
    }
}

/// Ensures the current user has a persistent post-quantum KEM identity in the keystore.
pub fn ensure_personal_kem(keystore: &OsKeyStore) -> Result<HybridKemKeyPair, CryptoError> {
    if let Some(kp) = load_personal_kem(keystore)? {
        return Ok(kp);
    }
    let kp = HybridKemKeyPair::generate()?;
    let bytes = kp.to_secret_bytes()?;
    keystore.set_secret(PERSONAL_KEM_ACCOUNT, &bytes)?;
    Ok(kp)
}

fn load_personal_kem(keystore: &OsKeyStore) -> Result<Option<HybridKemKeyPair>, CryptoError> {
    match keystore.get_secret(PERSONAL_KEM_ACCOUNT)? {
        Some(bytes) => Ok(Some(HybridKemKeyPair::from_secret_bytes(&bytes)?)),
        None => Ok(None),
    }
}

fn load_personal_kem_silent(
    keystore: &OsKeyStore,
) -> Result<Option<HybridKemKeyPair>, CryptoError> {
    match keystore.get_secret_silent(PERSONAL_KEM_ACCOUNT)? {
        Some(bytes) => Ok(Some(HybridKemKeyPair::from_secret_bytes(&bytes)?)),
        None => Ok(None),
    }
}

/// Ensures the current user has a persistent post-quantum `ML-DSA-65` admin signing identity.
pub fn ensure_personal_admin_sig(
    keystore: &OsKeyStore,
) -> Result<AdminSigningKeyPair, CryptoError> {
    if let Some(kp) = load_personal_admin_sig(keystore)? {
        return Ok(kp);
    }
    let kp = AdminSigningKeyPair::generate()?;
    keystore.set_secret(PERSONAL_ADMIN_SIG_ACCOUNT, kp.seed_bytes())?;
    Ok(kp)
}

fn load_personal_admin_sig(
    keystore: &OsKeyStore,
) -> Result<Option<AdminSigningKeyPair>, CryptoError> {
    let raw = keystore.get_secret(PERSONAL_ADMIN_SIG_ACCOUNT)?;
    decode_admin_sig(raw.as_deref().map(Vec::as_slice))
}

fn load_personal_admin_sig_silent(
    keystore: &OsKeyStore,
) -> Result<Option<AdminSigningKeyPair>, CryptoError> {
    let raw = keystore.get_secret_silent(PERSONAL_ADMIN_SIG_ACCOUNT)?;
    decode_admin_sig(raw.as_deref().map(Vec::as_slice))
}

fn decode_admin_sig(raw: Option<&[u8]>) -> Result<Option<AdminSigningKeyPair>, CryptoError> {
    match raw {
        Some(bytes) if bytes.len() == 32 => {
            let mut seed = [0u8; 32];
            seed.copy_from_slice(bytes);
            Ok(Some(AdminSigningKeyPair::from_seed(seed)?))
        }
        Some(_) => Err(CryptoError::InvalidEncoding(
            "admin signing key seed has unexpected length".into(),
        )),
        None => Ok(None),
    }
}

/// Populates missing public identity fields using non-interactive probes only.
/// Never triggers an OS keychain prompt or generates new keys.
fn try_backfill_public_identity_silent(
    app_root: &Path,
    keystore: &OsKeyStore,
    pub_id: &mut PublicIdentity,
) {
    let mut changed = false;
    if pub_id.kem_public_key_b64.is_none()
        && let Ok(Some(kem)) = load_personal_kem_silent(keystore)
    {
        pub_id.kem_public_key_b64 = Some(kem.public_key_b64());
        pub_id.kem_fingerprint = Some(kem.fingerprint());
        changed = true;
    }
    if pub_id.admin_verify_key_b64.is_none()
        && let Ok(Some(admin)) = load_personal_admin_sig_silent(keystore)
    {
        pub_id.admin_verify_key_b64 = Some(admin.public_key_b64());
        pub_id.admin_fingerprint = Some(admin.fingerprint());
        changed = true;
    }
    if changed {
        let _ = pub_id.save(app_root);
    }
}

fn record_public_identity(
    cx: &mut App,
    kem: Option<&HybridKemKeyPair>,
    admin: Option<&AdminSigningKeyPair>,
) {
    if !cx.has_global::<WorkspacesHandle>() {
        return;
    }
    let (app_root, pub_id, changed) = {
        let h = cx.global_mut::<WorkspacesHandle>();
        let before = h.public_identity.clone();
        if let Some(kp) = kem {
            h.public_identity.kem_public_key_b64 = Some(kp.public_key_b64());
            h.public_identity.kem_fingerprint = Some(kp.fingerprint());
        }
        if let Some(kp) = admin {
            h.public_identity.admin_verify_key_b64 = Some(kp.public_key_b64());
            h.public_identity.admin_fingerprint = Some(kp.fingerprint());
        }
        let changed = h.public_identity != before;
        (h.app_root.clone(), h.public_identity.clone(), changed)
    };
    if changed {
        let _ = pub_id.save(&app_root);
    }
}

/// Pure in-memory read of cached KEM `(public_key_b64, fingerprint)` — never touches the keystore.
pub fn personal_kem_public_info(cx: &App) -> Option<(String, String)> {
    handle(cx)?.public_identity.kem_info()
}

/// Pure in-memory read of cached admin `(verify_key_b64, fingerprint)` — never touches the keystore.
pub fn personal_admin_public_info(cx: &App) -> Option<(String, String)> {
    handle(cx)?.public_identity.admin_info()
}

/// Pure in-memory admin check against cached public identity — never touches the keystore.
pub fn is_current_user_admin(cx: &App) -> bool {
    let Some(h) = handle(cx) else {
        return false;
    };
    let Some(meta) = &h.active_meta else {
        // Legacy workspace with no meta yet: local user is owner.
        return true;
    };
    if meta.security_policy.admins.is_empty() {
        return true;
    }
    h.public_identity
        .admin_verify_key_b64
        .as_deref()
        .is_some_and(|key| {
            meta.security_policy
                .admins
                .iter()
                .any(|a| a.verify_key == key)
        })
}

/// Returns true if either the local or team encrypted vault on disk is currently locked.
pub fn has_locked_vaults(cx: &App) -> bool {
    handle(cx).is_some_and(|h| {
        h.local_vault_state == VaultUnlockState::Locked
            || h.team_vault_state == VaultUnlockState::Locked
    })
}

/// Explicitly generates (or loads) the device's personal post-quantum KEM + admin signing
/// identities on a background thread and caches their non-secret public metadata on disk.
pub fn initialize_personal_identity(
    cx: &mut App,
    on_done: impl FnOnce(Result<(), String>, &mut App) + 'static,
) {
    let Some((app_root, keystore, layout, team_locked)) = handle(cx).and_then(|h| {
        let layout = h.registry.active().map(|e| e.layout(&h.app_root))?;
        Some((
            h.app_root.clone(),
            h.keystore.clone(),
            layout,
            h.team_vault_state == VaultUnlockState::Locked,
        ))
    }) else {
        on_done(Err("Workspace state unavailable".into()), cx);
        return;
    };

    cx.spawn(async move |cx| {
        let outcome = cx
            .background_spawn(async move {
                let kem = ensure_personal_kem(&keystore).map_err(|e| e.to_string())?;
                let admin = ensure_personal_admin_sig(&keystore).map_err(|e| e.to_string())?;
                let pub_id = PublicIdentity {
                    kem_public_key_b64: Some(kem.public_key_b64()),
                    kem_fingerprint: Some(kem.fingerprint()),
                    admin_verify_key_b64: Some(admin.public_key_b64()),
                    admin_fingerprint: Some(admin.fingerprint()),
                };
                let _ = pub_id.save(&app_root);
                let unlocked_team = if team_locked && layout.secrets_shared_path().is_file() {
                    TeamSecrets::load_encrypted(&layout.secrets_shared_path(), None, &kem).ok()
                } else {
                    None
                };
                Ok::<_, String>((pub_id, unlocked_team))
            })
            .await;

        cx.update(|cx| match outcome {
            Ok((pub_id, unlocked_team)) => {
                if cx.has_global::<WorkspacesHandle>() {
                    let h = cx.global_mut::<WorkspacesHandle>();
                    h.public_identity = pub_id;
                    if let Some(team) = unlocked_team {
                        h.team_secrets = team;
                        h.team_vault_state = VaultUnlockState::Unlocked;
                    }
                }
                cx.refresh_windows();
                on_done(Ok(()), cx);
            }
            Err(err) => {
                on_done(Err(err), cx);
            }
        });
    })
    .detach();
}

/// Explicitly unlocks any locked local (`secrets.enc`) and/or team (`secrets.shared.enc`) vaults
/// for the active workspace on a background thread.
pub fn unlock_workspace_vaults(
    cx: &mut App,
    on_done: impl FnOnce(Result<(), String>, &mut App) + 'static,
) {
    let Some((app_root, keystore, layout, local_locked, team_locked)) = handle(cx).and_then(|h| {
        let layout = h.registry.active().map(|e| e.layout(&h.app_root))?;
        Some((
            h.app_root.clone(),
            h.keystore.clone(),
            layout,
            h.local_vault_state == VaultUnlockState::Locked,
            h.team_vault_state == VaultUnlockState::Locked,
        ))
    }) else {
        on_done(Err("Workspace state unavailable".into()), cx);
        return;
    };

    cx.spawn(async move |cx| {
        let outcome = cx
            .background_spawn(async move {
                let mut local_result: Option<LocalSecrets> = None;
                let mut team_result: Option<TeamSecrets> = None;
                let mut pub_kem: Option<(String, String)> = None;
                let mut first_err: Option<String> = None;

                if local_locked && layout.secrets_local_path().is_file() {
                    match keystore.get_master_key() {
                        Ok(Some(master)) => {
                            match LocalSecrets::load_encrypted(
                                &layout.secrets_local_path(),
                                &master,
                            ) {
                                Ok(secrets) => local_result = Some(secrets),
                                Err(e) => first_err = Some(e.to_string()),
                            }
                        }
                        Ok(None) => {
                            first_err = Some(
                                "Master key not found in the active keystore backend".to_string(),
                            );
                        }
                        Err(e) => first_err = Some(e.to_string()),
                    }
                }

                if team_locked && layout.secrets_shared_path().is_file() {
                    match load_personal_kem(&keystore) {
                        Ok(Some(kem)) => {
                            pub_kem = Some((kem.public_key_b64(), kem.fingerprint()));
                            match TeamSecrets::load_encrypted(
                                &layout.secrets_shared_path(),
                                None,
                                &kem,
                            ) {
                                Ok(team) => team_result = Some(team),
                                Err(e) => {
                                    if first_err.is_none() {
                                        first_err = Some(e.to_string());
                                    }
                                }
                            }
                        }
                        Ok(None) => {
                            if first_err.is_none() {
                                first_err = Some(
                                    "Personal KEM identity not found in the active keystore"
                                        .to_string(),
                                );
                            }
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e.to_string());
                            }
                        }
                    }
                }

                (app_root, local_result, team_result, pub_kem, first_err)
            })
            .await;

        cx.update(|cx| {
            let (app_root, local_result, team_result, pub_kem, first_err) = outcome;
            if cx.has_global::<WorkspacesHandle>() {
                let h = cx.global_mut::<WorkspacesHandle>();
                if let Some(local) = local_result {
                    h.local_secrets = local;
                    h.local_vault_state = VaultUnlockState::Unlocked;
                }
                if let Some(team) = team_result {
                    h.team_secrets = team;
                    h.team_vault_state = VaultUnlockState::Unlocked;
                }
                if let Some((pub_b64, fp)) = pub_kem
                    && h.public_identity.kem_public_key_b64.is_none()
                {
                    h.public_identity.kem_public_key_b64 = Some(pub_b64);
                    h.public_identity.kem_fingerprint = Some(fp);
                    let _ = h.public_identity.save(&app_root);
                }
            }
            cx.refresh_windows();
            match first_err {
                Some(err) => on_done(Err(err), cx),
                None => on_done(Ok(()), cx),
            }
        });
    })
    .detach();
}

/// Enumerates all known keystore account names for key migration between backends.
pub fn known_keystore_accounts(registry: &WorkspaceRegistry) -> Vec<String> {
    let mut accounts = vec![
        MASTER_KEY_ACCOUNT.to_string(),
        PERSONAL_KEM_ACCOUNT.to_string(),
        PERSONAL_ADMIN_SIG_ACCOUNT.to_string(),
    ];
    for entry in &registry.workspaces {
        accounts.push(sync_cred_account(entry.local_state_id));
    }
    accounts
}

/// Toggles opt-in OS keychain integration (`AppSettings::use_os_keychain`), migrating existing
/// keys safely on a background thread before committing the preference change.
pub fn set_use_os_keychain(enabled: bool, cx: &mut App) {
    let Some((keystore, known_accounts, app_root, active_layout, local_locked, team_locked)) =
        handle(cx).and_then(|h| {
            if matches!(h.keychain_migration, KeychainMigrationStatus::Migrating) {
                return None;
            }
            Some((
                h.keystore.clone(),
                known_keystore_accounts(&h.registry),
                h.app_root.clone(),
                h.registry.active().map(|e| e.layout(&h.app_root)),
                h.local_vault_state == VaultUnlockState::Locked,
                h.team_vault_state == VaultUnlockState::Locked,
            ))
        })
    else {
        return;
    };

    if settings::current(cx).use_os_keychain == enabled && keystore.uses_os_keychain() == enabled {
        return;
    }

    cx.global_mut::<WorkspacesHandle>().keychain_migration = KeychainMigrationStatus::Migrating;
    cx.refresh_windows();

    cx.spawn(async move |cx| {
        let outcome = cx
            .background_spawn(async move {
                let migrated = if enabled {
                    keystore.migrate_to_os_keychain()
                } else {
                    keystore.migrate_to_local_file(&known_accounts)
                }
                .map_err(|e| e.to_string())?;

                // After switching backends, try non-interactively unlocking any locked vaults
                // and backfilling public identity metadata.
                let mut unlocked_local = None;
                let mut unlocked_team = None;
                let mut pub_id = PublicIdentity::load(&app_root);
                if !pub_id.is_complete() {
                    try_backfill_public_identity_silent(&app_root, &keystore, &mut pub_id);
                }
                if let Some(ref layout) = active_layout {
                    if local_locked
                        && layout.secrets_local_path().is_file()
                        && let Ok(Some(master)) = keystore.get_master_key_silent()
                        && let Ok(local) =
                            LocalSecrets::load_encrypted(&layout.secrets_local_path(), &master)
                    {
                        unlocked_local = Some(local);
                    }
                    if team_locked
                        && layout.secrets_shared_path().is_file()
                        && let Ok(Some(kem)) = load_personal_kem_silent(&keystore)
                        && let Ok(team) =
                            TeamSecrets::load_encrypted(&layout.secrets_shared_path(), None, &kem)
                    {
                        unlocked_team = Some(team);
                    }
                }
                Ok::<_, String>((migrated, pub_id, unlocked_local, unlocked_team))
            })
            .await;

        cx.update(|cx| {
            match outcome {
                Ok((migrated, pub_id, unlocked_local, unlocked_team)) => {
                    settings::update(cx, |s| s.use_os_keychain = enabled);
                    if cx.has_global::<WorkspacesHandle>() {
                        let h = cx.global_mut::<WorkspacesHandle>();
                        h.keychain_migration = KeychainMigrationStatus::Done(migrated);
                        if !pub_id.is_empty() {
                            h.public_identity = pub_id;
                        }
                        if let Some(local) = unlocked_local {
                            h.local_secrets = local;
                            h.local_vault_state = VaultUnlockState::Unlocked;
                        }
                        if let Some(team) = unlocked_team {
                            h.team_secrets = team;
                            h.team_vault_state = VaultUnlockState::Unlocked;
                        }
                    }
                }
                Err(err) => {
                    if cx.has_global::<WorkspacesHandle>() {
                        cx.global_mut::<WorkspacesHandle>().keychain_migration =
                            KeychainMigrationStatus::Error(err);
                    }
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Updates machine-local per-workspace network/TLS overrides and rebuilds HTTP clients.
pub fn update_overrides(cx: &mut App, f: impl FnOnce(&mut WorkspaceOverrides)) {
    if !cx.has_global::<WorkspacesHandle>() {
        return;
    }
    let next = {
        let h = cx.global_mut::<WorkspacesHandle>();
        f(&mut h.overrides);
        h.overrides.clone()
    };
    if let Some(st) = store::store(cx) {
        st.write_workspace_overrides(next);
    }
    let effective = effective_request_settings(cx);
    bridge::rebuild_client(cx, &effective);
    cx.refresh_windows();
}

/// Sets or clears a machine-local variable override (never dirties shared workspace files).
#[allow(dead_code)]
pub fn set_local_var_override(
    cx: &mut App,
    scope: getcat_core::model::VarScope,
    env_id: Option<Ulid>,
    folder_id: Option<Ulid>,
    key: String,
    value: Option<String>,
) {
    if !cx.has_global::<WorkspacesHandle>() {
        return;
    }
    let next = {
        let h = cx.global_mut::<WorkspacesHandle>();
        match scope {
            getcat_core::model::VarScope::Global => match value {
                Some(v) => {
                    h.local_overrides.globals.insert(key, v);
                }
                None => {
                    h.local_overrides.globals.remove(&key);
                }
            },
            getcat_core::model::VarScope::Environment => {
                if let Some(eid) = env_id {
                    match value {
                        Some(v) => {
                            h.local_overrides
                                .environments
                                .entry(eid)
                                .or_default()
                                .insert(key, v);
                        }
                        None => {
                            if let Some(map) = h.local_overrides.environments.get_mut(&eid) {
                                map.remove(&key);
                                if map.is_empty() {
                                    h.local_overrides.environments.remove(&eid);
                                }
                            }
                        }
                    }
                }
            }
            getcat_core::model::VarScope::Folder => {
                if let Some(fid) = folder_id {
                    match value {
                        Some(v) => {
                            h.local_overrides
                                .folders
                                .entry(fid)
                                .or_default()
                                .insert(key, v);
                        }
                        None => {
                            if let Some(map) = h.local_overrides.folders.get_mut(&fid) {
                                map.remove(&key);
                                if map.is_empty() {
                                    h.local_overrides.folders.remove(&fid);
                                }
                            }
                        }
                    }
                }
            }
        }
        h.local_overrides.clone()
    };
    if let Some(st) = store::store(cx) {
        st.write_local_overrides(next);
    }
    cx.refresh_windows();
}

fn merge_local_secrets(base: &mut LocalSecrets, overlay: &LocalSecrets) {
    for (k, v) in &overlay.globals {
        base.set_global(k.clone(), v.clone());
    }
    for (env_id, map) in &overlay.environments {
        for (k, v) in map {
            base.set_env(*env_id, k.clone(), v.clone());
        }
    }
    for (folder_id, map) in &overlay.folders {
        for (k, v) in map {
            base.set_folder(*folder_id, k.clone(), v.clone());
        }
    }
}

/// Persists secret variable values into the encrypted machine-local vault (`secrets.enc`).
/// Skips touching the keystore entirely when no secret values were added or modified.
pub fn sync_local_secrets_from_sets(cx: &mut App, sets: &VariableSets) {
    if !cx.has_global::<WorkspacesHandle>() {
        return;
    }
    let Some(layout) = active_layout(cx) else {
        return;
    };
    let (secrets, keystore, was_locked) = {
        let h = cx.global_mut::<WorkspacesHandle>();
        let mut next = h.local_secrets.clone();
        for v in sets
            .globals
            .iter()
            .filter(|v| v.secret && !v.key.is_empty() && !v.value.is_empty())
        {
            next.set_global(v.key.clone(), v.value.clone());
        }
        for env in &sets.environments {
            for v in env
                .variables
                .iter()
                .filter(|v| v.secret && !v.key.is_empty() && !v.value.is_empty())
            {
                next.set_env(env.id, v.key.clone(), v.value.clone());
            }
        }
        for (fid, vars_list) in &sets.folders {
            for v in vars_list
                .iter()
                .filter(|v| v.secret && !v.key.is_empty() && !v.value.is_empty())
            {
                next.set_folder(*fid, v.key.clone(), v.value.clone());
            }
        }
        if next == h.local_secrets {
            return;
        }
        h.local_secrets = next.clone();
        (
            next,
            h.keystore.clone(),
            h.local_vault_state == VaultUnlockState::Locked,
        )
    };
    let path = layout.secrets_local_path();
    cx.spawn(async move |cx| {
        let saved = cx
            .background_spawn(async move {
                if was_locked && path.is_file() {
                    // Never clobber an existing locked vault: decrypt and merge first.
                    let Some(master) = keystore.get_master_key()? else {
                        return Err(CryptoError::Keystore(
                            "existing secrets.enc is locked; refusing to overwrite".into(),
                        ));
                    };
                    let mut existing = LocalSecrets::load_encrypted(&path, &master)?;
                    merge_local_secrets(&mut existing, &secrets);
                    existing.save_encrypted(&path, &master)?;
                    Ok(existing)
                } else {
                    let master = keystore.get_or_create_master_key()?;
                    secrets.save_encrypted(&path, &master)?;
                    Ok(secrets)
                }
            })
            .await;

        cx.update(|cx| match saved {
            Ok(merged) => {
                if cx.has_global::<WorkspacesHandle>() {
                    let h = cx.global_mut::<WorkspacesHandle>();
                    h.local_secrets = merged;
                    h.local_vault_state = VaultUnlockState::Unlocked;
                }
            }
            Err(e) => {
                tracing::warn!(%e, "failed to save encrypted secrets.enc");
            }
        });
    })
    .detach();
}

/// Imports parsed `.env` entries into the active environment (or globals) as local encrypted secrets.
pub fn import_dotenv(cx: &mut App, env_id: Option<Ulid>, text: &str) -> usize {
    let parsed = vars::parse_dotenv(text);
    let count = parsed.len();
    if count == 0 {
        return 0;
    }
    variables::update(cx, |sets| {
        let target: &mut Vec<Variable> = match env_id.and_then(|id| sets.env_mut(Some(id))) {
            Some(env) => &mut env.variables,
            None => &mut sets.globals,
        };
        for item in parsed {
            if let Some(existing) = target.iter_mut().find(|v| v.key == item.key) {
                existing.value = item.value;
                existing.secret = true;
                existing.enabled = true;
            } else {
                target.push(item);
            }
        }
    });
    count
}

/// Admin-only toggle of workspace encryption policy (re-signed with `ML-DSA-65`).
pub fn toggle_workspace_encryption(cx: &mut App, enabled: bool) -> Result<(), WorkspaceError> {
    let (existing_meta, entry_opt, ks) = {
        let h = cx.global::<WorkspacesHandle>();
        (
            h.active_meta.clone(),
            h.registry.active().cloned(),
            h.keystore.clone(),
        )
    };
    let admin_sig = ensure_personal_admin_sig(&ks)?;
    let mut created_kem: Option<HybridKemKeyPair> = None;
    let mut meta = match existing_meta {
        Some(m) if !m.security_policy.admins.is_empty() => m,
        Some(m) => {
            let kem = ensure_personal_kem(&ks)?;
            let mut signed = WorkspaceMeta::new_signed(&m.name, "Owner", &admin_sig, &kem)?;
            signed.id = m.id;
            signed.description = m.description;
            signed.default_request = m.default_request;
            signed.sign_policy(signed.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            signed
        }
        None => {
            let entry = entry_opt.ok_or(WorkspaceError::AdminRequired)?;
            let kem = ensure_personal_kem(&ks)?;
            let mut m = WorkspaceMeta::new_signed(&entry.name, "Owner", &admin_sig, &kem)?;
            m.id = entry.workspace_id;
            m.sign_policy(m.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            m
        }
    };
    record_public_identity(cx, created_kem.as_ref(), Some(&admin_sig));
    meta.set_encryption_enabled(enabled, &admin_sig)?;
    persist_updated_meta(cx, meta);
    Ok(())
}

/// Admin-only: adds a teammate or CI recipient's post-quantum KEM public key and re-encrypts `secrets.shared.enc`.
pub fn add_team_recipient(
    cx: &mut App,
    label: &str,
    kem_public_key_b64: &str,
    role: RecipientRole,
) -> Result<Ulid, WorkspaceError> {
    let (existing_meta, entry, ks, team_secrets, layout) = {
        let h = cx.global::<WorkspacesHandle>();
        let entry = h
            .registry
            .active()
            .cloned()
            .ok_or(WorkspaceError::AdminRequired)?;
        let layout = entry.layout(&h.app_root);
        (
            h.active_meta.clone(),
            entry,
            h.keystore.clone(),
            h.team_secrets.clone(),
            layout,
        )
    };
    let admin_sig = ensure_personal_admin_sig(&ks)?;
    let mut created_kem: Option<HybridKemKeyPair> = None;
    let mut meta = match existing_meta {
        Some(m) if !m.security_policy.admins.is_empty() => m,
        Some(m) => {
            let kem = ensure_personal_kem(&ks)?;
            let mut signed = WorkspaceMeta::new_signed(&m.name, "Owner", &admin_sig, &kem)?;
            signed.id = m.id;
            signed.description = m.description;
            signed.default_request = m.default_request;
            signed.sign_policy(signed.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            signed
        }
        None => {
            let kem = ensure_personal_kem(&ks)?;
            let mut m = WorkspaceMeta::new_signed(&entry.name, "Owner", &admin_sig, &kem)?;
            m.id = entry.workspace_id;
            m.sign_policy(m.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            m
        }
    };
    record_public_identity(cx, created_kem.as_ref(), Some(&admin_sig));
    let id = meta.add_recipient(label, kem_public_key_b64, role, &admin_sig)?;
    if !team_secrets.is_empty() {
        let recipients = meta.decoded_recipients()?;
        team_secrets.save_encrypted(
            &layout.secrets_shared_path(),
            meta.id,
            &recipients,
            layout.is_external(),
        )?;
    }
    persist_updated_meta(cx, meta);
    Ok(id)
}

/// Admin-only: removes a recipient and re-encrypts `secrets.shared.enc` for remaining recipients.
pub fn remove_team_recipient(cx: &mut App, recipient_id: Ulid) -> Result<bool, WorkspaceError> {
    let (mut meta, ks, team_secrets, layout) = {
        let h = cx.global::<WorkspacesHandle>();
        let entry = h.registry.active().ok_or(WorkspaceError::AdminRequired)?;
        let meta = h.active_meta.clone().ok_or(WorkspaceError::AdminRequired)?;
        (
            meta,
            h.keystore.clone(),
            h.team_secrets.clone(),
            entry.layout(&h.app_root),
        )
    };
    let admin_sig = ensure_personal_admin_sig(&ks)?;
    record_public_identity(cx, None, Some(&admin_sig));
    let removed = meta.remove_recipient(recipient_id, &admin_sig)?;
    if removed && !team_secrets.is_empty() {
        let recipients = meta.decoded_recipients()?;
        if !recipients.is_empty() {
            team_secrets.save_encrypted(
                &layout.secrets_shared_path(),
                meta.id,
                &recipients,
                layout.is_external(),
            )?;
        }
    }
    persist_updated_meta(cx, meta);
    Ok(removed)
}

/// Saves a team encrypted secret into `secrets.shared.enc` for all authorized workspace recipients.
pub fn upsert_team_secret(
    cx: &mut App,
    env_id: Option<Ulid>,
    entry: TeamSecretEntry,
) -> Result<(), WorkspaceError> {
    let (meta, layout, mut team) = {
        let h = cx.global::<WorkspacesHandle>();
        let active = h.registry.active().ok_or(WorkspaceError::AdminRequired)?;
        let meta = h.active_meta.clone().ok_or(WorkspaceError::AdminRequired)?;
        (meta, active.layout(&h.app_root), h.team_secrets.clone())
    };
    let recipients = meta.decoded_recipients()?;
    let list = match env_id {
        Some(eid) => team.environments.entry(eid).or_default(),
        None => &mut team.globals,
    };
    if let Some(existing) = list.iter_mut().find(|e| e.key == entry.key) {
        *existing = entry;
    } else {
        list.push(entry);
    }
    suppress_watcher(cx);
    team.save_encrypted(
        &layout.secrets_shared_path(),
        meta.id,
        &recipients,
        layout.is_external(),
    )?;
    let h = cx.global_mut::<WorkspacesHandle>();
    h.team_secrets = team;
    h.team_vault_state = VaultUnlockState::Unlocked;
    cx.refresh_windows();
    Ok(())
}

fn persist_updated_meta(cx: &mut App, meta: WorkspaceMeta) {
    let verification = meta.verify_policy();
    suppress_watcher(cx);
    if let Some(st) = store::store(cx) {
        st.write_workspace_meta(meta.clone());
    }
    let h = cx.global_mut::<WorkspacesHandle>();
    h.active_meta = Some(meta);
    h.policy_verification = verification;
    cx.refresh_windows();
}

/// Hot-switches the active workspace in-place without restarting the app.
pub fn switch_to(target_id: Ulid, workspace: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let (target_entry, app_root, keystore, manager) = {
        let Some(h) = handle(cx) else {
            return;
        };
        if h.switching || h.registry.active_workspace_id == Some(target_id) {
            return;
        }
        let Some(target_entry) = h.registry.get(target_id).cloned() else {
            return;
        };
        (
            target_entry,
            h.app_root.clone(),
            h.keystore.clone(),
            h.manager.clone(),
        )
    };

    // 1. Flush current workspace drafts & pending writes synchronously before switching.
    store::flush_on_exit(&workspace, cx);
    {
        let hm = cx.global_mut::<WorkspacesHandle>();
        hm.switching = true;
        hm.watcher = None;
        hm._watcher_task = None;
        hm.external_change_pending = false;
        hm.sync_status = SyncUiStatus::Idle;
        hm.sync_conflicts.clear();
        hm.notice = None;
    }
    cx.refresh_windows();

    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let bundle = cx
            .background_spawn(
                async move { open_workspace_bundle(&app_root, &target_entry, &keystore) },
            )
            .await;
        cx.update(|cx| {
            let (
                opened,
                mut loaded,
                meta,
                policy_verification,
                overrides,
                local_overrides,
                local_secrets,
                local_vault_state,
                team_secrets,
                team_vault_state,
                git_branch,
            ) = bundle;
            let load_errors = loaded.errors.clone();

            {
                let h = cx.global_mut::<WorkspacesHandle>();
                h.switching = false;
                h.registry.active_workspace_id = Some(target_id);
                if let Some(slot) = h.registry.get_mut(target_id) {
                    slot.last_opened_at = getcat_core::model::now_ms();
                }
                let _ = manager.save_registry(&h.registry);
                h.active_meta = meta;
                h.policy_verification = policy_verification;
                h.overrides = overrides;
                h.local_overrides = local_overrides;
                h.local_secrets = local_secrets;
                h.local_vault_state = local_vault_state;
                h.team_secrets = team_secrets;
                h.team_vault_state = team_vault_state;
                h.git_branch = git_branch;
                h.load_errors = load_errors;
            }

            // 2. Atomically swap Store, Variables, Collections, Cookies, OAuth, and HTTP Clients.
            store::install(cx, opened);
            let persist_vars = store::store(cx).is_none_or(|st| {
                variables::should_persist(&st.layout().variables_path(), &loaded.errors)
            });
            variables::install(cx, loaded.variables.take(), persist_vars);
            let persist_tree = store::store(cx).is_none_or(|st| {
                variables::should_persist(&st.layout().collections_path(), &loaded.errors)
            });
            collections::install(cx, loaded.collections.take(), persist_tree);
            collections::migrate_loaded(cx, &mut loaded);
            let persist_cookies = store::store(cx).is_none_or(|st| {
                variables::should_persist(&st.layout().cookies_path(), &loaded.errors)
            });
            cookies::load(cx, loaded.cookies.take(), persist_cookies);
            let persist_tokens = store::store(cx).is_none_or(|st| {
                variables::should_persist(&st.layout().oauth_tokens_path(), &loaded.errors)
            });
            oauth::load(cx, loaded.oauth_tokens.take(), persist_tokens);

            let effective = effective_request_settings(cx);
            bridge::rebuild_client(cx, &effective);

            // 3. Reload the main Workspace entity in-place inside the same window.
            let _ = window_handle.update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| ws.reload_from_loaded(loaded, window, cx));
                start_external_watcher(workspace.clone(), window, cx);
            });
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Creates a new managed workspace and immediately switches to it.
/// Signs `workspace.meta.json` only if the device already has an unlocked/silent identity;
/// otherwise creates an unsigned workspace (upgraded lazily when security policy is configured)
/// so creating a workspace never triggers unexpected OS keychain prompts.
pub fn create_managed(
    name: &str,
    color: Option<String>,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WorkspaceEntry, WorkspaceError> {
    let (manager, mut reg, ks, has_identity) = {
        let h = cx.global::<WorkspacesHandle>();
        (
            h.manager.clone(),
            h.registry.clone(),
            h.keystore.clone(),
            h.public_identity.is_complete(),
        )
    };
    let (admin_sig, kem) = if has_identity {
        (
            load_personal_admin_sig_silent(&ks).ok().flatten(),
            load_personal_kem_silent(&ks).ok().flatten(),
        )
    } else {
        (None, None)
    };
    let entry = manager.create_managed(
        &mut reg,
        name,
        color,
        "Owner",
        admin_sig.as_ref(),
        kem.as_ref(),
    )?;
    let target_id = entry.local_state_id;
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        // Keep previous active id until `switch_to` flushes and transitions cleanly.
        let prev = h.registry.active_workspace_id;
        h.registry = reg;
        h.registry.active_workspace_id = prev;
    }
    switch_to(target_id, workspace, window, cx);
    Ok(entry)
}

/// Creates a new external folder-backed workspace and immediately switches to it.
/// Uses the same non-interactive lazy-signing policy as [`create_managed`].
pub fn create_external(
    name: &str,
    color: Option<String>,
    dir: &Path,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WorkspaceEntry, WorkspaceError> {
    let (manager, mut reg, ks, has_identity) = {
        let h = cx.global::<WorkspacesHandle>();
        (
            h.manager.clone(),
            h.registry.clone(),
            h.keystore.clone(),
            h.public_identity.is_complete(),
        )
    };
    let (admin_sig, kem) = if has_identity {
        (
            load_personal_admin_sig_silent(&ks).ok().flatten(),
            load_personal_kem_silent(&ks).ok().flatten(),
        )
    } else {
        (None, None)
    };
    let entry = manager.create_external(
        &mut reg,
        name,
        color,
        dir,
        "Owner",
        admin_sig.as_ref(),
        kem.as_ref(),
    )?;
    let target_id = entry.local_state_id;
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        let prev = h.registry.active_workspace_id;
        h.registry = reg;
        h.registry.active_workspace_id = prev;
    }
    switch_to(target_id, workspace, window, cx);
    Ok(entry)
}

/// Opens an existing external folder as a workspace.
pub fn open_external(
    dir: &Path,
    allow_duplicate_as_copy: bool,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<OpenExternalOutcome, WorkspaceError> {
    let (manager, mut reg) = {
        let h = cx.global::<WorkspacesHandle>();
        (h.manager.clone(), h.registry.clone())
    };
    let outcome = manager.open_external(&mut reg, dir, allow_duplicate_as_copy)?;
    if let OpenExternalOutcome::Opened(ref entry) = outcome {
        let target_id = entry.local_state_id;
        let prev = cx.global::<WorkspacesHandle>().registry.active_workspace_id;
        {
            let h = cx.global_mut::<WorkspacesHandle>();
            h.registry = reg;
            h.registry.active_workspace_id = prev;
        }
        if prev != Some(target_id) {
            switch_to(target_id, workspace, window, cx);
        }
    }
    Ok(outcome)
}

/// Moves the active workspace's shared files to an empty external directory and reloads.
pub fn move_active_to_external(
    target_dir: &Path,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WorkspaceEntry, WorkspaceError> {
    store::flush_on_exit(&workspace, cx);
    let (manager, mut reg, active_id) = {
        let h = cx.global::<WorkspacesHandle>();
        let id = h
            .registry
            .active_workspace_id
            .ok_or(WorkspaceError::AdminRequired)?;
        (h.manager.clone(), h.registry.clone(), id)
    };
    let updated = manager.move_shared_to_external(&mut reg, active_id, target_dir)?;
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        h.registry = reg;
        h.registry.active_workspace_id = None;
    }
    switch_to(updated.local_state_id, workspace, window, cx);
    Ok(updated)
}

/// Relinks a moved external workspace directory without copying files.
pub fn relink_workspace(
    local_state_id: Ulid,
    new_dir: &Path,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WorkspaceEntry, WorkspaceError> {
    let (manager, mut reg) = {
        let h = cx.global::<WorkspacesHandle>();
        (h.manager.clone(), h.registry.clone())
    };
    let updated = manager.relink_external(&mut reg, local_state_id, new_dir)?;
    let was_active =
        cx.global::<WorkspacesHandle>().registry.active_workspace_id == Some(local_state_id);
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        h.registry = reg;
        if was_active {
            h.registry.active_workspace_id = None;
        }
    }
    if was_active {
        switch_to(local_state_id, workspace, window, cx);
    }
    Ok(updated)
}

/// Renames a workspace entry (and updates its badge color).
#[allow(dead_code)]
pub fn rename_workspace(
    local_state_id: Ulid,
    new_name: &str,
    color: Option<String>,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err(WorkspaceError::EmptyName);
    }
    let h = cx.global_mut::<WorkspacesHandle>();
    let entry = h
        .registry
        .get_mut(local_state_id)
        .ok_or(WorkspaceError::NotFound(local_state_id))?;
    entry.name = trimmed.to_string();
    if color.is_some() {
        entry.color = color;
    }
    h.manager.save_registry(&h.registry)?;
    if h.registry.active_workspace_id == Some(local_state_id)
        && let Some(ref mut meta) = h.active_meta
    {
        meta.name = trimmed.to_string();
        let meta_clone = meta.clone();
        if let Some(st) = store::store(cx) {
            st.write_workspace_meta(meta_clone);
        }
    }
    cx.refresh_windows();
    Ok(())
}

/// Toggles read-only mode on a workspace entry.
pub fn set_read_only(local_state_id: Ulid, read_only: bool, cx: &mut App) {
    let h = cx.global_mut::<WorkspacesHandle>();
    if let Some(entry) = h.registry.get_mut(local_state_id) {
        entry.read_only = read_only;
        let _ = h.manager.save_registry(&h.registry);
    }
    cx.refresh_windows();
}

/// Removes a workspace from the registry; switches to another workspace if it was active.
pub fn remove_workspace(
    local_state_id: Ulid,
    delete_managed_files: bool,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let was_active =
        cx.global::<WorkspacesHandle>().registry.active_workspace_id == Some(local_state_id);
    if was_active {
        store::flush_on_exit(&workspace, cx);
    }
    let (manager, mut reg) = {
        let h = cx.global::<WorkspacesHandle>();
        (h.manager.clone(), h.registry.clone())
    };
    manager.remove_workspace(&mut reg, local_state_id, delete_managed_files)?;
    let next_active = reg.active_workspace_id;
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        h.registry = reg;
        if was_active {
            h.registry.active_workspace_id = None;
        }
    }
    if was_active && let Some(next_id) = next_active {
        switch_to(next_id, workspace, window, cx);
    } else {
        cx.refresh_windows();
    }
    Ok(())
}

/// Starts (or restarts) the external directory file watcher for the active workspace.
pub fn start_external_watcher(workspace: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let Some(h) = handle(cx) else {
        return;
    };
    let Some(entry) = h.registry.active() else {
        return;
    };
    if !entry.is_external() {
        let hm = cx.global_mut::<WorkspacesHandle>();
        hm.watcher = None;
        hm._watcher_task = None;
        return;
    }
    let shared_root = entry.shared_root(&h.app_root);
    let Ok((watcher, rx)) = WorkspaceWatcher::start(&shared_root) else {
        return;
    };
    let window_handle = window.window_handle();
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(600))
                .await;
            let mut changed = false;
            while let Ok(WorkspaceFsEvent::Changed(_)) = rx.try_recv() {
                changed = true;
            }
            if !changed {
                continue;
            }
            let reload_target = cx.update(|cx| {
                let h = cx.try_global::<WorkspacesHandle>()?;
                let active = h.registry.active()?;
                Some((active.layout(&h.app_root), active.shared_root(&h.app_root)))
            });
            let Some((layout, shared)) = reload_target else {
                break;
            };
            let (loaded, branch) = cx
                .background_spawn(async move {
                    let loaded = load_all(&layout);
                    let branch = git::current_git_branch(&shared);
                    (loaded, branch)
                })
                .await;
            cx.update(|cx| {
                if cx.has_global::<WorkspacesHandle>() {
                    let h = cx.global_mut::<WorkspacesHandle>();
                    h.git_branch = branch;
                    h.load_errors = loaded.errors.clone();
                    h.external_change_pending = true;
                    if let Some(meta) = loaded.workspace_meta.clone() {
                        h.policy_verification = meta.verify_policy();
                        h.active_meta = Some(meta);
                    }
                }
                let _ = window_handle.update(cx, |_, window, cx| {
                    apply_shared_reload(loaded, workspace.clone(), window, cx);
                });
                cx.refresh_windows();
            });
        }
    });
    let hm = cx.global_mut::<WorkspacesHandle>();
    hm.watcher = Some(watcher);
    hm._watcher_task = Some(task);
}

fn apply_shared_reload(
    mut loaded: Loaded,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let persist_vars = store::store(cx)
        .is_none_or(|st| variables::should_persist(&st.layout().variables_path(), &loaded.errors));
    if let Some(mut vars_loaded) = loaded.variables.take() {
        // Preserve currently selected environment in memory across external file reloads.
        let prev_active = variables::variables(cx).active_environment;
        if prev_active.is_some_and(|id| vars_loaded.env(Some(id)).is_some()) {
            vars_loaded.active_environment = prev_active;
        }
        variables::install(cx, Some(vars_loaded), persist_vars);
    }
    let persist_tree = store::store(cx).is_none_or(|st| {
        variables::should_persist(&st.layout().collections_path(), &loaded.errors)
    });
    if let Some(tree) = loaded.collections.take() {
        collections::install(cx, Some(tree), persist_tree);
    }
    workspace.update(cx, |ws, cx| {
        ws.refresh_shared_from_disk(loaded.requests, window, cx)
    });
    if cx.has_global::<WorkspacesHandle>() {
        cx.global_mut::<WorkspacesHandle>().external_change_pending = false;
    }
}

fn sync_cred_account(local_state_id: Ulid) -> String {
    format!("sync-cred-{local_state_id}")
}

/// Saves BYOS sync configuration (sanitized) into `workspaces.json` and credentials into OS keystore.
pub fn configure_remote_sync(
    config: SyncConfig,
    creds: SyncCredentials,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let (local_state_id, ks) = {
        let h = cx.global_mut::<WorkspacesHandle>();
        let entry = h.registry.active().ok_or(WorkspaceError::AdminRequired)?;
        let id = entry.local_state_id;
        let slot = h.registry.get_mut(id).ok_or(WorkspaceError::NotFound(id))?;
        slot.sync = WorkspaceSyncConfig::Remote(config);
        h.manager.save_registry(&h.registry)?;
        (id, h.keystore.clone())
    };
    let cred_bytes = serde_json::to_vec(&creds)
        .map_err(|e| WorkspaceError::Crypto(getcat_core::crypto::CryptoError::Json(e)))?;
    ks.set_secret(&sync_cred_account(local_state_id), &cred_bytes)?;
    cx.refresh_windows();
    Ok(())
}

/// Exports a credential-free connection template JSON string for sharing with teammates.
pub fn export_sync_template(cx: &App) -> Option<String> {
    let entry = active_entry(cx)?;
    let WorkspaceSyncConfig::Remote(ref config) = entry.sync else {
        return None;
    };
    SyncConnectionTemplate::new(&entry.name, config.clone())
        .to_json_pretty()
        .ok()
}

/// Triggers a 3-way BYOS sync (S3 or WebDAV) for the active workspace on the Tokio runtime.
pub fn trigger_remote_sync(workspace: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let (entry, sync_cfg, layout, ks, meta, read_only) = {
        let Some(h) = handle(cx) else {
            return;
        };
        if matches!(h.sync_status, SyncUiStatus::Syncing) {
            return;
        }
        let Some(entry) = h.registry.active().cloned() else {
            return;
        };
        let WorkspaceSyncConfig::Remote(sync_cfg) = entry.sync.clone() else {
            return;
        };
        let layout = entry.layout(&h.app_root);
        let read_only = entry.read_only || sync_cfg.read_only();
        (
            entry,
            sync_cfg,
            layout,
            h.keystore.clone(),
            h.active_meta.clone(),
            read_only,
        )
    };

    // Flush pending local writes before syncing.
    store::flush_on_exit(&workspace, cx);

    let req_settings = effective_request_settings(cx);

    cx.global_mut::<WorkspacesHandle>().sync_status = SyncUiStatus::Syncing;
    cx.refresh_windows();

    let window_handle = window.window_handle();
    let fut = async move {
        let creds_bytes = ks
            .get_secret(&sync_cred_account(entry.local_state_id))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Sync credentials not configured on this device".to_string())?;
        let creds: SyncCredentials =
            serde_json::from_slice(&creds_bytes).map_err(|e| e.to_string())?;

        let client =
            getcat_core::sync::build_sync_client(&req_settings).map_err(|e| e.to_string())?;

        let e2ee_holder = if sync_cfg.e2ee() {
            let m = meta.ok_or_else(|| "E2EE sync requires workspace.meta.json".to_string())?;
            let recipients = m.decoded_recipients().map_err(|e| e.to_string())?;
            let identity = ensure_personal_kem(&ks).map_err(|e| e.to_string())?;
            Some((m.id, recipients, identity))
        } else {
            None
        };

        let opts = SyncRunOptions {
            shared_root: layout.shared_root(),
            local_root: layout.local_root(),
            external_perms: layout.is_external(),
            read_only,
            e2ee: e2ee_holder
                .as_ref()
                .map(|(ws_id, recipients, identity)| SyncE2eeContext {
                    workspace_id: *ws_id,
                    recipients,
                    identity,
                    recipient_id: None,
                }),
        };

        let report = match (sync_cfg, creds) {
            (
                SyncConfig::S3(cfg),
                SyncCredentials::S3 {
                    access_key,
                    secret_key,
                    session_token,
                },
            ) => {
                let backend = S3Backend::new(client, cfg, access_key, secret_key, session_token)
                    .map_err(|e| e.to_string())?;
                run_sync(&backend, &opts).await.map_err(|e| e.to_string())?
            }
            (SyncConfig::WebDav(cfg), SyncCredentials::WebDav { username, password }) => {
                let backend = WebDavBackend::new(client, cfg, username, password)
                    .map_err(|e| e.to_string())?;
                run_sync(&backend, &opts).await.map_err(|e| e.to_string())?
            }
            _ => return Err("Sync credentials do not match configured backend".into()),
        };

        let need_reload = !report.pulled.is_empty() || !report.deleted_local.is_empty();
        let reloaded = if need_reload {
            Some(load_all(&layout))
        } else {
            None
        };
        Ok::<_, String>((report, reloaded))
    };

    let task = Tokio::spawn(cx, fut);
    cx.spawn(async move |cx| {
        let outcome = task.await;
        cx.update(|cx| {
            match outcome {
                Ok(Ok((report, reloaded))) => {
                    {
                        let h = cx.global_mut::<WorkspacesHandle>();
                        h.sync_conflicts = report.conflicts.clone();
                        h.sync_status = SyncUiStatus::Synced(report);
                    }
                    if let Some(loaded) = reloaded {
                        let _ = window_handle.update(cx, |_, window, cx| {
                            apply_shared_reload(loaded, workspace.clone(), window, cx);
                        });
                    }
                }
                Ok(Err(msg)) => {
                    cx.global_mut::<WorkspacesHandle>().sync_status = SyncUiStatus::Error(msg);
                }
                Err(join_err) => {
                    cx.global_mut::<WorkspacesHandle>().sync_status =
                        SyncUiStatus::Error(join_err.to_string());
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Resolves a single conflict from the last BYOS sync pass.
pub fn resolve_remote_conflict(
    conflict_index: usize,
    resolution: ConflictResolution,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(h) = handle(cx) else {
        return;
    };
    let Some(conflict) = h.sync_conflicts.get(conflict_index).cloned() else {
        return;
    };
    let Some(entry) = h.registry.active().cloned() else {
        return;
    };
    let WorkspaceSyncConfig::Remote(sync_cfg) = entry.sync.clone() else {
        return;
    };
    let layout = entry.layout(&h.app_root);
    let ks = h.keystore.clone();
    let meta = h.active_meta.clone();
    let req_settings = effective_request_settings(cx);
    let window_handle = window.window_handle();

    let fut = async move {
        let creds_bytes = ks
            .get_secret(&sync_cred_account(entry.local_state_id))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Sync credentials missing".to_string())?;
        let creds: SyncCredentials =
            serde_json::from_slice(&creds_bytes).map_err(|e| e.to_string())?;
        let client =
            getcat_core::sync::build_sync_client(&req_settings).map_err(|e| e.to_string())?;
        let e2ee_holder = if sync_cfg.e2ee() {
            let m = meta.ok_or_else(|| "E2EE sync requires workspace.meta.json".to_string())?;
            let recipients = m.decoded_recipients().map_err(|e| e.to_string())?;
            let identity = ensure_personal_kem(&ks).map_err(|e| e.to_string())?;
            Some((m.id, recipients, identity))
        } else {
            None
        };
        let opts = SyncRunOptions {
            shared_root: layout.shared_root(),
            local_root: layout.local_root(),
            external_perms: layout.is_external(),
            read_only: false,
            e2ee: e2ee_holder
                .as_ref()
                .map(|(ws_id, recipients, identity)| SyncE2eeContext {
                    workspace_id: *ws_id,
                    recipients,
                    identity,
                    recipient_id: None,
                }),
        };
        match (sync_cfg, creds) {
            (
                SyncConfig::S3(cfg),
                SyncCredentials::S3 {
                    access_key,
                    secret_key,
                    session_token,
                },
            ) => {
                let backend = S3Backend::new(client, cfg, access_key, secret_key, session_token)
                    .map_err(|e| e.to_string())?;
                resolve_conflict(&backend, &opts, &conflict, resolution)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            (SyncConfig::WebDav(cfg), SyncCredentials::WebDav { username, password }) => {
                let backend = WebDavBackend::new(client, cfg, username, password)
                    .map_err(|e| e.to_string())?;
                resolve_conflict(&backend, &opts, &conflict, resolution)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            _ => return Err("Credentials mismatch".into()),
        }
        Ok::<_, String>(load_all(&layout))
    };

    let task = Tokio::spawn(cx, fut);
    cx.spawn(async move |cx| {
        if let Ok(Ok(loaded)) = task.await {
            cx.update(|cx| {
                if cx.has_global::<WorkspacesHandle>() {
                    let h = cx.global_mut::<WorkspacesHandle>();
                    if conflict_index < h.sync_conflicts.len() {
                        h.sync_conflicts.remove(conflict_index);
                    }
                }
                let _ = window_handle.update(cx, |_, window, cx| {
                    apply_shared_reload(loaded, workspace.clone(), window, cx);
                });
                cx.refresh_windows();
            });
        }
    })
    .detach();
}
