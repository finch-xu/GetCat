//! Local Workspace registry, metadata, security policies, overrides, and lifecycle management.
//!
//! Architecture overview (three-layer physical separation):
//! 1. **App global layer** (`<app_root>/workspaces.json`, `app-settings.json`): device preferences
//!    and workspace registry.
//! 2. **Workspace shared layer** (managed `<app_root>/workspaces/<id>/`, legacy `<app_root>/`, or
//!    any user-selected external directory): shareable via Git, S3, or WebDAV.
//! 3. **Machine-local private & runtime layer** (`<app_root>/local-state/<local_state_id>/`):
//!    cookies, OAuth tokens, encrypted local secrets, local variable overrides, sync ledger,
//!    drafts, UI state, and history. Never stored inside external shared directories.

pub mod git;
pub mod watcher;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::crypto::{
    AdminSigningKeyPair, CryptoError, HybridKemKeyPair, KEM_ALG_MLKEM768_X25519, SIG_ALG_ML_DSA_65,
    decode_b64, encode_b64, key_fingerprint, verify_ml_dsa_65,
};
use crate::model::{ClientCert, ProxySettings, RequestSettings, Ulid, now_ms};
use crate::store::codec::{StoreError, decode, encode};
use crate::store::disk::{
    COLLECTIONS_FILE, ENVIRONMENTS_DIR, FOLDERS_DIR, GLOBALS_FILE, Layout, REQUESTS_DIR,
    SECRETS_SHARED_FILE, VARIABLES_FILE, WORKSPACE_META_FILE, write_atomic, write_atomic_user,
};
use crate::sync::SyncConfig;

pub const WORKSPACES_REGISTRY_FILE: &str = "workspaces.json";
pub const APP_SETTINGS_FILE: &str = "app-settings.json";
pub const MANAGED_WORKSPACES_DIR: &str = "workspaces";
pub const LOCAL_STATE_DIR: &str = "local-state";

/// Default badge colors offered when creating workspaces.
pub const WORKSPACE_COLORS: [&str; 6] = [
    "#3B82F6", "#10B981", "#F59E0B", "#EF4444", "#8B5CF6", "#EC4899",
];

#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("Workspace not found: {0}")]
    NotFound(Ulid),
    #[error("Workspace name cannot be empty")]
    EmptyName,
    #[error("Workspace directory does not exist: {0}")]
    MissingDirectory(PathBuf),
    #[error("Target directory already contains workspace data: {0}")]
    TargetNotEmpty(PathBuf),
    #[error("Source and target directories are the same or overlap")]
    OverlappingDirectories,
    #[error("Cannot delete the last remaining workspace")]
    CannotDeleteLast,
    #[error("Cannot delete the default workspace")]
    CannotDeleteDefault,
    #[error("Only workspace admins can modify security policy")]
    AdminRequired,
    #[error("Workspace security policy signature is invalid: {0}")]
    InvalidPolicySignature(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Where a workspace's shared layer lives on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceStorage {
    /// Legacy upgraded user root (`<app_root>/` directly). Zero files moved on upgrade.
    LegacyRoot,
    /// Managed inside `<app_root>/workspaces/<workspace_id>/`; moves seamlessly with portable/global root.
    Managed,
    /// User-selected external directory (e.g., inside a Git repo or synced folder).
    External { path: PathBuf },
}

/// Sync adapter attached to a workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceSyncConfig {
    #[default]
    None,
    GitWatch,
    Remote(SyncConfig),
}

/// One workspace entry in `<app_root>/workspaces.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    /// Key for `<app_root>/local-state/<local_state_id>/` (usually equals `workspace_id`,
    /// but differs when opening two clones/worktrees of the same repository on one machine).
    pub local_state_id: Ulid,
    /// Stable ID stored inside `workspace.meta.json`.
    pub workspace_id: Ulid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub storage: WorkspaceStorage,
    #[serde(default)]
    pub sync: WorkspaceSyncConfig,
    /// When true, shared files are never overwritten by this client (local drafts/history still work).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// Protected built-in default workspace that cannot be deleted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_default: bool,
    #[serde(default)]
    pub last_opened_at: i64,
}

impl WorkspaceEntry {
    pub fn is_external(&self) -> bool {
        matches!(self.storage, WorkspaceStorage::External { .. })
    }

    /// Returns true if this is the protected default workspace (cannot be removed).
    pub fn is_default_workspace(&self) -> bool {
        self.is_default || matches!(self.storage, WorkspaceStorage::LegacyRoot)
    }

    /// Returns true only for purely local, app-managed workspaces with no remote sync —
    /// the only workspaces whose on-disk files GetCat is allowed to permanently delete
    /// when the user explicitly opts in.
    pub fn can_permanently_delete_files(&self) -> bool {
        !self.is_default_workspace()
            && matches!(self.storage, WorkspaceStorage::Managed)
            && matches!(self.sync, WorkspaceSyncConfig::None)
    }

    pub fn has_remote_sync(&self) -> bool {
        matches!(self.sync, WorkspaceSyncConfig::Remote(_))
    }

    pub fn shared_root(&self, app_root: &Path) -> PathBuf {
        match &self.storage {
            WorkspaceStorage::LegacyRoot => app_root.to_path_buf(),
            WorkspaceStorage::Managed => app_root
                .join(MANAGED_WORKSPACES_DIR)
                .join(self.workspace_id.to_string()),
            WorkspaceStorage::External { path } => path.clone(),
        }
    }

    pub fn local_root(&self, app_root: &Path) -> PathBuf {
        match &self.storage {
            WorkspaceStorage::LegacyRoot => app_root.to_path_buf(),
            WorkspaceStorage::Managed | WorkspaceStorage::External { .. } => app_root
                .join(LOCAL_STATE_DIR)
                .join(self.local_state_id.to_string()),
        }
    }

    pub fn layout(&self, app_root: &Path) -> Layout {
        match &self.storage {
            WorkspaceStorage::LegacyRoot => Layout::new(app_root.to_path_buf()),
            WorkspaceStorage::Managed => {
                Layout::split(self.shared_root(app_root), self.local_root(app_root), false)
            }
            WorkspaceStorage::External { path } => {
                Layout::split(path.clone(), self.local_root(app_root), true)
            }
        }
    }
}

/// Top-level `workspaces.json` registry stored in the app global root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRegistry {
    #[serde(default)]
    pub active_workspace_id: Option<Ulid>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceEntry>,
}

impl WorkspaceRegistry {
    pub fn active(&self) -> Option<&WorkspaceEntry> {
        let id = self.active_workspace_id?;
        self.workspaces
            .iter()
            .find(|w| w.local_state_id == id)
            .or_else(|| self.workspaces.first())
    }

    pub fn get(&self, local_state_id: Ulid) -> Option<&WorkspaceEntry> {
        self.workspaces
            .iter()
            .find(|w| w.local_state_id == local_state_id)
    }

    pub fn get_mut(&mut self, local_state_id: Ulid) -> Option<&mut WorkspaceEntry> {
        self.workspaces
            .iter_mut()
            .find(|w| w.local_state_id == local_state_id)
    }

    pub fn find_by_name(&self, name: &str) -> Option<&WorkspaceEntry> {
        let needle = name.trim();
        self.workspaces
            .iter()
            .find(|w| w.name.trim().eq_ignore_ascii_case(needle))
    }

    pub fn find_by_workspace_id(&self, workspace_id: Ulid) -> Option<&WorkspaceEntry> {
        self.workspaces
            .iter()
            .find(|w| w.workspace_id == workspace_id)
    }
}

/// Non-sensitive shared default request settings stored in `workspace.meta.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRequestDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_redirects: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_redirects: Option<u32>,
}

impl WorkspaceRequestDefaults {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Admin identity authorized to toggle encryption and manage team recipients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminIdentity {
    pub id: Ulid,
    pub label: String,
    /// Base64-encoded `ML-DSA-65` public verification key.
    pub verify_key: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipientRole {
    #[default]
    Member,
    Ci,
}

/// Authorized recipient capable of decrypting `secrets.shared.enc` (and E2EE sync blobs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientIdentity {
    pub id: Ulid,
    pub label: String,
    /// Base64-encoded hybrid `ML-KEM-768 + X25519` public key.
    pub kem_public_key: String,
    pub fingerprint: String,
    #[serde(default)]
    pub role: RecipientRole,
}

/// Workspace security policy embedded in `workspace.meta.json` and protected by `ML-DSA-65`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSecurityPolicy {
    #[serde(default = "default_policy_version")]
    pub policy_version: u64,
    /// Enabled by default; admins may toggle off for small trusted teams.
    #[serde(default = "default_true")]
    pub encryption_enabled: bool,
    #[serde(default)]
    pub allow_plaintext_secrets: bool,
    #[serde(default = "default_kem_alg")]
    pub kem_alg: String,
    #[serde(default = "default_sig_alg")]
    pub sig_alg: String,
    #[serde(default)]
    pub admins: Vec<AdminIdentity>,
    #[serde(default)]
    pub recipients: Vec<RecipientIdentity>,
}

fn default_policy_version() -> u64 {
    1
}
fn default_true() -> bool {
    true
}
fn default_kem_alg() -> String {
    KEM_ALG_MLKEM768_X25519.into()
}
fn default_sig_alg() -> String {
    SIG_ALG_ML_DSA_65.into()
}

impl Default for WorkspaceSecurityPolicy {
    fn default() -> Self {
        Self {
            policy_version: 1,
            encryption_enabled: true,
            allow_plaintext_secrets: false,
            kem_alg: default_kem_alg(),
            sig_alg: default_sig_alg(),
            admins: Vec::new(),
            recipients: Vec::new(),
        }
    }
}

/// `ML-DSA-65` signature over the canonical JSON of `(workspace.id, workspace.security_policy)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicySignature {
    pub signer_id: Ulid,
    pub alg: String,
    pub sig: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyVerification {
    /// Valid `ML-DSA-65` signature from an authorized admin in `admins`.
    Valid,
    /// Legacy or newly bootstrapped workspace with no admins/signature yet.
    Unsigned,
    /// Signature failed verification or was tampered with.
    Invalid(String),
}

/// Shareable `workspace.meta.json` living in the root of every workspace shared directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceMeta {
    pub id: Ulid,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "WorkspaceRequestDefaults::is_empty")]
    pub default_request: WorkspaceRequestDefaults,
    #[serde(default)]
    pub security_policy: WorkspaceSecurityPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_signature: Option<PolicySignature>,
}

#[derive(Serialize)]
struct SignedPolicyPayload<'a> {
    id: Ulid,
    security_policy: &'a WorkspaceSecurityPolicy,
}

impl WorkspaceMeta {
    /// Creates a new workspace metadata document with encryption enabled by default and
    /// signed by the creator's `ML-DSA-65` admin key.
    pub fn new_signed(
        name: impl Into<String>,
        creator_label: impl Into<String>,
        admin_signing: &AdminSigningKeyPair,
        creator_kem: &HybridKemKeyPair,
    ) -> Result<Self, WorkspaceError> {
        let admin_id = Ulid::generate();
        let recipient_id = Ulid::generate();
        let label = creator_label.into();
        let mut meta = Self {
            id: Ulid::generate(),
            name: name.into(),
            description: String::new(),
            default_request: WorkspaceRequestDefaults::default(),
            security_policy: WorkspaceSecurityPolicy {
                policy_version: 1,
                encryption_enabled: true,
                allow_plaintext_secrets: false,
                kem_alg: KEM_ALG_MLKEM768_X25519.into(),
                sig_alg: SIG_ALG_ML_DSA_65.into(),
                admins: vec![AdminIdentity {
                    id: admin_id,
                    label: label.clone(),
                    verify_key: admin_signing.public_key_b64(),
                    fingerprint: admin_signing.fingerprint(),
                }],
                recipients: vec![RecipientIdentity {
                    id: recipient_id,
                    label,
                    kem_public_key: creator_kem.public_key_b64(),
                    fingerprint: creator_kem.fingerprint(),
                    role: RecipientRole::Member,
                }],
            },
            policy_signature: None,
        };
        meta.sign_policy(admin_id, admin_signing)?;
        Ok(meta)
    }

    /// Creates an unsigned legacy-compatible metadata wrapper.
    pub fn new_unsigned(id: Ulid, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            description: String::new(),
            default_request: WorkspaceRequestDefaults::default(),
            security_policy: WorkspaceSecurityPolicy::default(),
            policy_signature: None,
        }
    }

    fn canonical_policy_bytes(&self) -> Result<Vec<u8>, WorkspaceError> {
        let payload = SignedPolicyPayload {
            id: self.id,
            security_policy: &self.security_policy,
        };
        Ok(encode(&payload)?)
    }

    /// Signs the current `security_policy` with an admin's `ML-DSA-65` key pair.
    pub fn sign_policy(
        &mut self,
        admin_id: Ulid,
        signing_key: &AdminSigningKeyPair,
    ) -> Result<(), WorkspaceError> {
        let pub_b64 = signing_key.public_key_b64();
        let is_authorized = self
            .security_policy
            .admins
            .iter()
            .any(|a| a.id == admin_id && a.verify_key == pub_b64);
        if !is_authorized {
            return Err(WorkspaceError::AdminRequired);
        }
        let bytes = self.canonical_policy_bytes()?;
        let sig = signing_key.sign(&bytes)?;
        self.policy_signature = Some(PolicySignature {
            signer_id: admin_id,
            alg: SIG_ALG_ML_DSA_65.into(),
            sig: encode_b64(&sig),
        });
        Ok(())
    }

    /// Checks whether `signing_key` matches one of this workspace's registered admins.
    pub fn admin_id_for_key(&self, signing_key: &AdminSigningKeyPair) -> Option<Ulid> {
        let pub_b64 = signing_key.public_key_b64();
        self.security_policy
            .admins
            .iter()
            .find(|a| a.verify_key == pub_b64)
            .map(|a| a.id)
    }

    /// Verifies the `ML-DSA-65` policy signature against `security_policy.admins`.
    pub fn verify_policy(&self) -> PolicyVerification {
        if self.security_policy.admins.is_empty() && self.policy_signature.is_none() {
            return PolicyVerification::Unsigned;
        }
        let Some(sig) = &self.policy_signature else {
            return PolicyVerification::Invalid("missing admin signature".into());
        };
        if sig.alg != SIG_ALG_ML_DSA_65 {
            return PolicyVerification::Invalid(format!(
                "unsupported signature algorithm: {}",
                sig.alg
            ));
        }
        let Some(admin) = self
            .security_policy
            .admins
            .iter()
            .find(|a| a.id == sig.signer_id)
        else {
            return PolicyVerification::Invalid("signer is not in workspace admin list".into());
        };
        let Ok(pub_bytes) = decode_b64(&admin.verify_key) else {
            return PolicyVerification::Invalid("corrupt admin public key".into());
        };
        let Ok(sig_bytes) = decode_b64(&sig.sig) else {
            return PolicyVerification::Invalid("corrupt signature encoding".into());
        };
        let Ok(payload) = self.canonical_policy_bytes() else {
            return PolicyVerification::Invalid("failed to encode policy payload".into());
        };
        match verify_ml_dsa_65(&pub_bytes, &payload, &sig_bytes) {
            Ok(()) => PolicyVerification::Valid,
            Err(_) => PolicyVerification::Invalid("ML-DSA-65 signature verification failed".into()),
        }
    }

    /// Toggles workspace encryption (admin-only). Updates `policy_version` and re-signs.
    pub fn set_encryption_enabled(
        &mut self,
        enabled: bool,
        signing_key: &AdminSigningKeyPair,
    ) -> Result<(), WorkspaceError> {
        let admin_id = self
            .admin_id_for_key(signing_key)
            .ok_or(WorkspaceError::AdminRequired)?;
        self.security_policy.encryption_enabled = enabled;
        self.security_policy.allow_plaintext_secrets = !enabled;
        self.security_policy.policy_version += 1;
        self.sign_policy(admin_id, signing_key)
    }

    /// Adds a team member or CI recipient (admin-only) and re-signs the policy.
    pub fn add_recipient(
        &mut self,
        label: impl Into<String>,
        kem_public_key_b64: &str,
        role: RecipientRole,
        signing_key: &AdminSigningKeyPair,
    ) -> Result<Ulid, WorkspaceError> {
        let admin_id = self
            .admin_id_for_key(signing_key)
            .ok_or(WorkspaceError::AdminRequired)?;
        let raw = decode_b64(kem_public_key_b64)?;
        let fp = key_fingerprint(&raw);
        let id = Ulid::generate();
        self.security_policy.recipients.push(RecipientIdentity {
            id,
            label: label.into(),
            kem_public_key: kem_public_key_b64.trim().to_string(),
            fingerprint: fp,
            role,
        });
        self.security_policy.policy_version += 1;
        self.sign_policy(admin_id, signing_key)?;
        Ok(id)
    }

    /// Removes a recipient by ID (admin-only) and re-signs the policy.
    pub fn remove_recipient(
        &mut self,
        recipient_id: Ulid,
        signing_key: &AdminSigningKeyPair,
    ) -> Result<bool, WorkspaceError> {
        let admin_id = self
            .admin_id_for_key(signing_key)
            .ok_or(WorkspaceError::AdminRequired)?;
        let before = self.security_policy.recipients.len();
        self.security_policy
            .recipients
            .retain(|r| r.id != recipient_id);
        let removed = self.security_policy.recipients.len() != before;
        if removed {
            self.security_policy.policy_version += 1;
            self.sign_policy(admin_id, signing_key)?;
        }
        Ok(removed)
    }

    /// Adds another admin (for handover / redundancy) and re-signs.
    pub fn add_admin(
        &mut self,
        label: impl Into<String>,
        verify_key_b64: &str,
        signing_key: &AdminSigningKeyPair,
    ) -> Result<Ulid, WorkspaceError> {
        let admin_id = self
            .admin_id_for_key(signing_key)
            .ok_or(WorkspaceError::AdminRequired)?;
        let raw = decode_b64(verify_key_b64)?;
        let fp = key_fingerprint(&raw);
        let id = Ulid::generate();
        self.security_policy.admins.push(AdminIdentity {
            id,
            label: label.into(),
            verify_key: verify_key_b64.trim().to_string(),
            fingerprint: fp,
        });
        self.security_policy.policy_version += 1;
        self.sign_policy(admin_id, signing_key)?;
        Ok(id)
    }

    /// Decodes all recipient `(id, raw_kem_public_key)` pairs ready for envelope encryption.
    pub fn decoded_recipients(&self) -> Result<Vec<(Ulid, Vec<u8>)>, CryptoError> {
        self.security_policy
            .recipients
            .iter()
            .map(|r| Ok((r.id, decode_b64(&r.kem_public_key)?)))
            .collect()
    }
}

/// Machine-local per-workspace network/TLS overrides (`local-state/<id>/workspace-overrides.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxySettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_tls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_certs: Option<Vec<ClientCert>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_redirects: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_redirects: Option<u32>,
}

impl WorkspaceOverrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Applies workspace shared defaults first, then machine-local overrides on top of `base`.
    pub fn apply(
        &self,
        base: &RequestSettings,
        shared_defaults: Option<&WorkspaceRequestDefaults>,
    ) -> RequestSettings {
        let mut out = base.clone();
        if let Some(def) = shared_defaults {
            if let Some(v) = def.timeout_secs {
                out.timeout_secs = v;
            }
            if let Some(v) = def.follow_redirects {
                out.follow_redirects = v;
            }
            if let Some(v) = def.max_redirects {
                out.max_redirects = v;
            }
        }
        if let Some(ref proxy) = self.proxy {
            out.proxy = proxy.clone();
        }
        if let Some(v) = self.verify_tls {
            out.verify_tls = v;
        }
        if let Some(ref certs) = self.client_certs {
            out.client_certs = certs.clone();
        }
        if let Some(v) = self.timeout_secs {
            out.timeout_secs = v;
        }
        if let Some(v) = self.follow_redirects {
            out.follow_redirects = v;
        }
        if let Some(v) = self.max_redirects {
            out.max_redirects = v;
        }
        out
    }
}

/// Machine-local variable overrides (`local-state/<id>/local-overrides.json`).
/// Lets a developer override any shared variable locally without dirtying Git or remote sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalVariableOverrides {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub globals: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub environments: BTreeMap<Ulid, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folders: BTreeMap<Ulid, BTreeMap<String, String>>,
}

impl LocalVariableOverrides {
    pub fn is_empty(&self) -> bool {
        self.globals.is_empty() && self.environments.is_empty() && self.folders.is_empty()
    }

    pub fn get_global(&self, key: &str) -> Option<&str> {
        self.globals.get(key).map(String::as_str)
    }

    pub fn get_env(&self, env_id: Ulid, key: &str) -> Option<&str> {
        self.environments
            .get(&env_id)
            .and_then(|m| m.get(key))
            .map(String::as_str)
    }

    pub fn get_folder(&self, folder_id: Ulid, key: &str) -> Option<&str> {
        self.folders
            .get(&folder_id)
            .and_then(|m| m.get(key))
            .map(String::as_str)
    }
}

/// Outcome of attempting to open an existing external directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenExternalOutcome {
    Opened(WorkspaceEntry),
    /// Another workspace entry already shares the same `workspace.meta.json` ID (e.g. moved
    /// folder or a second `git worktree` clone). Caller decides whether to relink or open as copy.
    DuplicateWorkspaceId {
        existing_local_state_id: Ulid,
        existing_path: PathBuf,
        meta_id: Ulid,
        meta_name: String,
    },
}

/// Manages `workspaces.json` and workspace filesystem lifecycle operations under `app_root`.
#[derive(Debug, Clone)]
pub struct WorkspaceManager {
    app_root: PathBuf,
}

impl WorkspaceManager {
    pub fn new(app_root: PathBuf) -> Self {
        Self { app_root }
    }

    pub fn app_root(&self) -> &Path {
        &self.app_root
    }

    pub fn registry_path(&self) -> PathBuf {
        self.app_root.join(WORKSPACES_REGISTRY_FILE)
    }

    /// Loads `workspaces.json`, or synthesizes an initial `Default` workspace on first run
    /// (preserving legacy root data in-place with zero file movement).
    pub fn load_or_init(&self) -> Result<WorkspaceRegistry, WorkspaceError> {
        let path = self.registry_path();
        match fs::read(&path) {
            Ok(bytes) => {
                let mut reg: WorkspaceRegistry = decode(&bytes)?;
                if reg.workspaces.is_empty() {
                    let entry = self.bootstrap_default_entry()?;
                    reg.active_workspace_id = Some(entry.local_state_id);
                    reg.workspaces.push(entry);
                    self.save_registry(&reg)?;
                } else if !reg
                    .workspaces
                    .iter()
                    .any(WorkspaceEntry::is_default_workspace)
                {
                    // Upgrade registries created before `is_default` existed: protect "Default"
                    // (or the first workspace) as the non-deletable default workspace.
                    let idx = reg
                        .workspaces
                        .iter()
                        .position(|w| w.name.eq_ignore_ascii_case("default"))
                        .unwrap_or(0);
                    if let Some(slot) = reg.workspaces.get_mut(idx) {
                        slot.is_default = true;
                        let _ = self.save_registry(&reg);
                    }
                }
                Ok(reg)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let entry = self.bootstrap_default_entry()?;
                let reg = WorkspaceRegistry {
                    active_workspace_id: Some(entry.local_state_id),
                    workspaces: vec![entry],
                };
                self.save_registry(&reg)?;
                Ok(reg)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Read-only registry inspection for `getcat-cli` (creates nothing on disk).
    pub fn peek_registry(&self) -> Result<Option<WorkspaceRegistry>, WorkspaceError> {
        match fs::read(self.registry_path()) {
            Ok(bytes) => Ok(Some(decode(&bytes)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save_registry(&self, registry: &WorkspaceRegistry) -> Result<(), WorkspaceError> {
        fs::create_dir_all(&self.app_root)?;
        let bytes = encode(registry)?;
        write_atomic(&self.registry_path(), &bytes)?;
        Ok(())
    }

    fn bootstrap_default_entry(&self) -> Result<WorkspaceEntry, WorkspaceError> {
        let id = Ulid::generate();
        let has_legacy = self.has_legacy_root_data();
        if has_legacy {
            Ok(WorkspaceEntry {
                local_state_id: id,
                workspace_id: id,
                name: "Default".into(),
                color: Some(WORKSPACE_COLORS[0].into()),
                storage: WorkspaceStorage::LegacyRoot,
                sync: WorkspaceSyncConfig::None,
                read_only: false,
                is_default: true,
                last_opened_at: now_ms(),
            })
        } else {
            let entry = WorkspaceEntry {
                local_state_id: id,
                workspace_id: id,
                name: "Default".into(),
                color: Some(WORKSPACE_COLORS[0].into()),
                storage: WorkspaceStorage::Managed,
                sync: WorkspaceSyncConfig::None,
                read_only: false,
                is_default: true,
                last_opened_at: now_ms(),
            };
            let layout = entry.layout(&self.app_root);
            layout.ensure()?;
            let meta = WorkspaceMeta::new_unsigned(id, "Default");
            write_atomic(&layout.workspace_meta_path(), &encode(&meta)?)?;
            Ok(entry)
        }
    }

    fn has_legacy_root_data(&self) -> bool {
        [
            COLLECTIONS_FILE,
            VARIABLES_FILE,
            "workspace.json",
            "history.json",
        ]
        .iter()
        .any(|name| self.app_root.join(name).exists())
            || self.app_root.join(REQUESTS_DIR).is_dir()
    }

    /// Creates a new managed workspace under `<app_root>/workspaces/<id>/`.
    pub fn create_managed(
        &self,
        registry: &mut WorkspaceRegistry,
        name: &str,
        color: Option<String>,
        creator_label: &str,
        admin_signing: Option<&AdminSigningKeyPair>,
        creator_kem: Option<&HybridKemKeyPair>,
    ) -> Result<WorkspaceEntry, WorkspaceError> {
        let name = normalize_name(name)?;
        let meta = match (admin_signing, creator_kem) {
            (Some(sig), Some(kem)) => WorkspaceMeta::new_signed(&name, creator_label, sig, kem)?,
            _ => WorkspaceMeta::new_unsigned(Ulid::generate(), &name),
        };
        let entry = WorkspaceEntry {
            local_state_id: meta.id,
            workspace_id: meta.id,
            name,
            color: color.or_else(|| Some(next_color(registry.workspaces.len()))),
            storage: WorkspaceStorage::Managed,
            sync: WorkspaceSyncConfig::None,
            read_only: false,
            is_default: false,
            last_opened_at: now_ms(),
        };
        let layout = entry.layout(&self.app_root);
        layout.ensure()?;
        write_atomic(&layout.workspace_meta_path(), &encode(&meta)?)?;
        registry.active_workspace_id = Some(entry.local_state_id);
        registry.workspaces.push(entry.clone());
        self.save_registry(registry)?;
        Ok(entry)
    }

    /// Creates a new external folder-backed workspace at `dir` (writes `workspace.meta.json` and `.gitignore`).
    #[allow(clippy::too_many_arguments)]
    pub fn create_external(
        &self,
        registry: &mut WorkspaceRegistry,
        name: &str,
        color: Option<String>,
        dir: &Path,
        creator_label: &str,
        admin_signing: Option<&AdminSigningKeyPair>,
        creator_kem: Option<&HybridKemKeyPair>,
    ) -> Result<WorkspaceEntry, WorkspaceError> {
        let name = normalize_name(name)?;
        fs::create_dir_all(dir)?;
        let dir = fs::canonicalize(dir)?;
        if has_shared_workspace_data(&dir) {
            return Err(WorkspaceError::TargetNotEmpty(dir));
        }
        let meta = match (admin_signing, creator_kem) {
            (Some(sig), Some(kem)) => WorkspaceMeta::new_signed(&name, creator_label, sig, kem)?,
            _ => WorkspaceMeta::new_unsigned(Ulid::generate(), &name),
        };
        let sync = if git::detect_git_root(&dir).is_some() {
            WorkspaceSyncConfig::GitWatch
        } else {
            WorkspaceSyncConfig::None
        };
        let entry = WorkspaceEntry {
            local_state_id: meta.id,
            workspace_id: meta.id,
            name,
            color: color.or_else(|| Some(next_color(registry.workspaces.len()))),
            storage: WorkspaceStorage::External { path: dir.clone() },
            sync,
            read_only: false,
            is_default: false,
            last_opened_at: now_ms(),
        };
        let layout = entry.layout(&self.app_root);
        layout.ensure()?;
        write_atomic_user(&layout.workspace_meta_path(), &encode(&meta)?)?;
        let _ = git::ensure_gitignore(&dir);
        registry.active_workspace_id = Some(entry.local_state_id);
        registry.workspaces.push(entry.clone());
        self.save_registry(registry)?;
        Ok(entry)
    }

    /// Opens an existing external directory as a workspace. Never overwrites existing files.
    pub fn open_external(
        &self,
        registry: &mut WorkspaceRegistry,
        dir: &Path,
        allow_duplicate_as_copy: bool,
    ) -> Result<OpenExternalOutcome, WorkspaceError> {
        if !dir.is_dir() {
            return Err(WorkspaceError::MissingDirectory(dir.to_path_buf()));
        }
        let dir = fs::canonicalize(dir)?;
        // If this exact path is already registered, just activate and return it.
        if let Some(existing) = registry
            .workspaces
            .iter()
            .find(|w| w.shared_root(&self.app_root) == dir)
            .cloned()
        {
            registry.active_workspace_id = Some(existing.local_state_id);
            self.save_registry(registry)?;
            return Ok(OpenExternalOutcome::Opened(existing));
        }

        let meta_path = dir.join(WORKSPACE_META_FILE);
        let meta = match fs::read(&meta_path) {
            Ok(bytes) => decode::<WorkspaceMeta>(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let fallback_name = dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Workspace")
                    .to_string();
                let meta = WorkspaceMeta::new_unsigned(Ulid::generate(), fallback_name);
                // Only write meta if directory is writable; ignore errors for read-only dirs.
                let _ = write_atomic_user(&meta_path, &encode(&meta)?);
                meta
            }
            Err(e) => return Err(e.into()),
        };

        if !allow_duplicate_as_copy && let Some(dup) = registry.find_by_workspace_id(meta.id) {
            return Ok(OpenExternalOutcome::DuplicateWorkspaceId {
                existing_local_state_id: dup.local_state_id,
                existing_path: dup.shared_root(&self.app_root),
                meta_id: meta.id,
                meta_name: meta.name,
            });
        }

        let local_state_id = if registry.get(meta.id).is_some() {
            Ulid::generate()
        } else {
            meta.id
        };
        let sync = if git::detect_git_root(&dir).is_some() {
            WorkspaceSyncConfig::GitWatch
        } else {
            WorkspaceSyncConfig::None
        };
        let entry = WorkspaceEntry {
            local_state_id,
            workspace_id: meta.id,
            name: meta.name,
            color: Some(next_color(registry.workspaces.len())),
            storage: WorkspaceStorage::External { path: dir },
            sync,
            read_only: false,
            is_default: false,
            last_opened_at: now_ms(),
        };
        let layout = entry.layout(&self.app_root);
        let _ = fs::create_dir_all(layout.local_root());
        registry.active_workspace_id = Some(entry.local_state_id);
        registry.workspaces.push(entry.clone());
        self.save_registry(registry)?;
        Ok(OpenExternalOutcome::Opened(entry))
    }

    /// Moves a workspace's shared files to an empty external directory while leaving
    /// `local-state/<id>/` in place.
    pub fn move_shared_to_external(
        &self,
        registry: &mut WorkspaceRegistry,
        local_state_id: Ulid,
        target_dir: &Path,
    ) -> Result<WorkspaceEntry, WorkspaceError> {
        let entry = registry
            .get(local_state_id)
            .ok_or(WorkspaceError::NotFound(local_state_id))?
            .clone();
        let src_root = entry.shared_root(&self.app_root);
        fs::create_dir_all(target_dir)?;
        let target_dir = fs::canonicalize(target_dir)?;
        let src_canon = fs::canonicalize(&src_root).unwrap_or(src_root.clone());
        if src_canon == target_dir
            || src_canon.starts_with(&target_dir)
            || target_dir.starts_with(&src_canon)
        {
            return Err(WorkspaceError::OverlappingDirectories);
        }
        if has_shared_workspace_data(&target_dir) {
            return Err(WorkspaceError::TargetNotEmpty(target_dir));
        }

        copy_shared_files(&src_canon, &target_dir)?;
        // Ensure target has workspace.meta.json with stable ID.
        if !target_dir.join(WORKSPACE_META_FILE).exists() {
            let meta = WorkspaceMeta::new_unsigned(entry.workspace_id, &entry.name);
            write_atomic_user(&target_dir.join(WORKSPACE_META_FILE), &encode(&meta)?)?;
        }
        let _ = git::ensure_gitignore(&target_dir);

        // If migrating from LegacyRoot, copy local runtime files into dedicated local-state/<id>/
        // so the moved workspace keeps its cookies, tokens, drafts, and history cleanly.
        if matches!(entry.storage, WorkspaceStorage::LegacyRoot) {
            let new_local = self
                .app_root
                .join(LOCAL_STATE_DIR)
                .join(entry.local_state_id.to_string());
            copy_local_runtime_files(&src_canon, &new_local)?;
        }

        let updated = {
            let slot = registry
                .get_mut(local_state_id)
                .ok_or(WorkspaceError::NotFound(local_state_id))?;
            slot.storage = WorkspaceStorage::External {
                path: target_dir.clone(),
            };
            if git::detect_git_root(&target_dir).is_some()
                && matches!(slot.sync, WorkspaceSyncConfig::None)
            {
                slot.sync = WorkspaceSyncConfig::GitWatch;
            }
            slot.clone()
        };
        self.save_registry(registry)?;
        Ok(updated)
    }

    /// Relinks a workspace whose external folder was moved on disk without copying any files.
    pub fn relink_external(
        &self,
        registry: &mut WorkspaceRegistry,
        local_state_id: Ulid,
        new_dir: &Path,
    ) -> Result<WorkspaceEntry, WorkspaceError> {
        if !new_dir.is_dir() {
            return Err(WorkspaceError::MissingDirectory(new_dir.to_path_buf()));
        }
        let new_dir = fs::canonicalize(new_dir)?;
        let updated = {
            let slot = registry
                .get_mut(local_state_id)
                .ok_or(WorkspaceError::NotFound(local_state_id))?;
            slot.storage = WorkspaceStorage::External { path: new_dir };
            slot.clone()
        };
        self.save_registry(registry)?;
        Ok(updated)
    }

    /// Removes a workspace from the registry.
    ///
    /// - The default workspace can never be deleted (`CannotDeleteDefault`).
    /// - External directories are NEVER deleted from disk regardless of `delete_managed_files`.
    /// - Only purely local, app-managed, non-synced workspaces (`can_permanently_delete_files`)
    ///   have their on-disk files removed when `delete_managed_files` is explicitly `true`.
    pub fn remove_workspace(
        &self,
        registry: &mut WorkspaceRegistry,
        local_state_id: Ulid,
        delete_managed_files: bool,
    ) -> Result<(), WorkspaceError> {
        if registry.workspaces.len() <= 1 {
            return Err(WorkspaceError::CannotDeleteLast);
        }
        let ix = registry
            .workspaces
            .iter()
            .position(|w| w.local_state_id == local_state_id)
            .ok_or(WorkspaceError::NotFound(local_state_id))?;
        if registry.workspaces[ix].is_default_workspace() {
            return Err(WorkspaceError::CannotDeleteDefault);
        }
        let removed = registry.workspaces.remove(ix);
        if registry.active_workspace_id == Some(local_state_id) {
            registry.active_workspace_id = registry.workspaces.first().map(|w| w.local_state_id);
        }
        self.save_registry(registry)?;
        if delete_managed_files && removed.can_permanently_delete_files() {
            let _ = fs::remove_dir_all(removed.shared_root(&self.app_root));
            let _ = fs::remove_dir_all(removed.local_root(&self.app_root));
        }
        Ok(())
    }
}

fn normalize_name(name: &str) -> Result<String, WorkspaceError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(WorkspaceError::EmptyName);
    }
    Ok(trimmed.to_string())
}

fn next_color(count: usize) -> String {
    WORKSPACE_COLORS[count % WORKSPACE_COLORS.len()].to_string()
}

fn has_shared_workspace_data(dir: &Path) -> bool {
    [
        WORKSPACE_META_FILE,
        GLOBALS_FILE,
        COLLECTIONS_FILE,
        VARIABLES_FILE,
        SECRETS_SHARED_FILE,
    ]
    .iter()
    .any(|name| dir.join(name).exists())
        || [FOLDERS_DIR, ENVIRONMENTS_DIR, REQUESTS_DIR]
            .iter()
            .any(|sub| {
                fs::read_dir(dir.join(sub))
                    .ok()
                    .and_then(|mut it| it.next())
                    .is_some()
            })
}

fn copy_shared_files(src: &Path, dst: &Path) -> io::Result<()> {
    for name in [
        WORKSPACE_META_FILE,
        GLOBALS_FILE,
        COLLECTIONS_FILE,
        VARIABLES_FILE,
        SECRETS_SHARED_FILE,
    ] {
        let p = src.join(name);
        if p.is_file() {
            let bytes = fs::read(&p)?;
            write_atomic_user(&dst.join(name), &bytes)?;
        }
    }
    for sub in [FOLDERS_DIR, ENVIRONMENTS_DIR, REQUESTS_DIR] {
        let src_sub = src.join(sub);
        let Ok(entries) = fs::read_dir(&src_sub) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|e| e == "json") {
                let bytes = fs::read(&path)?;
                write_atomic_user(&dst.join(sub).join(entry.file_name()), &bytes)?;
            }
        }
    }
    Ok(())
}

fn copy_local_runtime_files(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for name in [
        "workspace.json",
        "ui-state.json",
        "cookies.json",
        "oauth_tokens.json",
        "history.json",
        "secrets.enc",
        "local-overrides.json",
        "workspace-overrides.json",
    ] {
        let p = src.join(name);
        if p.is_file() {
            let bytes = fs::read(&p)?;
            write_atomic(&dst.join(name), &bytes)?;
        }
    }
    for (sub, ext) in [("drafts", "json"), ("history", "body")] {
        let src_sub = src.join(sub);
        let Ok(entries) = fs::read_dir(&src_sub) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|e| e == ext) {
                let bytes = fs::read(&path)?;
                write_atomic(&dst.join(sub).join(entry.file_name()), &bytes)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_policy_verifies_and_detects_tampering_or_non_admin_change() {
        let admin = AdminSigningKeyPair::generate().unwrap();
        let outsider = AdminSigningKeyPair::generate().unwrap();
        let kem = HybridKemKeyPair::generate().unwrap();
        let bob_kem = HybridKemKeyPair::generate().unwrap();

        let mut meta = WorkspaceMeta::new_signed("Pay", "Alice", &admin, &kem).unwrap();
        assert_eq!(meta.verify_policy(), PolicyVerification::Valid);
        assert!(meta.security_policy.encryption_enabled);

        // Outsider cannot disable encryption.
        assert!(matches!(
            meta.set_encryption_enabled(false, &outsider),
            Err(WorkspaceError::AdminRequired)
        ));

        // Admin can add recipient and toggle encryption off for small teams.
        let bob_id = meta
            .add_recipient(
                "Bob",
                &bob_kem.public_key_b64(),
                RecipientRole::Member,
                &admin,
            )
            .unwrap();
        assert_eq!(meta.verify_policy(), PolicyVerification::Valid);
        meta.set_encryption_enabled(false, &admin).unwrap();
        assert!(!meta.security_policy.encryption_enabled);
        assert!(meta.security_policy.allow_plaintext_secrets);
        assert_eq!(meta.verify_policy(), PolicyVerification::Valid);
        assert!(meta.remove_recipient(bob_id, &admin).unwrap());
        assert_eq!(meta.verify_policy(), PolicyVerification::Valid);

        // Manual JSON tamper breaks ML-DSA-65 signature verification.
        meta.security_policy.encryption_enabled = true;
        assert!(matches!(
            meta.verify_policy(),
            PolicyVerification::Invalid(_)
        ));
    }

    #[test]
    fn workspace_lifecycle_managed_external_move_relink_and_duplicate_detection() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();
        assert_eq!(reg.workspaces.len(), 1);
        assert_eq!(reg.workspaces[0].name, "Default");

        // Create managed workspace
        let ws = mgr
            .create_managed(&mut reg, "Project A", None, "Alice", None, None)
            .unwrap();
        let layout = ws.layout(&app_root);
        fs::write(layout.requests_dir().join("01J.json"), b"{\"version\":1}").unwrap();

        // Move shared files to an external Git directory
        let ext_repo = dir.path().join("repo-a");
        fs::create_dir_all(ext_repo.join(".git")).unwrap();
        let ext_dir = ext_repo.join(".getcat");
        let moved = mgr
            .move_shared_to_external(&mut reg, ws.local_state_id, &ext_dir)
            .unwrap();
        assert!(moved.is_external());
        assert_eq!(moved.sync, WorkspaceSyncConfig::GitWatch);
        assert!(ext_dir.join("requests/01J.json").is_file());
        assert!(ext_dir.join(".gitignore").is_file());

        // Cloning the same folder to another path triggers duplicate workspace_id detection.
        let clone_dir = dir.path().join("repo-a-copy/.getcat");
        copy_shared_files(&ext_dir, &clone_dir).unwrap();
        let outcome = mgr.open_external(&mut reg, &clone_dir, false).unwrap();
        assert!(matches!(
            outcome,
            OpenExternalOutcome::DuplicateWorkspaceId { .. }
        ));

        // Opening explicitly as an independent copy assigns a fresh local_state_id.
        let copy_outcome = mgr.open_external(&mut reg, &clone_dir, true).unwrap();
        match copy_outcome {
            OpenExternalOutcome::Opened(copy_entry) => {
                assert_eq!(copy_entry.workspace_id, moved.workspace_id);
                assert_ne!(copy_entry.local_state_id, moved.local_state_id);
            }
            other => panic!("expected Opened, got {other:?}"),
        }

        // Relink updates path without copying.
        let moved_again = dir.path().join("repo-a-moved");
        fs::rename(&ext_repo, &moved_again).unwrap();
        let relinked = mgr
            .relink_external(&mut reg, moved.local_state_id, &moved_again.join(".getcat"))
            .unwrap();
        assert_eq!(
            relinked.shared_root(&app_root),
            fs::canonicalize(moved_again.join(".getcat")).unwrap()
        );
    }

    #[test]
    fn default_workspace_cannot_be_deleted_and_external_files_are_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();
        let default_id = reg.workspaces[0].local_state_id;
        assert!(reg.workspaces[0].is_default_workspace());
        assert!(!reg.workspaces[0].can_permanently_delete_files());

        // Create a managed local-only workspace and an external workspace.
        let local_ws = mgr
            .create_managed(&mut reg, "Scratch", None, "Alice", None, None)
            .unwrap();
        assert!(local_ws.can_permanently_delete_files());
        let local_shared = local_ws.shared_root(&app_root);
        assert!(local_shared.is_dir());

        let ext_dir = dir.path().join("team-repo/.getcat");
        let ext_ws = mgr
            .create_external(&mut reg, "Team", None, &ext_dir, "Alice", None, None)
            .unwrap();
        assert!(!ext_ws.can_permanently_delete_files());

        // Default workspace can never be deleted even when other workspaces exist.
        assert!(matches!(
            mgr.remove_workspace(&mut reg, default_id, true),
            Err(WorkspaceError::CannotDeleteDefault)
        ));

        // Removing an external workspace NEVER deletes its on-disk folder.
        mgr.remove_workspace(&mut reg, ext_ws.local_state_id, true)
            .unwrap();
        assert!(ext_dir.join("workspace.meta.json").is_file());

        // Removing a pure local managed workspace with delete_managed_files = true cleans up disk.
        mgr.remove_workspace(&mut reg, local_ws.local_state_id, true)
            .unwrap();
        assert!(!local_shared.exists());
    }
}
