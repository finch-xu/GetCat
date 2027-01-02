//! Multi-workspace session manager: registry, hot-switching, three-layer vaults,
//! post-quantum security policies, external Git file watcher, and BYOS S3/WebDAV sync.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use getcat_core::crypto::{
    AdminSigningKeyPair, CryptoError, HybridKemKeyPair,
    keystore::{KeyStore, MASTER_KEY_ACCOUNT, OsKeyStore, PublicIdentity},
    vault::{LocalSecrets, TeamSecretEntry, TeamSecrets},
};
use getcat_core::export::archive::{
    ArchivePreset, ExportArchiveReport, ImportArchiveOptions, InspectedArchive,
    WorkspaceArchiveOptions,
};
use getcat_core::model::{AppSettings, KeyValue, RequestSettings, Ulid, Variable, VariableSets};
use getcat_core::store::codec::{decode, encode};
use getcat_core::store::disk::{load_all, write_atomic, write_atomic_user};
use getcat_core::store::{Layout, LoadError, Loaded, Store, StoreError};
use getcat_core::sync::engine::{
    ConflictResolution, RemoteProbeResult, SyncConflict, SyncE2eeContext, SyncLedger, SyncReport,
    SyncRunOptions, probe_remote_workspace, resolve_conflict, run_sync,
};
use getcat_core::sync::s3::S3Backend;
use getcat_core::sync::webdav::WebDavBackend;
use getcat_core::sync::{SyncConfig, SyncConnectionTemplate, SyncCredentials};
use getcat_core::vars::{self, EffectiveVariableSets};
use getcat_core::workspace::watcher::{WorkspaceFsEvent, WorkspaceWatcher};
use getcat_core::workspace::{
    APP_SETTINGS_FILE, CreateWorkspaceOptions, LocalVariableOverrides, MigrationMode,
    MigrationOptions, MigrationPreflight, MigrationReport, MigrationTarget,
    NormalizedWorkspaceSnapshot, OpenExternalOptions, OpenExternalOutcome, PolicyVerification,
    RecipientRole, SecretMigrationPolicy, WorkspaceEncryptionMode, WorkspaceEntry,
    WorkspaceEntrySnapshot, WorkspaceError, WorkspaceInspection, WorkspaceLeakItem,
    WorkspaceManager, WorkspaceMeta, WorkspaceOverrides, WorkspaceRegistry, WorkspaceSyncConfig,
    git,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task, Window};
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

/// Monotonic workspace session token used to reject stale async callbacks after a hot-switch
/// (including A -> B -> A round-trips where `workspace_id` matches A again).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkspaceToken {
    pub workspace_id: Option<Ulid>,
    pub epoch: u64,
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
    pub per_workspace_sync_status: BTreeMap<Ulid, SyncUiStatus>,
    pub per_workspace_sync_conflicts: BTreeMap<Ulid, Vec<SyncConflict>>,
    pub notice: Option<String>,
    pub switching: bool,
    pub switch_epoch: u64,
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
        per_workspace_sync_status: BTreeMap::new(),
        per_workspace_sync_conflicts: BTreeMap::new(),
        notice: None,
        switching: false,
        switch_epoch: 1,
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

    let (team_secrets, team_vault_state) =
        load_team_secrets_silent(&layout, meta.as_ref(), entry.local_state_id, keystore);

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

/// Returns `true` while a workspace hot-switch is in progress and new background work must not
/// enter the outgoing workspace.
pub fn is_switching(cx: &App) -> bool {
    handle(cx).is_some_and(|h| h.switching)
}

/// Captures the active workspace identity and monotonic switch epoch.
/// When multi-workspace state is not installed (e.g. standalone unit tests), returns the zero
/// default token.
pub fn current_token(cx: &App) -> WorkspaceToken {
    match handle(cx) {
        Some(h) => WorkspaceToken {
            workspace_id: h.registry.active_workspace_id,
            epoch: h.switch_epoch,
        },
        None => WorkspaceToken::default(),
    }
}

/// Returns `true` only when `token` still matches the currently active workspace session and no
/// workspace switch is underway.
pub fn is_token_current(cx: &App, token: WorkspaceToken) -> bool {
    match handle(cx) {
        Some(h) => {
            !h.switching
                && h.registry.active_workspace_id == token.workspace_id
                && h.switch_epoch == token.epoch
        }
        None => token == WorkspaceToken::default(),
    }
}

/// Active workspace display name, if loaded.
pub fn active_workspace_name(cx: &App) -> Option<&str> {
    active_entry(cx).map(|e| e.name.as_str())
}

/// Active workspace's shared global headers from `workspace.meta.json`.
pub fn global_headers(cx: &App) -> &[KeyValue] {
    cx.try_global::<WorkspacesHandle>()
        .and_then(|h| h.active_meta.as_ref())
        .map(|m| m.default_request.headers.as_slice())
        .unwrap_or(&[])
}

/// Updates the active workspace's shared global headers in `workspace.meta.json`.
pub fn update_active_global_headers(
    headers: Vec<KeyValue>,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    if !cx.has_global::<WorkspacesHandle>() {
        return Ok(());
    }
    if headers == global_headers(cx) {
        return Ok(());
    }
    let (target_id, entry, existing_meta) = {
        let h = cx.global::<WorkspacesHandle>();
        let Some(target_id) = h.registry.active_workspace_id else {
            return Ok(());
        };
        let entry = h
            .registry
            .get(target_id)
            .cloned()
            .ok_or(WorkspaceError::NotFound(target_id))?;
        (target_id, entry, h.active_meta.clone())
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    let mut meta = existing_meta
        .unwrap_or_else(|| WorkspaceMeta::new_unsigned(entry.workspace_id, &entry.name));
    meta.default_request.headers = headers;
    persist_meta_for_target(cx, target_id, meta)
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
        .map(|m| m.security_policy.strips_shared_secrets())
        .unwrap_or(true)
}

/// Effective [`RequestSettings`] for the active workspace (global settings + shared defaults + local overrides).
pub fn effective_request_settings(cx: &App) -> RequestSettings {
    effective_workspace_config(cx).request
}

/// Full effective configuration (network/request settings, LLM display defaults, and per-field
/// provenance) for the active workspace (`Global → Workspace Shared → Workspace Local`).
pub fn effective_workspace_config(cx: &App) -> getcat_core::workspace::EffectiveRequestConfig {
    let app = settings::current(cx);
    let Some(h) = handle(cx) else {
        return getcat_core::workspace::EffectiveRequestConfig::resolve_workspace(
            app,
            None,
            &WorkspaceOverrides::default(),
        );
    };
    let shared_defaults = h.active_meta.as_ref().map(|m| &m.default_request);
    getcat_core::workspace::EffectiveRequestConfig::resolve_workspace(
        app,
        shared_defaults,
        &h.overrides,
    )
}

/// Full effective configuration for a single request (`Global → Workspace → RequestOptions`).
pub fn effective_request_config(
    cx: &App,
    options: &getcat_core::model::RequestOptions,
) -> getcat_core::workspace::EffectiveRequestConfig {
    effective_workspace_config(cx).with_request_options(options)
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
#[cfg(test)]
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
    let Some(id) = active_entry(cx).map(|e| e.local_state_id) else {
        on_done(Err("Workspace state unavailable".into()), cx);
        return;
    };
    unlock_target_vaults(id, cx, on_done);
}

/// Explicitly unlocks any locked local (`secrets.enc`) and/or team (`secrets.shared.enc`) vaults
/// for ANY workspace (active or inactive) on a background thread.
pub fn unlock_target_vaults(
    target_id: Ulid,
    cx: &mut App,
    on_done: impl FnOnce(Result<(), String>, &mut App) + 'static,
) {
    let Some((app_root, keystore, layout, is_active, local_locked, team_locked, mode)) = handle(cx)
        .and_then(|h| {
            let (entry, layout, meta) = load_target_meta(h, target_id).ok()?;
            let is_active = h.registry.active_workspace_id == Some(target_id);
            let local_locked = if is_active {
                h.local_vault_state == VaultUnlockState::Locked
            } else {
                layout.secrets_local_path().is_file()
            };
            let team_locked = if is_active {
                h.team_vault_state == VaultUnlockState::Locked
            } else {
                layout.secrets_shared_path().is_file()
            };
            let mode = meta
                .as_ref()
                .map(|m| m.security_policy.effective_encryption_mode())
                .unwrap_or(WorkspaceEncryptionMode::PostQuantumTeam);
            let _ = entry;
            Some((
                h.app_root.clone(),
                h.keystore.clone(),
                layout,
                is_active,
                local_locked,
                team_locked,
                mode,
            ))
        })
    else {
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
                    if mode == WorkspaceEncryptionMode::Passphrase {
                        match load_workspace_passphrase(&keystore, target_id) {
                            Ok(Some(pass)) => {
                                match TeamSecrets::load_passphrase_encrypted(
                                    &layout.secrets_shared_path(),
                                    &pass,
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
                                        "Workspace passphrase not saved on this device".to_string(),
                                    );
                                }
                            }
                            Err(e) => {
                                if first_err.is_none() {
                                    first_err = Some(e.to_string());
                                }
                            }
                        }
                    } else {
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
                }

                (app_root, local_result, team_result, pub_kem, first_err)
            })
            .await;

        cx.update(|cx| {
            let (app_root, local_result, team_result, pub_kem, first_err) = outcome;
            if cx.has_global::<WorkspacesHandle>() {
                let h = cx.global_mut::<WorkspacesHandle>();
                if is_active && h.registry.active_workspace_id == Some(target_id) {
                    if let Some(local) = local_result {
                        h.local_secrets = local;
                        h.local_vault_state = VaultUnlockState::Unlocked;
                    }
                    if let Some(team) = team_result {
                        h.team_secrets = team;
                        h.team_vault_state = VaultUnlockState::Unlocked;
                    }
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
        accounts.push(passphrase_account(entry.local_state_id));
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
#[cfg(test)]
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
#[cfg(test)]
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
            let mut signed = WorkspaceMeta::new_signed(&m.name, "admin", &admin_sig, &kem)?;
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
            let mut m = WorkspaceMeta::new_signed(&entry.name, "admin", &admin_sig, &kem)?;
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
#[cfg(test)]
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
            let mut signed = WorkspaceMeta::new_signed(&m.name, "admin", &admin_sig, &kem)?;
            signed.id = m.id;
            signed.description = m.description;
            signed.default_request = m.default_request;
            signed.sign_policy(signed.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            signed
        }
        None => {
            let kem = ensure_personal_kem(&ks)?;
            let mut m = WorkspaceMeta::new_signed(&entry.name, "admin", &admin_sig, &kem)?;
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
#[cfg(test)]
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
#[cfg(test)]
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

#[cfg(test)]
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

    // 1. Stop active outgoing runs/tasks in the current workspace context, then flush drafts and
    // pending writes synchronously before blocking new work and swapping globals.
    workspace.update(cx, |ws, cx| {
        ws.prepare_for_workspace_switch(window, cx);
    });
    store::flush_on_exit(&workspace, cx);
    {
        let hm = cx.global_mut::<WorkspacesHandle>();
        hm.switching = true;
        hm.switch_epoch = hm.switch_epoch.wrapping_add(1);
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
                h.switch_epoch = h.switch_epoch.wrapping_add(1);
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
#[cfg(test)]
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
        "admin",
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
#[cfg(test)]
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
        "admin",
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
#[allow(dead_code)]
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
#[allow(dead_code)]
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
    let Ok((watcher, mut rx)) = WorkspaceWatcher::start(&shared_root) else {
        return;
    };
    let window_handle = window.window_handle();
    let task = cx.spawn(async move |cx| {
        while let Some(WorkspaceFsEvent::Changed(_)) = rx.recv().await {
            // Coalesce bursty external writes (such as git pull / branch switches) with a short
            // trailing debounce after the first event arrives, avoiding periodic wakeups when idle.
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            while rx.try_recv().is_ok() {}
            let reload_target = cx.update(|cx| {
                let h = cx.try_global::<WorkspacesHandle>()?;
                let active = h.registry.active()?;
                Some(GitSharedReloadTarget {
                    workspace_id: active.local_state_id,
                    layout: active.layout(&h.app_root),
                    shared_root: active.shared_root(&h.app_root),
                    keystore: h.keystore.clone(),
                })
            });
            let Some(target) = reload_target else {
                break;
            };
            let data = cx
                .background_spawn(async move {
                    let loaded = load_all(&target.layout);
                    let branch = git::current_git_branch(&target.shared_root);
                    let (team_secrets, team_vault_state) = load_team_secrets_silent(
                        &target.layout,
                        loaded.workspace_meta.as_ref(),
                        target.workspace_id,
                        &target.keystore,
                    );
                    GitSharedReloadData {
                        workspace_id: target.workspace_id,
                        layout: target.layout,
                        loaded,
                        branch,
                        team_secrets,
                        team_vault_state,
                    }
                })
                .await;
            cx.update(|cx| {
                if handle(cx).and_then(|h| h.registry.active_workspace_id)
                    != Some(data.workspace_id)
                {
                    return;
                }
                let loaded = apply_handle_reload_meta(data, true, cx);
                let _ = window_handle.update(cx, |_, window, cx| {
                    apply_shared_reload(loaded, workspace.clone(), window, cx);
                    workspace.update(cx, |ws, cx| ws.refresh_overview_git_status(cx));
                });
                cx.refresh_windows();
            });
        }
    });
    let hm = cx.global_mut::<WorkspacesHandle>();
    hm.watcher = Some(watcher);
    hm._watcher_task = Some(task);
}

/// Snapshot of active workspace paths and keystore captured on the UI thread before running a
/// background Git reload so disk reads and team-secret decryption never block the UI thread.
pub(crate) struct GitSharedReloadTarget {
    workspace_id: Ulid,
    layout: Layout,
    shared_root: PathBuf,
    keystore: Arc<OsKeyStore>,
}

/// Background-loaded shared workspace files ready to apply in-place on the UI thread.
pub(crate) struct GitSharedReloadData {
    workspace_id: Ulid,
    layout: Layout,
    loaded: Loaded,
    branch: Option<String>,
    team_secrets: TeamSecrets,
    team_vault_state: VaultUnlockState,
}

/// Captures the active workspace reload target on the UI thread before spawning background Git work.
pub(crate) fn prepare_shared_reload(cx: &App) -> Option<GitSharedReloadTarget> {
    let h = handle(cx)?;
    let active = h.registry.active()?;
    Some(GitSharedReloadTarget {
        workspace_id: active.local_state_id,
        layout: active.layout(&h.app_root),
        shared_root: active.shared_root(&h.app_root),
        keystore: h.keystore.clone(),
    })
}

/// Runs read-only disk reload, branch detection, and silent team-secret decryption on a background thread.
pub(crate) fn load_shared_reload_bg(target: GitSharedReloadTarget) -> GitSharedReloadData {
    let loaded = getcat_core::store::disk::load_all_readonly(&target.layout);
    let branch = git::current_git_branch(&target.shared_root);
    let (team_secrets, team_vault_state) = load_team_secrets_silent(
        &target.layout,
        loaded.workspace_meta.as_ref(),
        target.workspace_id,
        &target.keystore,
    );
    GitSharedReloadData {
        workspace_id: target.workspace_id,
        layout: target.layout,
        loaded,
        branch,
        team_secrets,
        team_vault_state,
    }
}

fn apply_handle_reload_meta(
    data: GitSharedReloadData,
    mark_external_pending: bool,
    cx: &mut App,
) -> Loaded {
    if cx.has_global::<WorkspacesHandle>() {
        let meta_path = data.layout.workspace_meta_path();
        let has_meta_err = data.loaded.errors.iter().any(|e| e.path == meta_path);
        let h = cx.global_mut::<WorkspacesHandle>();
        h.git_branch = data.branch;
        h.load_errors = data.loaded.errors.clone();
        if mark_external_pending {
            h.external_change_pending = true;
        }
        if let Some(meta) = data.loaded.workspace_meta.clone() {
            h.policy_verification = meta.verify_policy();
            h.active_meta = Some(meta);
        } else if !has_meta_err {
            h.active_meta = None;
            h.policy_verification = PolicyVerification::Unsigned;
        }
        h.team_secrets = data.team_secrets;
        h.team_vault_state = data.team_vault_state;
    }
    data.loaded
}

/// Updates the cached `git_branch` for the active workspace (e.g. after checkout or commit).
pub(crate) fn update_active_git_branch(branch: Option<String>, cx: &mut App) {
    if cx.has_global::<WorkspacesHandle>() {
        let h = cx.global_mut::<WorkspacesHandle>();
        if h.git_branch != branch {
            h.git_branch = branch;
        }
    }
}

/// Applies background-loaded shared workspace files in-place after a Git operation without
/// blocking the UI thread or re-entering `Workspace::update`.
pub(crate) fn apply_git_reload_in_place(
    data: GitSharedReloadData,
    ws: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if handle(cx).and_then(|h| h.registry.active_workspace_id) != Some(data.workspace_id) {
        return;
    }
    let loaded = apply_handle_reload_meta(data, false, cx);
    apply_shared_reload_in_place(loaded, ws, window, cx);
}

fn apply_shared_reload(
    loaded: Loaded,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    workspace.update(cx, |ws, cx| {
        apply_shared_reload_in_place(loaded, ws, window, cx);
    });
}

fn apply_shared_reload_in_place(
    mut loaded: Loaded,
    ws: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let layout_opt = store::store(cx).map(|st| st.layout().clone());
    let has_vars_err = layout_opt.as_ref().is_some_and(|l| {
        let vars_p = l.variables_path();
        let globals_p = l.globals_path();
        let envs_dir = l.environments_dir();
        loaded
            .errors
            .iter()
            .any(|e| e.path == vars_p || e.path == globals_p || e.path.starts_with(&envs_dir))
    });
    let persist_vars = layout_opt
        .as_ref()
        .is_none_or(|l| variables::should_persist(&l.variables_path(), &loaded.errors));
    if let Some(mut vars_loaded) = loaded.variables.take() {
        // Preserve currently selected environment in memory across external file reloads.
        let prev_active = variables::variables(cx).active_environment;
        if prev_active.is_some_and(|id| vars_loaded.env(Some(id)).is_some()) {
            vars_loaded.active_environment = prev_active;
        }
        variables::install(cx, Some(vars_loaded), persist_vars);
    } else if !has_vars_err {
        variables::install(cx, None, persist_vars);
    }

    let has_cols_err = layout_opt.as_ref().is_some_and(|l| {
        let cols_p = l.collections_path();
        let folders_dir = l.folders_dir();
        loaded
            .errors
            .iter()
            .any(|e| e.path == cols_p || e.path.starts_with(&folders_dir))
    });
    let persist_tree = layout_opt
        .as_ref()
        .is_none_or(|l| variables::should_persist(&l.collections_path(), &loaded.errors));
    if let Some(tree) = loaded.collections.take() {
        collections::install(cx, Some(tree), persist_tree);
    } else if !has_cols_err {
        collections::install(cx, None, persist_tree);
    }
    ws.refresh_shared_from_disk(loaded.requests, window, cx);
    if cx.has_global::<WorkspacesHandle>() {
        cx.global_mut::<WorkspacesHandle>().external_change_pending = false;
    }
}

fn passphrase_account(local_state_id: Ulid) -> String {
    format!("ws-passphrase-{local_state_id}")
}

fn load_workspace_passphrase_silent(
    keystore: &OsKeyStore,
    local_state_id: Ulid,
) -> Result<Option<String>, CryptoError> {
    match keystore.get_secret_silent(&passphrase_account(local_state_id))? {
        Some(bytes) => Ok(String::from_utf8(bytes.to_vec()).ok()),
        None => Ok(None),
    }
}

fn load_workspace_passphrase(
    keystore: &OsKeyStore,
    local_state_id: Ulid,
) -> Result<Option<String>, CryptoError> {
    match keystore.get_secret(&passphrase_account(local_state_id))? {
        Some(bytes) => Ok(String::from_utf8(bytes.to_vec()).ok()),
        None => Ok(None),
    }
}

fn load_team_secrets_silent(
    layout: &Layout,
    meta: Option<&WorkspaceMeta>,
    local_state_id: Ulid,
    keystore: &OsKeyStore,
) -> (TeamSecrets, VaultUnlockState) {
    if !layout.secrets_shared_path().is_file() {
        return (TeamSecrets::default(), VaultUnlockState::Empty);
    }
    let mode = meta
        .map(|m| m.security_policy.effective_encryption_mode())
        .unwrap_or(WorkspaceEncryptionMode::PostQuantumTeam);

    if mode == WorkspaceEncryptionMode::Passphrase {
        return match load_workspace_passphrase_silent(keystore, local_state_id) {
            Ok(Some(pass)) => {
                match TeamSecrets::load_passphrase_encrypted(&layout.secrets_shared_path(), &pass) {
                    Ok(secrets) => (secrets, VaultUnlockState::Unlocked),
                    Err(e) => {
                        tracing::debug!(%e, "unable to decrypt passphrase secrets.shared.enc");
                        (TeamSecrets::default(), VaultUnlockState::Locked)
                    }
                }
            }
            _ => (TeamSecrets::default(), VaultUnlockState::Locked),
        };
    }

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
}

fn persist_meta_for_target(
    cx: &mut App,
    target_id: Ulid,
    meta: WorkspaceMeta,
) -> Result<(), WorkspaceError> {
    let (is_active, layout) = {
        let h = cx.global::<WorkspacesHandle>();
        let entry = h
            .registry
            .get(target_id)
            .ok_or(WorkspaceError::NotFound(target_id))?;
        (
            h.registry.active_workspace_id == Some(target_id),
            entry.layout(&h.app_root),
        )
    };
    let verification = meta.verify_policy();
    if is_active {
        suppress_watcher(cx);
        if let Some(st) = store::store(cx) {
            st.write_workspace_meta(meta.clone());
        } else {
            let bytes = encode(&meta)?;
            if layout.is_external() {
                write_atomic_user(&layout.workspace_meta_path(), &bytes)?;
            } else {
                write_atomic(&layout.workspace_meta_path(), &bytes)?;
            }
        }
        let h = cx.global_mut::<WorkspacesHandle>();
        h.active_meta = Some(meta);
        h.policy_verification = verification;
    } else {
        let bytes = encode(&meta)?;
        if layout.is_external() {
            write_atomic_user(&layout.workspace_meta_path(), &bytes)?;
        } else {
            write_atomic(&layout.workspace_meta_path(), &bytes)?;
        }
    }
    cx.refresh_windows();
    Ok(())
}

fn load_target_meta(
    h: &WorkspacesHandle,
    target_id: Ulid,
) -> Result<(WorkspaceEntry, Layout, Option<WorkspaceMeta>), WorkspaceError> {
    let entry = h
        .registry
        .get(target_id)
        .cloned()
        .ok_or(WorkspaceError::NotFound(target_id))?;
    let layout = entry.layout(&h.app_root);
    let meta = if h.registry.active_workspace_id == Some(target_id) && h.active_meta.is_some() {
        h.active_meta.clone()
    } else {
        std::fs::read(layout.workspace_meta_path())
            .ok()
            .and_then(|bytes| decode::<WorkspaceMeta>(&bytes).ok())
    };
    Ok((entry, layout, meta))
}

fn sync_cred_account(local_state_id: Ulid) -> String {
    format!("sync-cred-{local_state_id}")
}

/// Complete detail view snapshot for ANY registered workspace (active or inactive).
#[derive(Debug, Clone)]
pub struct WorkspaceDetailInfo {
    pub snapshot: WorkspaceEntrySnapshot,
    pub is_active: bool,
    pub has_saved_sync_creds: bool,
    pub has_saved_passphrase: bool,
    pub last_sync_ms: Option<i64>,
    pub local_vault_state: VaultUnlockState,
    pub team_vault_state: VaultUnlockState,
    pub team_secrets: TeamSecrets,
    pub sync_status: SyncUiStatus,
    pub sync_conflicts: Vec<SyncConflict>,
}

/// Inspects any registered workspace (active or inactive) for the Workspace Details view.
pub fn inspect_entry_detail(cx: &App, target_id: Ulid) -> Option<WorkspaceDetailInfo> {
    let h = handle(cx)?;
    let entry = h.registry.get(target_id)?;
    let is_active = h.registry.active_workspace_id == Some(target_id);
    let mut snapshot = h.manager.load_entry_snapshot(entry, &h.public_identity);
    if is_active {
        if let Some(ref meta) = h.active_meta {
            snapshot.meta = Some(meta.clone());
            snapshot.encryption_mode = meta.security_policy.effective_encryption_mode();
            snapshot.policy_verification = h.policy_verification.clone();
            snapshot.user_role = meta.role_for_identity(&h.public_identity);
        }
        snapshot.overrides = h.overrides.clone();
        snapshot.git_branch = h.git_branch.clone();
    }

    let layout = entry.layout(&h.app_root);
    let has_saved_sync_creds = h
        .keystore
        .get_secret_silent(&sync_cred_account(target_id))
        .ok()
        .flatten()
        .is_some();
    let has_saved_passphrase = load_workspace_passphrase_silent(&h.keystore, target_id)
        .ok()
        .flatten()
        .is_some();
    let last_sync_ms = SyncLedger::load(&layout.local_root().join("sync-state.json"))
        .ok()
        .map(|l| l.last_sync_ms)
        .filter(|&ms| ms > 0);

    let (local_vault_state, team_vault_state, team_secrets) = if is_active {
        (
            h.local_vault_state,
            h.team_vault_state,
            h.team_secrets.clone(),
        )
    } else {
        let local_state = if layout.secrets_local_path().is_file() {
            match h.keystore.get_master_key_silent() {
                Ok(Some(master))
                    if LocalSecrets::load_encrypted(&layout.secrets_local_path(), &master)
                        .is_ok() =>
                {
                    VaultUnlockState::Unlocked
                }
                _ => VaultUnlockState::Locked,
            }
        } else {
            VaultUnlockState::Empty
        };
        let (team, team_state) =
            load_team_secrets_silent(&layout, snapshot.meta.as_ref(), target_id, &h.keystore);
        (local_state, team_state, team)
    };

    let sync_status = h
        .per_workspace_sync_status
        .get(&target_id)
        .cloned()
        .or_else(|| is_active.then(|| h.sync_status.clone()))
        .unwrap_or_default();
    let sync_conflicts = h
        .per_workspace_sync_conflicts
        .get(&target_id)
        .cloned()
        .or_else(|| is_active.then(|| h.sync_conflicts.clone()))
        .unwrap_or_default();

    Some(WorkspaceDetailInfo {
        snapshot,
        is_active,
        has_saved_sync_creds,
        has_saved_passphrase,
        last_sync_ms,
        local_vault_state,
        team_vault_state,
        team_secrets,
        sync_status,
        sync_conflicts,
    })
}

/// Strictly read-only inspection of an existing external directory for the Open Existing wizard.
pub fn inspect_external_directory(
    cx: &App,
    dir: &Path,
) -> Result<WorkspaceInspection, WorkspaceError> {
    let h = handle(cx).ok_or(WorkspaceError::AdminRequired)?;
    h.manager
        .inspect_external_dir(&h.registry, dir, &h.public_identity)
}

/// Captures a cheap clone of workspace manager/registry/identity so directory inspection can run
/// off the UI thread on `background_spawn`.
pub(crate) fn inspect_external_dir_snapshot(
    cx: &App,
) -> Option<(WorkspaceManager, WorkspaceRegistry, PublicIdentity)> {
    let h = handle(cx)?;
    Some((
        h.manager.clone(),
        h.registry.clone(),
        h.public_identity.clone(),
    ))
}

/// Asynchronously probes a remote S3/OSS/WebDAV storage location (read-only `LIST` + optional
/// `GET workspace.meta.json`) to verify credentials, detect E2EE, and preview workspace metadata.
pub fn probe_remote_sync(
    config: SyncConfig,
    creds: SyncCredentials,
    passphrase: Option<String>,
    cx: &mut App,
    on_done: impl FnOnce(Result<RemoteProbeResult, String>, &mut App) + 'static,
) {
    let req_settings = effective_request_settings(cx);
    let ks = handle(cx).map(|h| h.keystore.clone());
    let fut = async move {
        let client =
            getcat_core::sync::build_sync_client(&req_settings).map_err(|e| e.to_string())?;
        let pq_kem = ks
            .as_deref()
            .and_then(|k| load_personal_kem_silent(k).ok().flatten());
        match (config, creds) {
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
                probe_remote_workspace(&backend, pq_kem.as_ref(), passphrase.as_deref())
                    .await
                    .map_err(|e| e.to_string())
            }
            (SyncConfig::WebDav(cfg), SyncCredentials::WebDav { username, password }) => {
                let backend = WebDavBackend::new(client, cfg, username, password)
                    .map_err(|e| e.to_string())?;
                probe_remote_workspace(&backend, pq_kem.as_ref(), passphrase.as_deref())
                    .await
                    .map_err(|e| e.to_string())
            }
            _ => Err("Sync credentials do not match selected backend".into()),
        }
    };

    let task = Tokio::spawn(cx, fut);
    cx.spawn(async move |cx| {
        let res = match task.await {
            Ok(inner) => inner,
            Err(join_err) => Err(join_err.to_string()),
        };
        cx.update(|cx| on_done(res, cx));
    })
    .detach();
}

/// Creates a new workspace (managed or external) with explicit encryption mode, description, color,
/// optional passphrase, and optional initial remote sync configuration.
#[allow(clippy::too_many_arguments)]
pub fn create_workspace_with_options(
    opts: CreateWorkspaceOptions,
    external_dir: Option<&Path>,
    initial_sync: Option<(SyncConfig, SyncCredentials)>,
    switch_after: bool,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WorkspaceEntry, WorkspaceError> {
    let (manager, mut reg, ks) = {
        let h = cx.global::<WorkspacesHandle>();
        (h.manager.clone(), h.registry.clone(), h.keystore.clone())
    };

    let (admin_sig, kem) = match opts.encryption_mode {
        WorkspaceEncryptionMode::PostQuantumTeam => {
            // Post-quantum team mode requires signing & KEM identity; create or load now.
            let sig = ensure_personal_admin_sig(&ks)?;
            let kem = ensure_personal_kem(&ks)?;
            record_public_identity(cx, Some(&kem), Some(&sig));
            (Some(sig), Some(kem))
        }
        WorkspaceEncryptionMode::Passphrase
        | WorkspaceEncryptionMode::LocalOnly
        | WorkspaceEncryptionMode::Plaintext => {
            // Keep non-PQ workspaces purely LocalOwner unless upgraded later in Security settings.
            (None, None)
        }
    };

    let (mut entry, _meta) = match external_dir {
        Some(dir) => manager.create_external_with_options(
            &mut reg,
            dir,
            &opts,
            admin_sig.as_ref(),
            kem.as_ref(),
        )?,
        None => manager.create_managed_with_options(
            &mut reg,
            &opts,
            admin_sig.as_ref(),
            kem.as_ref(),
        )?,
    };

    if opts.encryption_mode == WorkspaceEncryptionMode::Passphrase
        && let Some(ref pass) = opts.passphrase
        && !pass.is_empty()
    {
        ks.set_secret(&passphrase_account(entry.local_state_id), pass.as_bytes())?;
    }

    if let Some((sync_cfg, sync_creds)) = initial_sync {
        if let Some(slot) = reg.get_mut(entry.local_state_id) {
            slot.sync = WorkspaceSyncConfig::Remote(sync_cfg.clone());
            entry = slot.clone();
        }
        manager.save_registry(&reg)?;
        let cred_bytes = serde_json::to_vec(&sync_creds)
            .map_err(|e| WorkspaceError::Crypto(CryptoError::Json(e)))?;
        ks.set_secret(&sync_cred_account(entry.local_state_id), &cred_bytes)?;
    }

    let target_id = entry.local_state_id;
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        let prev = h.registry.active_workspace_id;
        h.registry = reg;
        h.registry.active_workspace_id = prev;
    }
    if switch_after {
        switch_to(target_id, workspace.clone(), window, cx);
    } else {
        cx.refresh_windows();
    }
    if entry.has_remote_sync() {
        trigger_workspace_remote_sync(target_id, workspace, window, cx);
    }
    Ok(entry)
}

/// Opens an existing external workspace directory using inspected options and optional passphrase.
pub fn open_external_with_options(
    opts: OpenExternalOptions,
    passphrase: Option<String>,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WorkspaceEntry, WorkspaceError> {
    let (manager, mut reg, ks, pub_id) = {
        let h = cx.global::<WorkspacesHandle>();
        (
            h.manager.clone(),
            h.registry.clone(),
            h.keystore.clone(),
            h.public_identity.clone(),
        )
    };
    if let Some(ref pass) = passphrase
        && !pass.is_empty()
        && let Ok(insp) = manager.inspect_external_dir(&reg, &opts.dir, &pub_id)
        && let getcat_core::workspace::InspectedDirKind::Workspace(ref meta) = insp.kind
        && meta.security_policy.effective_encryption_mode() == WorkspaceEncryptionMode::Passphrase
        && !meta.verify_passphrase(pass)
    {
        return Err(WorkspaceError::InvalidPassphrase);
    }

    let entry = manager.open_external_with_options(&mut reg, &opts)?;
    if let Some(ref pass) = passphrase
        && !pass.is_empty()
    {
        ks.set_secret(&passphrase_account(entry.local_state_id), pass.as_bytes())?;
    }

    let target_id = entry.local_state_id;
    let prev = cx.global::<WorkspacesHandle>().registry.active_workspace_id;
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        h.registry = reg;
        if prev != Some(target_id) {
            h.registry.active_workspace_id = prev;
        }
    }
    if prev != Some(target_id) {
        switch_to(target_id, workspace, window, cx);
    } else {
        cx.refresh_windows();
    }
    Ok(entry)
}

/// Joins an existing remote OSS/S3/WebDAV workspace, saves credentials, switches to it, and
/// immediately initiates a pull sync.
#[allow(clippy::too_many_arguments)]
pub fn open_remote_workspace(
    name: &str,
    color: Option<String>,
    external_dir: Option<&Path>,
    sync_config: SyncConfig,
    creds: SyncCredentials,
    remote_meta: Option<&WorkspaceMeta>,
    passphrase: Option<String>,
    read_only: bool,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WorkspaceEntry, WorkspaceError> {
    if let Some(meta) = remote_meta
        && meta.security_policy.effective_encryption_mode() == WorkspaceEncryptionMode::Passphrase
        && let Some(ref pass) = passphrase
        && !pass.is_empty()
        && !meta.verify_passphrase(pass)
    {
        return Err(WorkspaceError::InvalidPassphrase);
    }
    let (manager, mut reg, ks) = {
        let h = cx.global::<WorkspacesHandle>();
        (h.manager.clone(), h.registry.clone(), h.keystore.clone())
    };
    let entry = manager.register_remote_workspace(
        &mut reg,
        name,
        color,
        external_dir,
        sync_config,
        remote_meta,
        read_only,
    )?;
    let cred_bytes =
        serde_json::to_vec(&creds).map_err(|e| WorkspaceError::Crypto(CryptoError::Json(e)))?;
    ks.set_secret(&sync_cred_account(entry.local_state_id), &cred_bytes)?;
    if let Some(ref pass) = passphrase
        && !pass.is_empty()
    {
        ks.set_secret(&passphrase_account(entry.local_state_id), pass.as_bytes())?;
    }

    let target_id = entry.local_state_id;
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        let prev = h.registry.active_workspace_id;
        h.registry = reg;
        h.registry.active_workspace_id = prev;
    }
    switch_to(target_id, workspace.clone(), window, cx);
    trigger_workspace_remote_sync(target_id, workspace, window, cx);
    Ok(entry)
}

/// Updates basic overview metadata (name, description, color) for ANY workspace (active or inactive).
pub fn update_workspace_overview(
    target_id: Ulid,
    name: &str,
    description: &str,
    color: Option<String>,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(WorkspaceError::EmptyName);
    }
    let (entry, _layout, existing_meta) = {
        let h = cx.global_mut::<WorkspacesHandle>();
        let slot = h
            .registry
            .get_mut(target_id)
            .ok_or(WorkspaceError::NotFound(target_id))?;
        slot.name = trimmed.to_string();
        if color.is_some() {
            slot.color = color;
        }
        h.manager.save_registry(&h.registry)?;
        load_target_meta(h, target_id)?
    };
    if !entry.read_only
        && let Some(mut meta) = existing_meta
    {
        meta.name = trimmed.to_string();
        meta.description = description.trim().to_string();
        persist_meta_for_target(cx, target_id, meta)?;
    } else {
        cx.refresh_windows();
    }
    Ok(())
}

/// Moves any workspace's shared files to an external folder (active or inactive).
#[allow(dead_code)]
pub fn move_workspace_to_external(
    target_id: Ulid,
    target_dir: &Path,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WorkspaceEntry, WorkspaceError> {
    let was_active =
        cx.global::<WorkspacesHandle>().registry.active_workspace_id == Some(target_id);
    if was_active {
        store::flush_on_exit(&workspace, cx);
    }
    let (manager, mut reg) = {
        let h = cx.global::<WorkspacesHandle>();
        (h.manager.clone(), h.registry.clone())
    };
    let updated = manager.move_shared_to_external(&mut reg, target_id, target_dir)?;
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        h.registry = reg;
        if was_active {
            h.registry.active_workspace_id = None;
        }
    }
    if was_active {
        switch_to(updated.local_state_id, workspace, window, cx);
    } else {
        cx.refresh_windows();
    }
    Ok(updated)
}

/// Ensures `.gitignore` is populated for an external Git workspace (active or inactive).
pub fn ensure_workspace_gitignore(target_id: Ulid, cx: &mut App) -> Result<(), WorkspaceError> {
    let shared_root = {
        let h = cx.global::<WorkspacesHandle>();
        let entry = h
            .registry
            .get(target_id)
            .ok_or(WorkspaceError::NotFound(target_id))?;
        entry.shared_root(&h.app_root)
    };
    git::ensure_gitignore(&shared_root)?;
    cx.refresh_windows();
    Ok(())
}

/// Switches a workspace's encryption mode (works for active and inactive workspaces).
pub fn set_workspace_encryption_mode(
    target_id: Ulid,
    mode: WorkspaceEncryptionMode,
    passphrase: Option<String>,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let (entry, layout, existing_meta, ks, is_active, current_team_secrets) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, layout, meta) = load_target_meta(h, target_id)?;
        let is_active = h.registry.active_workspace_id == Some(target_id);
        let team = if is_active {
            h.team_secrets.clone()
        } else {
            load_team_secrets_silent(&layout, meta.as_ref(), target_id, &h.keystore).0
        };
        (entry, layout, meta, h.keystore.clone(), is_active, team)
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }

    let needs_sig = mode == WorkspaceEncryptionMode::PostQuantumTeam
        || existing_meta
            .as_ref()
            .is_some_and(|m| !m.security_policy.admins.is_empty());

    let admin_sig = if needs_sig {
        Some(ensure_personal_admin_sig(&ks)?)
    } else {
        load_personal_admin_sig_silent(&ks).ok().flatten()
    };
    let mut created_kem: Option<HybridKemKeyPair> = None;

    let mut meta = match existing_meta {
        Some(mut m) => {
            if mode == WorkspaceEncryptionMode::PostQuantumTeam
                && m.security_policy.admins.is_empty()
                && let Some(ref sig) = admin_sig
            {
                let kem = ensure_personal_kem(&ks)?;
                let mut signed = WorkspaceMeta::new_signed(&m.name, "admin", sig, &kem)?;
                signed.id = m.id;
                signed.description = m.description;
                signed.default_request = m.default_request;
                signed.sign_policy(signed.security_policy.admins[0].id, sig)?;
                created_kem = Some(kem);
                m = signed;
            } else if mode == WorkspaceEncryptionMode::PostQuantumTeam
                && m.security_policy.recipients.is_empty()
                && let Some(ref sig) = admin_sig
            {
                let kem = ensure_personal_kem(&ks)?;
                let _ = m.add_recipient("admin", &kem.public_key_b64(), RecipientRole::Member, sig);
                created_kem = Some(kem);
            }
            m
        }
        None => {
            if let Some(ref sig) = admin_sig {
                let kem = ensure_personal_kem(&ks)?;
                let mut m = WorkspaceMeta::new_signed(&entry.name, "admin", sig, &kem)?;
                m.id = entry.workspace_id;
                m.sign_policy(m.security_policy.admins[0].id, sig)?;
                created_kem = Some(kem);
                m
            } else {
                WorkspaceMeta::new_unsigned(entry.workspace_id, &entry.name)
            }
        }
    };

    if created_kem.is_some() || admin_sig.is_some() {
        record_public_identity(cx, created_kem.as_ref(), admin_sig.as_ref());
    }

    let pass_ref = passphrase.as_deref().filter(|p| !p.is_empty());
    meta.set_encryption_mode(mode, pass_ref, admin_sig.as_ref())?;

    if mode == WorkspaceEncryptionMode::Passphrase
        && let Some(pass) = pass_ref
    {
        ks.set_secret(&passphrase_account(target_id), pass.as_bytes())?;
        if !current_team_secrets.is_empty() {
            current_team_secrets.save_passphrase_encrypted(
                &layout.secrets_shared_path(),
                meta.id,
                pass,
                layout.is_external(),
            )?;
        }
    } else if mode == WorkspaceEncryptionMode::PostQuantumTeam && !current_team_secrets.is_empty() {
        let recipients = meta.decoded_recipients()?;
        if !recipients.is_empty() {
            current_team_secrets.save_encrypted(
                &layout.secrets_shared_path(),
                meta.id,
                &recipients,
                layout.is_external(),
            )?;
        }
    }

    if is_active && mode == WorkspaceEncryptionMode::Passphrase && pass_ref.is_some() {
        cx.global_mut::<WorkspacesHandle>().team_vault_state =
            if layout.secrets_shared_path().is_file() {
                VaultUnlockState::Unlocked
            } else {
                VaultUnlockState::Empty
            };
    }

    persist_meta_for_target(cx, target_id, meta)
}

/// Verifies and saves a passphrase for a passphrase-encrypted workspace, unlocking its team secrets.
pub fn unlock_workspace_passphrase(
    target_id: Ulid,
    passphrase: &str,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    if passphrase.is_empty() {
        return Err(WorkspaceError::PassphraseRequired);
    }
    let (_entry, layout, meta, ks, is_active) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, layout, meta) = load_target_meta(h, target_id)?;
        (
            entry,
            layout,
            meta,
            h.keystore.clone(),
            h.registry.active_workspace_id == Some(target_id),
        )
    };
    if let Some(ref m) = meta
        && !m.verify_passphrase(passphrase)
    {
        return Err(WorkspaceError::InvalidPassphrase);
    }
    let unlocked_team = if layout.secrets_shared_path().is_file() {
        Some(TeamSecrets::load_passphrase_encrypted(
            &layout.secrets_shared_path(),
            passphrase,
        )?)
    } else {
        None
    };
    ks.set_secret(&passphrase_account(target_id), passphrase.as_bytes())?;
    if is_active && let Some(team) = unlocked_team {
        let h = cx.global_mut::<WorkspacesHandle>();
        h.team_secrets = team;
        h.team_vault_state = VaultUnlockState::Unlocked;
    }
    cx.refresh_windows();
    Ok(())
}

/// Adds another admin (`ML-DSA-65` verify key) to any workspace (active or inactive).
pub fn add_workspace_admin(
    target_id: Ulid,
    label: &str,
    verify_key_b64: &str,
    cx: &mut App,
) -> Result<Ulid, WorkspaceError> {
    let (entry, _layout, existing_meta, ks) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, layout, meta) = load_target_meta(h, target_id)?;
        (entry, layout, meta, h.keystore.clone())
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    let admin_sig = ensure_personal_admin_sig(&ks)?;
    let mut created_kem: Option<HybridKemKeyPair> = None;
    let mut meta = match existing_meta {
        Some(m) if !m.security_policy.admins.is_empty() => m,
        Some(m) => {
            let kem = ensure_personal_kem(&ks)?;
            let mut signed = WorkspaceMeta::new_signed(&m.name, "admin", &admin_sig, &kem)?;
            signed.id = m.id;
            signed.description = m.description;
            signed.default_request = m.default_request;
            signed.sign_policy(signed.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            signed
        }
        None => {
            let kem = ensure_personal_kem(&ks)?;
            let mut m = WorkspaceMeta::new_signed(&entry.name, "admin", &admin_sig, &kem)?;
            m.id = entry.workspace_id;
            m.sign_policy(m.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            m
        }
    };
    record_public_identity(cx, created_kem.as_ref(), Some(&admin_sig));
    let id = meta.add_admin(label, verify_key_b64, &admin_sig)?;
    persist_meta_for_target(cx, target_id, meta)?;
    Ok(id)
}

/// Removes an admin from any workspace (refuses removing the last admin).
pub fn remove_workspace_admin(
    target_id: Ulid,
    admin_id: Ulid,
    cx: &mut App,
) -> Result<bool, WorkspaceError> {
    let (entry, _layout, meta, ks) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, layout, meta) = load_target_meta(h, target_id)?;
        (
            entry,
            layout,
            meta.ok_or(WorkspaceError::AdminRequired)?,
            h.keystore.clone(),
        )
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    let admin_sig = ensure_personal_admin_sig(&ks)?;
    record_public_identity(cx, None, Some(&admin_sig));
    let mut meta = meta;
    let removed = meta.remove_admin(admin_id, &admin_sig)?;
    if removed {
        persist_meta_for_target(cx, target_id, meta)?;
    }
    Ok(removed)
}

/// Adds a teammate or CI recipient to any workspace (active or inactive) and re-encrypts `secrets.shared.enc`.
pub fn add_workspace_recipient(
    target_id: Ulid,
    label: &str,
    kem_public_key_b64: &str,
    role: RecipientRole,
    cx: &mut App,
) -> Result<Ulid, WorkspaceError> {
    let (entry, layout, existing_meta, ks, team_secrets) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, layout, meta) = load_target_meta(h, target_id)?;
        let is_active = h.registry.active_workspace_id == Some(target_id);
        let team = if is_active {
            h.team_secrets.clone()
        } else {
            load_team_secrets_silent(&layout, meta.as_ref(), target_id, &h.keystore).0
        };
        (entry, layout, meta, h.keystore.clone(), team)
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    let admin_sig = ensure_personal_admin_sig(&ks)?;
    let mut created_kem: Option<HybridKemKeyPair> = None;
    let mut meta = match existing_meta {
        Some(m) if !m.security_policy.admins.is_empty() => m,
        Some(m) => {
            let kem = ensure_personal_kem(&ks)?;
            let mut signed = WorkspaceMeta::new_signed(&m.name, "admin", &admin_sig, &kem)?;
            signed.id = m.id;
            signed.description = m.description;
            signed.default_request = m.default_request;
            signed.sign_policy(signed.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            signed
        }
        None => {
            let kem = ensure_personal_kem(&ks)?;
            let mut m = WorkspaceMeta::new_signed(&entry.name, "admin", &admin_sig, &kem)?;
            m.id = entry.workspace_id;
            m.sign_policy(m.security_policy.admins[0].id, &admin_sig)?;
            created_kem = Some(kem);
            m
        }
    };
    record_public_identity(cx, created_kem.as_ref(), Some(&admin_sig));
    let id = meta.add_recipient(label, kem_public_key_b64, role, &admin_sig)?;
    if !team_secrets.is_empty()
        && meta.security_policy.effective_encryption_mode()
            == WorkspaceEncryptionMode::PostQuantumTeam
    {
        let recipients = meta.decoded_recipients()?;
        team_secrets.save_encrypted(
            &layout.secrets_shared_path(),
            meta.id,
            &recipients,
            layout.is_external(),
        )?;
    }
    persist_meta_for_target(cx, target_id, meta)?;
    Ok(id)
}

/// Removes a recipient from any workspace (active or inactive) and re-encrypts `secrets.shared.enc`.
pub fn remove_workspace_recipient(
    target_id: Ulid,
    recipient_id: Ulid,
    cx: &mut App,
) -> Result<bool, WorkspaceError> {
    let (entry, layout, mut meta, ks, team_secrets) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, layout, meta) = load_target_meta(h, target_id)?;
        let is_active = h.registry.active_workspace_id == Some(target_id);
        let team = if is_active {
            h.team_secrets.clone()
        } else {
            load_team_secrets_silent(&layout, meta.as_ref(), target_id, &h.keystore).0
        };
        (
            entry,
            layout,
            meta.ok_or(WorkspaceError::AdminRequired)?,
            h.keystore.clone(),
            team,
        )
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    let admin_sig = ensure_personal_admin_sig(&ks)?;
    record_public_identity(cx, None, Some(&admin_sig));
    let removed = meta.remove_recipient(recipient_id, &admin_sig)?;
    if removed
        && !team_secrets.is_empty()
        && meta.security_policy.effective_encryption_mode()
            == WorkspaceEncryptionMode::PostQuantumTeam
    {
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
    persist_meta_for_target(cx, target_id, meta)?;
    Ok(removed)
}

/// Upserts a team shared secret for any workspace (supports both PQ multi-recipient and Passphrase modes).
pub fn upsert_workspace_team_secret(
    target_id: Ulid,
    env_id: Option<Ulid>,
    secret_entry: TeamSecretEntry,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let (entry, layout, meta, ks, is_active, mut team) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, layout, meta) = load_target_meta(h, target_id)?;
        let is_active = h.registry.active_workspace_id == Some(target_id);
        let team = if is_active {
            h.team_secrets.clone()
        } else {
            load_team_secrets_silent(&layout, meta.as_ref(), target_id, &h.keystore).0
        };
        (
            entry,
            layout,
            meta.ok_or(WorkspaceError::AdminRequired)?,
            h.keystore.clone(),
            is_active,
            team,
        )
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    let list = match env_id {
        Some(eid) => team.environments.entry(eid).or_default(),
        None => &mut team.globals,
    };
    if let Some(existing) = list.iter_mut().find(|e| e.key == secret_entry.key) {
        *existing = secret_entry;
    } else {
        list.push(secret_entry);
    }
    save_team_secrets_for_mode(&team, &layout, &meta, target_id, &ks, is_active, cx)?;
    if is_active {
        let h = cx.global_mut::<WorkspacesHandle>();
        h.team_secrets = team;
        h.team_vault_state = VaultUnlockState::Unlocked;
    }
    cx.refresh_windows();
    Ok(())
}

/// Deletes a team shared secret from any workspace (active or inactive).
pub fn remove_workspace_team_secret(
    target_id: Ulid,
    env_id: Option<Ulid>,
    key: &str,
    cx: &mut App,
) -> Result<bool, WorkspaceError> {
    let (entry, layout, meta, ks, is_active, mut team) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, layout, meta) = load_target_meta(h, target_id)?;
        let is_active = h.registry.active_workspace_id == Some(target_id);
        let team = if is_active {
            h.team_secrets.clone()
        } else {
            load_team_secrets_silent(&layout, meta.as_ref(), target_id, &h.keystore).0
        };
        (
            entry,
            layout,
            meta.ok_or(WorkspaceError::AdminRequired)?,
            h.keystore.clone(),
            is_active,
            team,
        )
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    if !team.remove(env_id, key) {
        return Ok(false);
    }
    save_team_secrets_for_mode(&team, &layout, &meta, target_id, &ks, is_active, cx)?;
    if is_active {
        cx.global_mut::<WorkspacesHandle>().team_secrets = team;
    }
    cx.refresh_windows();
    Ok(true)
}

fn save_team_secrets_for_mode(
    team: &TeamSecrets,
    layout: &Layout,
    meta: &WorkspaceMeta,
    target_id: Ulid,
    ks: &OsKeyStore,
    is_active: bool,
    cx: &App,
) -> Result<(), WorkspaceError> {
    if is_active {
        suppress_watcher(cx);
    }
    match meta.security_policy.effective_encryption_mode() {
        WorkspaceEncryptionMode::Passphrase => {
            let pass = load_workspace_passphrase(ks, target_id)?
                .filter(|p| !p.is_empty())
                .ok_or(WorkspaceError::PassphraseRequired)?;
            team.save_passphrase_encrypted(
                &layout.secrets_shared_path(),
                meta.id,
                &pass,
                layout.is_external(),
            )?;
        }
        _ => {
            let recipients = meta.decoded_recipients()?;
            team.save_encrypted(
                &layout.secrets_shared_path(),
                meta.id,
                &recipients,
                layout.is_external(),
            )?;
        }
    }
    Ok(())
}

/// Updates shared default request settings inside `workspace.meta.json` for ANY workspace.
#[cfg(test)]
pub fn update_workspace_shared_defaults(
    target_id: Ulid,
    defaults: getcat_core::workspace::WorkspaceRequestDefaults,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let (entry, existing_meta, is_active) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, _layout, meta) = load_target_meta(h, target_id)?;
        (
            entry,
            meta,
            h.registry.active_workspace_id == Some(target_id),
        )
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    let mut meta = existing_meta
        .unwrap_or_else(|| WorkspaceMeta::new_unsigned(entry.workspace_id, &entry.name));
    meta.default_request = defaults;
    persist_meta_for_target(cx, target_id, meta)?;
    if is_active {
        let effective = effective_request_settings(cx);
        bridge::rebuild_client(cx, &effective);
    }
    Ok(())
}

/// Mutates shared default request settings inside `workspace.meta.json` for ANY workspace
/// (active or inactive), preserving untouched fields such as shared headers.
pub fn mutate_workspace_shared_defaults(
    target_id: Ulid,
    f: impl FnOnce(&mut getcat_core::workspace::WorkspaceRequestDefaults),
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let (entry, existing_meta, is_active) = {
        let h = cx.global::<WorkspacesHandle>();
        let (entry, _layout, meta) = load_target_meta(h, target_id)?;
        (
            entry,
            meta,
            h.registry.active_workspace_id == Some(target_id),
        )
    };
    if entry.read_only {
        return Err(WorkspaceError::AdminRequired);
    }
    let mut meta = existing_meta
        .unwrap_or_else(|| WorkspaceMeta::new_unsigned(entry.workspace_id, &entry.name));
    f(&mut meta.default_request);
    persist_meta_for_target(cx, target_id, meta)?;
    if is_active {
        let effective = effective_request_settings(cx);
        bridge::rebuild_client(cx, &effective);
    }
    Ok(())
}

/// Updates only the network timeout/redirect fields of `workspace.meta.json`'s `default_request`,
/// preserving existing shared global `headers`.
#[allow(dead_code)]
pub fn update_workspace_shared_network_defaults(
    target_id: Ulid,
    timeout_secs: Option<u64>,
    follow_redirects: Option<bool>,
    max_redirects: Option<u32>,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    mutate_workspace_shared_defaults(
        target_id,
        |d| {
            d.timeout_secs = timeout_secs;
            d.follow_redirects = follow_redirects;
            d.max_redirects = max_redirects;
        },
        cx,
    )
}

/// Updates machine-local per-workspace network/TLS overrides for ANY workspace (active or inactive).
pub fn update_workspace_overrides(
    target_id: Ulid,
    f: impl FnOnce(&mut WorkspaceOverrides),
    cx: &mut App,
) {
    if !cx.has_global::<WorkspacesHandle>() {
        return;
    }
    let (is_active, layout, mut overrides) = {
        let h = cx.global::<WorkspacesHandle>();
        let Some(entry) = h.registry.get(target_id) else {
            return;
        };
        let is_active = h.registry.active_workspace_id == Some(target_id);
        let layout = entry.layout(&h.app_root);
        let current = if is_active {
            h.overrides.clone()
        } else {
            std::fs::read(layout.workspace_overrides_path())
                .ok()
                .and_then(|bytes| decode::<WorkspaceOverrides>(&bytes).ok())
                .unwrap_or_default()
        };
        (is_active, layout, current)
    };
    f(&mut overrides);
    if is_active {
        cx.global_mut::<WorkspacesHandle>().overrides = overrides.clone();
        if let Some(st) = store::store(cx) {
            st.write_workspace_overrides(overrides);
        }
        let effective = effective_request_settings(cx);
        bridge::rebuild_client(cx, &effective);
    } else if let Ok(bytes) = encode(&overrides) {
        let _ = write_atomic(&layout.workspace_overrides_path(), &bytes);
    }
    cx.refresh_windows();
}

/// Saves BYOS sync configuration for ANY workspace. When `creds` is `None`, preserves existing
/// credentials stored in the keystore.
pub fn configure_workspace_remote_sync(
    target_id: Ulid,
    config: SyncConfig,
    creds: Option<SyncCredentials>,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let ks = {
        let h = cx.global_mut::<WorkspacesHandle>();
        let slot = h
            .registry
            .get_mut(target_id)
            .ok_or(WorkspaceError::NotFound(target_id))?;
        slot.sync = WorkspaceSyncConfig::Remote(config);
        h.manager.save_registry(&h.registry)?;
        h.keystore.clone()
    };
    if let Some(creds) = creds {
        let cred_bytes =
            serde_json::to_vec(&creds).map_err(|e| WorkspaceError::Crypto(CryptoError::Json(e)))?;
        ks.set_secret(&sync_cred_account(target_id), &cred_bytes)?;
    }
    cx.refresh_windows();
    Ok(())
}

/// Disconnects remote sync from a workspace without deleting any local or remote files.
pub fn disconnect_workspace_remote_sync(
    target_id: Ulid,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let (layout, ks, is_active) = {
        let h = cx.global_mut::<WorkspacesHandle>();
        let is_active = h.registry.active_workspace_id == Some(target_id);
        let entry = h
            .registry
            .get_mut(target_id)
            .ok_or(WorkspaceError::NotFound(target_id))?;
        let layout = entry.layout(&h.app_root);
        entry.sync = if entry.is_external() && git::detect_git_root(layout.shared_root()).is_some()
        {
            WorkspaceSyncConfig::GitWatch
        } else {
            WorkspaceSyncConfig::None
        };
        h.manager.save_registry(&h.registry)?;
        h.per_workspace_sync_status.remove(&target_id);
        h.per_workspace_sync_conflicts.remove(&target_id);
        if is_active {
            h.sync_status = SyncUiStatus::Idle;
            h.sync_conflicts.clear();
        }
        (layout, h.keystore.clone(), is_active)
    };
    let _ = ks.delete_secret(&sync_cred_account(target_id));
    let _ = std::fs::remove_file(layout.local_root().join("sync-state.json"));
    let _ = is_active;
    cx.refresh_windows();
    Ok(())
}

/// Saves BYOS sync configuration (sanitized) into `workspaces.json` and credentials into OS keystore.
#[allow(dead_code)]
pub fn configure_remote_sync(
    config: SyncConfig,
    creds: SyncCredentials,
    cx: &mut App,
) -> Result<(), WorkspaceError> {
    let id = active_entry(cx)
        .map(|e| e.local_state_id)
        .ok_or(WorkspaceError::AdminRequired)?;
    configure_workspace_remote_sync(id, config, Some(creds), cx)
}

/// Exports a credential-free connection template JSON string for ANY workspace.
pub fn export_workspace_sync_template(target_id: Ulid, cx: &App) -> Option<String> {
    let entry = handle(cx)?.registry.get(target_id)?;
    let WorkspaceSyncConfig::Remote(ref config) = entry.sync else {
        return None;
    };
    SyncConnectionTemplate::new(&entry.name, config.clone())
        .to_json_pretty()
        .ok()
}

/// Exports a credential-free connection template JSON string for sharing with teammates.
#[allow(dead_code)]
pub fn export_sync_template(cx: &App) -> Option<String> {
    let id = active_entry(cx)?.local_state_id;
    export_workspace_sync_template(id, cx)
}

enum OwnedE2ee {
    Pq {
        workspace_id: Ulid,
        recipients: Vec<(Ulid, Vec<u8>)>,
        identity: HybridKemKeyPair,
    },
    Passphrase {
        workspace_id: Ulid,
        passphrase: String,
    },
}

impl OwnedE2ee {
    fn as_ctx(&self) -> SyncE2eeContext<'_> {
        match self {
            OwnedE2ee::Pq {
                workspace_id,
                recipients,
                identity,
            } => SyncE2eeContext::Pq {
                workspace_id: *workspace_id,
                recipients,
                identity,
                recipient_id: None,
            },
            OwnedE2ee::Passphrase {
                workspace_id,
                passphrase,
            } => SyncE2eeContext::Passphrase {
                workspace_id: *workspace_id,
                passphrase,
            },
        }
    }
}

fn build_owned_e2ee(
    e2ee_enabled: bool,
    meta: Option<WorkspaceMeta>,
    ks: &OsKeyStore,
    target_id: Ulid,
) -> Result<Option<OwnedE2ee>, String> {
    if !e2ee_enabled {
        return Ok(None);
    }
    let m = meta.ok_or_else(|| "E2EE sync requires workspace.meta.json".to_string())?;
    match m.security_policy.effective_encryption_mode() {
        WorkspaceEncryptionMode::Passphrase => {
            let passphrase = load_workspace_passphrase(ks, target_id)
                .map_err(|e| e.to_string())?
                .filter(|p| !p.is_empty())
                .ok_or_else(|| "Workspace passphrase is required for E2EE sync".to_string())?;
            Ok(Some(OwnedE2ee::Passphrase {
                workspace_id: m.id,
                passphrase,
            }))
        }
        _ => {
            let recipients = m.decoded_recipients().map_err(|e| e.to_string())?;
            let identity = ensure_personal_kem(ks).map_err(|e| e.to_string())?;
            Ok(Some(OwnedE2ee::Pq {
                workspace_id: m.id,
                recipients,
                identity,
            }))
        }
    }
}

/// Triggers a 3-way BYOS sync (S3 or WebDAV) for the active workspace on the Tokio runtime.
pub fn trigger_remote_sync(workspace: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    if let Some(id) = active_entry(cx).map(|e| e.local_state_id) {
        trigger_workspace_remote_sync(id, workspace, window, cx);
    }
}

/// Triggers a 3-way BYOS sync (S3/OSS or WebDAV) for ANY workspace (active or inactive).
pub fn trigger_workspace_remote_sync(
    target_id: Ulid,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let (entry, sync_cfg, layout, ks, meta, read_only, is_active) = {
        let Some(h) = handle(cx) else {
            return;
        };
        if matches!(
            h.per_workspace_sync_status.get(&target_id),
            Some(SyncUiStatus::Syncing)
        ) {
            return;
        }
        let Ok((entry, layout, meta)) = load_target_meta(h, target_id) else {
            return;
        };
        let WorkspaceSyncConfig::Remote(sync_cfg) = entry.sync.clone() else {
            return;
        };
        let is_active = h.registry.active_workspace_id == Some(target_id);
        let read_only = entry.read_only || sync_cfg.read_only();
        (
            entry,
            sync_cfg,
            layout,
            h.keystore.clone(),
            meta,
            read_only,
            is_active,
        )
    };

    if is_active {
        store::flush_on_exit(&workspace, cx);
    }

    let req_settings = effective_request_settings(cx);
    {
        let h = cx.global_mut::<WorkspacesHandle>();
        h.per_workspace_sync_status
            .insert(target_id, SyncUiStatus::Syncing);
        if is_active {
            h.sync_status = SyncUiStatus::Syncing;
        }
    }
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
        let e2ee_holder = build_owned_e2ee(sync_cfg.e2ee(), meta, &ks, target_id)?;

        let opts = SyncRunOptions {
            shared_root: layout.shared_root(),
            local_root: layout.local_root(),
            external_perms: layout.is_external(),
            read_only,
            e2ee: e2ee_holder.as_ref().map(OwnedE2ee::as_ctx),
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
            let still_active = cx
                .try_global::<WorkspacesHandle>()
                .is_some_and(|h| h.registry.active_workspace_id == Some(target_id));
            match outcome {
                Ok(Ok((report, reloaded))) => {
                    {
                        let h = cx.global_mut::<WorkspacesHandle>();
                        h.per_workspace_sync_conflicts
                            .insert(target_id, report.conflicts.clone());
                        h.per_workspace_sync_status
                            .insert(target_id, SyncUiStatus::Synced(report.clone()));
                        if still_active {
                            h.sync_conflicts = report.conflicts.clone();
                            h.sync_status = SyncUiStatus::Synced(report);
                        }
                    }
                    if still_active && let Some(loaded) = reloaded {
                        if let Some(meta) = loaded.workspace_meta.clone() {
                            let h = cx.global_mut::<WorkspacesHandle>();
                            h.policy_verification = meta.verify_policy();
                            h.active_meta = Some(meta);
                        }
                        let _ = window_handle.update(cx, |_, window, cx| {
                            apply_shared_reload(loaded, workspace.clone(), window, cx);
                        });
                    }
                }
                Ok(Err(msg)) => {
                    let h = cx.global_mut::<WorkspacesHandle>();
                    h.per_workspace_sync_status
                        .insert(target_id, SyncUiStatus::Error(msg.clone()));
                    if still_active {
                        h.sync_status = SyncUiStatus::Error(msg);
                    }
                }
                Err(join_err) => {
                    let msg = join_err.to_string();
                    let h = cx.global_mut::<WorkspacesHandle>();
                    h.per_workspace_sync_status
                        .insert(target_id, SyncUiStatus::Error(msg.clone()));
                    if still_active {
                        h.sync_status = SyncUiStatus::Error(msg);
                    }
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Resolves a single conflict from the last BYOS sync pass for the active workspace.
#[allow(dead_code)]
pub fn resolve_remote_conflict(
    conflict_index: usize,
    resolution: ConflictResolution,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(id) = active_entry(cx).map(|e| e.local_state_id) {
        resolve_workspace_remote_conflict(id, conflict_index, resolution, workspace, window, cx);
    }
}

/// Resolves a single conflict from the last BYOS sync pass for ANY workspace (active or inactive).
pub fn resolve_workspace_remote_conflict(
    target_id: Ulid,
    conflict_index: usize,
    resolution: ConflictResolution,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(h) = handle(cx) else {
        return;
    };
    let is_active = h.registry.active_workspace_id == Some(target_id);
    let conflict = h
        .per_workspace_sync_conflicts
        .get(&target_id)
        .and_then(|v| v.get(conflict_index))
        .or_else(|| {
            is_active
                .then(|| h.sync_conflicts.get(conflict_index))
                .flatten()
        })
        .cloned();
    let Some(conflict) = conflict else {
        return;
    };
    let Ok((entry, layout, meta)) = load_target_meta(h, target_id) else {
        return;
    };
    let WorkspaceSyncConfig::Remote(sync_cfg) = entry.sync.clone() else {
        return;
    };
    let ks = h.keystore.clone();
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
        let e2ee_holder = build_owned_e2ee(sync_cfg.e2ee(), meta, &ks, target_id)?;
        let opts = SyncRunOptions {
            shared_root: layout.shared_root(),
            local_root: layout.local_root(),
            external_perms: layout.is_external(),
            read_only: false,
            e2ee: e2ee_holder.as_ref().map(OwnedE2ee::as_ctx),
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
                let still_active = cx
                    .try_global::<WorkspacesHandle>()
                    .is_some_and(|h| h.registry.active_workspace_id == Some(target_id));
                if cx.has_global::<WorkspacesHandle>() {
                    let h = cx.global_mut::<WorkspacesHandle>();
                    if let Some(list) = h.per_workspace_sync_conflicts.get_mut(&target_id)
                        && conflict_index < list.len()
                    {
                        list.remove(conflict_index);
                    }
                    if still_active && conflict_index < h.sync_conflicts.len() {
                        h.sync_conflicts.remove(conflict_index);
                    }
                }
                if still_active {
                    let _ = window_handle.update(cx, |_, window, cx| {
                        apply_shared_reload(loaded, workspace.clone(), window, cx);
                    });
                }
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

/// Summary captured on a background thread before opening or submitting the Export Archive dialog.
#[derive(Debug, Clone)]
pub struct ExportPreflightInfo {
    pub workspace_name: String,
    pub encryption_mode: WorkspaceEncryptionMode,
    pub request_count: usize,
    pub folder_count: usize,
    pub environment_count: usize,
    pub plaintext_secret_count: usize,
    pub has_shared_secrets: bool,
    pub has_local_secrets: bool,
    pub local_vault_state: VaultUnlockState,
    pub leak_findings: Vec<WorkspaceLeakItem>,
}

/// Captures a read-only export preflight summary (counts, secrets, Leak Guard findings) off the UI thread.
pub fn inspect_workspace_for_export(
    target_id: Ulid,
    workspace: Entity<Workspace>,
    cx: &mut App,
    on_done: impl FnOnce(Result<ExportPreflightInfo, String>, &mut App) + 'static,
) {
    let is_active = handle(cx).is_some_and(|h| h.registry.active_workspace_id == Some(target_id));
    if is_active {
        store::flush_on_exit(&workspace, cx);
    }
    let Some((layout, ws_name, local_vault_state)) = handle(cx).and_then(|h| {
        let entry = h.registry.get(target_id)?;
        let layout = entry.layout(&h.app_root);
        let vault_state = if is_active {
            h.local_vault_state
        } else if layout.secrets_local_path().is_file() {
            VaultUnlockState::Locked
        } else {
            VaultUnlockState::Empty
        };
        Some((layout, entry.name.clone(), vault_state))
    }) else {
        on_done(Err("Workspace not found".into()), cx);
        return;
    };

    cx.spawn(async move |cx| {
        let info = cx
            .background_spawn(async move {
                let snap = NormalizedWorkspaceSnapshot::capture(&layout);
                let (request_count, environment_count, folder_count) = snap.counts();
                let plaintext_secret_count = snap.plaintext_secrets().len();
                let leak_findings = snap.scan_leaks();
                let encryption_mode = snap
                    .meta
                    .as_ref()
                    .map(|m| m.security_policy.effective_encryption_mode())
                    .unwrap_or(WorkspaceEncryptionMode::LocalOnly);
                let workspace_name = snap
                    .meta
                    .as_ref()
                    .map(|m| m.name.clone())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(ws_name);
                let has_local_secrets = layout.secrets_local_path().is_file();
                ExportPreflightInfo {
                    workspace_name,
                    encryption_mode,
                    request_count,
                    folder_count,
                    environment_count,
                    plaintext_secret_count,
                    has_shared_secrets: snap.has_shared_secrets_file,
                    has_local_secrets,
                    local_vault_state,
                    leak_findings,
                }
            })
            .await;
        cx.update(|cx| on_done(Ok(info), cx));
    })
    .detach();
}

/// Exports any workspace (active or inactive) into a `.zip` or `.getcat.enc` archive off the UI thread.
pub fn export_workspace_archive(
    target_id: Ulid,
    opts: WorkspaceArchiveOptions,
    dest_path: PathBuf,
    workspace: Entity<Workspace>,
    cx: &mut App,
    on_done: impl FnOnce(Result<ExportArchiveReport, String>, &mut App) + 'static,
) {
    let is_active = handle(cx).is_some_and(|h| h.registry.active_workspace_id == Some(target_id));
    if is_active {
        store::flush_on_exit(&workspace, cx);
    }
    let Some((layout, ws_id, ws_name, ks, mem_local_secrets)) = handle(cx).and_then(|h| {
        let entry = h.registry.get(target_id)?;
        let mem_local = if is_active && h.local_vault_state == VaultUnlockState::Unlocked {
            Some(h.local_secrets.clone())
        } else {
            None
        };
        Some((
            entry.layout(&h.app_root),
            entry.workspace_id,
            entry.name.clone(),
            h.keystore.clone(),
            mem_local,
        ))
    }) else {
        on_done(Err("Workspace not found".into()), cx);
        return;
    };

    cx.spawn(async move |cx| {
        let outcome = cx
            .background_spawn(async move {
                let loaded_local = if opts.preset == ArchivePreset::FullPersonalBackup
                    && opts.include_local_secrets
                {
                    if let Some(mem) = mem_local_secrets {
                        Some(mem)
                    } else if layout.secrets_local_path().is_file() {
                        let master = ks.get_master_key().map_err(|e| e.to_string())?.ok_or_else(
                            || {
                                "Master key not found in active keystore to decrypt local secrets"
                                    .to_string()
                            },
                        )?;
                        Some(
                            LocalSecrets::load_encrypted(&layout.secrets_local_path(), &master)
                                .map_err(|e| e.to_string())?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                };

                getcat_core::export::archive::export_workspace_archive(
                    &layout,
                    ws_id,
                    &ws_name,
                    &opts,
                    loaded_local.as_ref(),
                    &dest_path,
                )
                .map_err(|e| e.to_string())
            })
            .await;
        cx.update(|cx| on_done(outcome, cx));
    })
    .detach();
}

/// Runs a read-only pre-flight inspection before migrating `target_id` to `target`.
pub fn preflight_workspace_migration(
    target_id: Ulid,
    target: MigrationTarget,
    workspace: Entity<Workspace>,
    cx: &mut App,
    on_done: impl FnOnce(Result<MigrationPreflight, String>, &mut App) + 'static,
) {
    let is_active = handle(cx).is_some_and(|h| h.registry.active_workspace_id == Some(target_id));
    if is_active {
        store::flush_on_exit(&workspace, cx);
    }
    let Some((manager, reg)) = handle(cx).map(|h| (h.manager.clone(), h.registry.clone())) else {
        on_done(Err("Workspace state unavailable".into()), cx);
        return;
    };

    cx.spawn(async move |cx| {
        let outcome = cx
            .background_spawn(async move {
                manager
                    .preflight_migration(&reg, target_id, &target)
                    .map_err(|e| e.to_string())
            })
            .await;
        cx.update(|cx| on_done(outcome, cx));
    })
    .detach();
}

/// Executes a guided transactional workspace migration on a background thread, updates the
/// workspace registry, and hot-switches/reloads when needed.
pub fn migrate_workspace_with_options(
    target_id: Ulid,
    opts: MigrationOptions,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
    on_done: impl FnOnce(Result<MigrationReport, String>, &mut App) + 'static,
) {
    let is_active = handle(cx).is_some_and(|h| h.registry.active_workspace_id == Some(target_id));
    if is_active {
        store::flush_on_exit(&workspace, cx);
        suppress_watcher(cx);
    }
    let Some((manager, mut reg, ks, layout, meta, mem_local, mem_team, prev_active_id)) =
        handle(cx).and_then(|h| {
            let (entry, layout, meta) = load_target_meta(h, target_id).ok()?;
            let _ = entry;
            let mem_local = if is_active && h.local_vault_state == VaultUnlockState::Unlocked {
                Some(h.local_secrets.clone())
            } else {
                None
            };
            let mem_team = if is_active && h.team_vault_state == VaultUnlockState::Unlocked {
                Some(h.team_secrets.clone())
            } else {
                None
            };
            Some((
                h.manager.clone(),
                h.registry.clone(),
                h.keystore.clone(),
                layout,
                meta,
                mem_local,
                mem_team,
                h.registry.active_workspace_id,
            ))
        })
    else {
        on_done(Err("Workspace state unavailable".into()), cx);
        return;
    };

    let mode = opts.mode;
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let outcome = cx
            .background_spawn(async move {
                let existing_local = if let Some(mem) = mem_local {
                    mem
                } else if layout.secrets_local_path().is_file() {
                    let master =
                        ks.get_master_key()
                            .map_err(|e| e.to_string())?
                            .ok_or_else(|| {
                                "Master key not found in active keystore to decrypt local secrets"
                                    .to_string()
                            })?;
                    LocalSecrets::load_encrypted(&layout.secrets_local_path(), &master)
                        .map_err(|e| e.to_string())?
                } else {
                    LocalSecrets::default()
                };

                let existing_team = if let Some(mem) = mem_team {
                    mem
                } else {
                    load_team_secrets_silent(&layout, meta.as_ref(), target_id, &ks).0
                };

                let needs_sig = opts.target_encryption_mode
                    == WorkspaceEncryptionMode::PostQuantumTeam
                    || meta
                        .as_ref()
                        .is_some_and(|m| !m.security_policy.admins.is_empty());
                let admin_sig = if needs_sig {
                    Some(ensure_personal_admin_sig(&ks).map_err(|e| e.to_string())?)
                } else {
                    load_personal_admin_sig_silent(&ks).ok().flatten()
                };
                let creator_kem =
                    if opts.target_encryption_mode == WorkspaceEncryptionMode::PostQuantumTeam {
                        Some(ensure_personal_kem(&ks).map_err(|e| e.to_string())?)
                    } else {
                        None
                    };

                let needs_local_master =
                    matches!(opts.secret_policy, SecretMigrationPolicy::KeepLocalOnly)
                        || !existing_local.is_empty();
                let local_master = if needs_local_master {
                    Some(ks.get_or_create_master_key().map_err(|e| e.to_string())?)
                } else {
                    ks.get_master_key().ok().flatten()
                };

                let report = manager
                    .execute_migration(
                        &mut reg,
                        target_id,
                        &opts,
                        &existing_local,
                        &existing_team,
                        local_master.as_deref(),
                        admin_sig.as_ref(),
                        creator_kem.as_ref(),
                    )
                    .map_err(|e| e.to_string())?;

                if opts.target_encryption_mode == WorkspaceEncryptionMode::Passphrase
                    && let Some(ref pass) = opts.passphrase
                    && !pass.is_empty()
                {
                    ks.set_secret(
                        &passphrase_account(report.entry.local_state_id),
                        pass.as_bytes(),
                    )
                    .map_err(|e| e.to_string())?;
                }

                Ok::<_, String>((report, reg, creator_kem, admin_sig))
            })
            .await;

        cx.update(|cx| match outcome {
            Ok((report, reg, creator_kem, admin_sig)) => {
                record_public_identity(cx, creator_kem.as_ref(), admin_sig.as_ref());
                let switch_target = if is_active || mode == MigrationMode::CloneAsNew {
                    Some(report.entry.local_state_id)
                } else {
                    None
                };
                if cx.has_global::<WorkspacesHandle>() {
                    let h = cx.global_mut::<WorkspacesHandle>();
                    h.registry = reg;
                    if is_active {
                        h.registry.active_workspace_id = None;
                    } else if mode == MigrationMode::CloneAsNew {
                        h.registry.active_workspace_id = prev_active_id;
                    }
                }
                if let Some(id) = switch_target {
                    let _ = window_handle.update(cx, |_, window, cx| {
                        switch_to(id, workspace, window, cx);
                    });
                } else {
                    cx.refresh_windows();
                }
                on_done(Ok(report), cx);
            }
            Err(err) => {
                on_done(Err(err), cx);
            }
        });
    })
    .detach();
}

/// Inspects a `.zip` or `.getcat.enc` archive file on a background thread.
pub fn inspect_archive_file(
    archive_path: PathBuf,
    passphrase: Option<String>,
    cx: &mut App,
    on_done: impl FnOnce(Result<InspectedArchive, String>, &mut App) + 'static,
) {
    let Some((manager, reg)) = handle(cx).map(|h| (h.manager.clone(), h.registry.clone())) else {
        on_done(Err("Workspace state unavailable".into()), cx);
        return;
    };

    cx.spawn(async move |cx| {
        let outcome = cx
            .background_spawn(async move {
                getcat_core::export::archive::inspect_workspace_archive(
                    &manager,
                    &reg,
                    &archive_path,
                    passphrase.as_deref(),
                )
                .map_err(|e| e.to_string())
            })
            .await;
        cx.update(|cx| on_done(outcome, cx));
    })
    .detach();
}

/// Imports a `.zip` or `.getcat.enc` workspace archive on a background thread and switches to it.
pub fn import_workspace_from_archive(
    opts: ImportArchiveOptions,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
    on_done: impl FnOnce(Result<WorkspaceEntry, String>, &mut App) + 'static,
) {
    let Some((manager, mut reg, ks, prev_active_id)) = handle(cx).map(|h| {
        (
            h.manager.clone(),
            h.registry.clone(),
            h.keystore.clone(),
            h.registry.active_workspace_id,
        )
    }) else {
        on_done(Err("Workspace state unavailable".into()), cx);
        return;
    };

    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let outcome = cx
            .background_spawn(async move {
                let local_master = if opts.restore_local_backup
                    && opts
                        .local_secrets_passphrase
                        .as_deref()
                        .is_some_and(|p| !p.is_empty())
                {
                    Some(ks.get_or_create_master_key().map_err(|e| e.to_string())?)
                } else {
                    None
                };
                let entry = getcat_core::export::archive::import_workspace_archive(
                    &manager,
                    &mut reg,
                    &opts,
                    local_master.as_deref(),
                )
                .map_err(|e| e.to_string())?;
                Ok::<_, String>((entry, reg))
            })
            .await;

        cx.update(|cx| match outcome {
            Ok((entry, reg)) => {
                let target_id = entry.local_state_id;
                if cx.has_global::<WorkspacesHandle>() {
                    let h = cx.global_mut::<WorkspacesHandle>();
                    h.registry = reg;
                    h.registry.active_workspace_id = if prev_active_id == Some(target_id) {
                        None
                    } else {
                        prev_active_id
                    };
                }
                let _ = window_handle.update(cx, |_, window, cx| {
                    switch_to(target_id, workspace, window, cx);
                });
                on_done(Ok(entry), cx);
            }
            Err(err) => {
                on_done(Err(err), cx);
            }
        });
    })
    .detach();
}
