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

pub mod catalog;
pub mod git;
pub mod migrate;
pub mod snapshot;
pub mod watcher;

pub use catalog::{CATALOG_FILE, render_catalog_markdown, write_catalog_if_git_workspace};

pub use migrate::{
    InitialRecipient, MigrationMode, MigrationOptions, MigrationPreflight, MigrationReport,
    MigrationTarget, SecretMigrationPolicy,
};
pub use snapshot::{
    NormalizedWorkspaceSnapshot, PlaintextSecretRef, SecretScope, WorkspaceLeakItem,
    sanitize_archive_stem,
};

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::crypto::{
    AdminSigningKeyPair, CryptoError, HybridKemKeyPair, KEM_ALG_MLKEM768_X25519,
    PassphraseEnvelope, SIG_ALG_ML_DSA_65, create_passphrase_check, decode_b64, encode_b64,
    key_fingerprint, keystore::PublicIdentity, verify_ml_dsa_65, verify_passphrase_check,
};
use crate::model::{
    AppSettings, ClientCert, DnsSettings, HttpVersionPref, KeyValue, ListMergeMode, LlmContentMode,
    LlmViewMode, ProxySettings, RequestOptions, RequestSettings, TlsVersionPref, Ulid,
    merge_client_certs, merge_custom_ca_certs, merge_resolve_overrides, now_ms,
};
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
    #[error("Cannot remove the last remaining workspace admin")]
    CannotRemoveLastAdmin,
    #[error("Workspace passphrase is required for passphrase encryption mode")]
    PassphraseRequired,
    #[error("Incorrect workspace passphrase")]
    InvalidPassphrase,
    #[error("Directory does not contain an existing GetCat workspace: {0}")]
    NotAWorkspaceDirectory(PathBuf),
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_version: Option<HttpVersionPref>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_version: Option<TlsVersionPref>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_post_quantum: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<DnsSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_overrides: Option<Vec<KeyValue>>,
    #[serde(default, skip_serializing_if = "ListMergeMode::is_default")]
    pub resolve_overrides_mode: ListMergeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_content_mode: Option<LlmContentMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_view_mode: Option<LlmViewMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_parse_think_tags: Option<bool>,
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

/// Per-workspace encryption strategy selected at creation time (or changed by an admin).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceEncryptionMode {
    /// Post-quantum multi-recipient envelope (`ML-KEM-768 + X25519` + `ChaCha20-Poly1305`)
    /// with `ML-DSA-65` admin-signed security policy. Shared files never hold plaintext secrets.
    #[default]
    PostQuantumTeam,
    /// Shared team passphrase (`PBKDF2-HMAC-SHA256` + `ChaCha20-Poly1305`). Shared files never
    /// hold plaintext secrets; team secrets & optional E2EE sync use the shared workspace passphrase.
    Passphrase,
    /// Machine-local encryption only: shared files store secret placeholders only; each member's
    /// real secret values stay encrypted in their own `local-state/<id>/secrets.enc`.
    LocalOnly,
    /// Plaintext shared mode: secret values may be written directly to shared files (for demos or
    /// tiny trusted internal teams).
    Plaintext,
}

impl WorkspaceEncryptionMode {
    pub const ALL: [Self; 4] = [
        Self::PostQuantumTeam,
        Self::Passphrase,
        Self::LocalOnly,
        Self::Plaintext,
    ];

    /// Whether shared environment/global files must strip secret values before writing.
    pub const fn strips_shared_secrets(self) -> bool {
        !matches!(self, Self::Plaintext)
    }

    /// Whether team shared secrets (`secrets.shared.enc`) are supported in this mode.
    pub const fn supports_team_secrets(self) -> bool {
        matches!(self, Self::PostQuantumTeam | Self::Passphrase)
    }
}

/// Effective governance & decryption role of the current device in a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserWorkspaceRole {
    /// Device's `ML-DSA-65` key is in `security_policy.admins`.
    Admin,
    /// Device's `ML-KEM` key is in `security_policy.recipients` (can decrypt team secrets).
    AuthorizedMember,
    /// Encrypted team workspace where this device's key is not yet authorized.
    UnauthorizedMember,
    /// Unsigned/local/passphrase/plaintext workspace without explicit admin restrictions.
    LocalOwner,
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
    /// Explicit encryption mode; omitted for legacy policies (inferred from `encryption_enabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_mode: Option<WorkspaceEncryptionMode>,
    /// Verification check token encrypted with the workspace passphrase (when `Passphrase` mode is active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase_check: Option<PassphraseEnvelope>,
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
            encryption_mode: None,
            passphrase_check: None,
            kem_alg: default_kem_alg(),
            sig_alg: default_sig_alg(),
            admins: Vec::new(),
            recipients: Vec::new(),
        }
    }
}

impl WorkspaceSecurityPolicy {
    /// Returns the effective encryption mode, inferring cleanly from legacy fields when
    /// `encryption_mode` is absent.
    pub fn effective_encryption_mode(&self) -> WorkspaceEncryptionMode {
        if let Some(mode) = self.encryption_mode {
            return mode;
        }
        if !self.encryption_enabled || self.allow_plaintext_secrets {
            WorkspaceEncryptionMode::Plaintext
        } else if self.passphrase_check.is_some() {
            WorkspaceEncryptionMode::Passphrase
        } else if self.admins.is_empty() && self.recipients.is_empty() {
            WorkspaceEncryptionMode::LocalOnly
        } else {
            WorkspaceEncryptionMode::PostQuantumTeam
        }
    }

    /// Whether shared files must strip plaintext values of secret variables.
    pub fn strips_shared_secrets(&self) -> bool {
        self.effective_encryption_mode().strips_shared_secrets()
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
                encryption_mode: Some(WorkspaceEncryptionMode::PostQuantumTeam),
                passphrase_check: None,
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

    /// Creates a new workspace metadata document configured with explicit encryption mode,
    /// description, and optional passphrase / post-quantum signing keys.
    pub fn new_with_options(
        opts: &CreateWorkspaceOptions,
        admin_signing: Option<&AdminSigningKeyPair>,
        creator_kem: Option<&HybridKemKeyPair>,
    ) -> Result<Self, WorkspaceError> {
        let name = normalize_name(&opts.name)?;
        let id = Ulid::generate();
        let creator = if opts.creator_label.trim().is_empty() {
            "admin".to_string()
        } else {
            opts.creator_label.trim().to_string()
        };

        let passphrase_check = if opts.encryption_mode == WorkspaceEncryptionMode::Passphrase {
            let pass = opts
                .passphrase
                .as_deref()
                .filter(|p| !p.is_empty())
                .ok_or(WorkspaceError::PassphraseRequired)?;
            Some(create_passphrase_check(id, pass)?)
        } else {
            None
        };

        let encryption_enabled = opts.encryption_mode.strips_shared_secrets();
        let allow_plaintext_secrets = !encryption_enabled;

        let mut admins = Vec::new();
        let mut recipients = Vec::new();
        let mut signer_id = None;

        if let Some(sig) = admin_signing {
            let aid = Ulid::generate();
            admins.push(AdminIdentity {
                id: aid,
                label: creator.clone(),
                verify_key: sig.public_key_b64(),
                fingerprint: sig.fingerprint(),
            });
            signer_id = Some(aid);
        }
        if opts.encryption_mode == WorkspaceEncryptionMode::PostQuantumTeam
            && let Some(kem) = creator_kem
        {
            recipients.push(RecipientIdentity {
                id: Ulid::generate(),
                label: creator,
                kem_public_key: kem.public_key_b64(),
                fingerprint: kem.fingerprint(),
                role: RecipientRole::Member,
            });
        }

        let mut meta = Self {
            id,
            name,
            description: opts.description.trim().to_string(),
            default_request: WorkspaceRequestDefaults::default(),
            security_policy: WorkspaceSecurityPolicy {
                policy_version: 1,
                encryption_enabled,
                allow_plaintext_secrets,
                encryption_mode: Some(opts.encryption_mode),
                passphrase_check,
                kem_alg: KEM_ALG_MLKEM768_X25519.into(),
                sig_alg: SIG_ALG_ML_DSA_65.into(),
                admins,
                recipients,
            },
            policy_signature: None,
        };
        if let (Some(aid), Some(sig)) = (signer_id, admin_signing) {
            meta.sign_policy(aid, sig)?;
        }
        Ok(meta)
    }

    /// Evaluates the current device's effective role in this workspace from its cached public keys.
    pub fn role_for_identity(&self, pub_id: &PublicIdentity) -> UserWorkspaceRole {
        if self.security_policy.admins.is_empty() {
            return UserWorkspaceRole::LocalOwner;
        }
        if pub_id.admin_verify_key_b64.as_deref().is_some_and(|k| {
            self.security_policy
                .admins
                .iter()
                .any(|a| a.verify_key == k)
        }) {
            return UserWorkspaceRole::Admin;
        }
        if self.security_policy.effective_encryption_mode()
            == WorkspaceEncryptionMode::PostQuantumTeam
        {
            if pub_id.kem_public_key_b64.as_deref().is_some_and(|k| {
                self.security_policy
                    .recipients
                    .iter()
                    .any(|r| r.kem_public_key == k)
            }) {
                UserWorkspaceRole::AuthorizedMember
            } else {
                UserWorkspaceRole::UnauthorizedMember
            }
        } else {
            UserWorkspaceRole::AuthorizedMember
        }
    }

    /// Verifies `passphrase` against `security_policy.passphrase_check` (returns `true` if no
    /// check envelope is stored).
    pub fn verify_passphrase(&self, passphrase: &str) -> bool {
        match &self.security_policy.passphrase_check {
            Some(check) => verify_passphrase_check(check, self.id, passphrase),
            None => !passphrase.is_empty(),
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
        let mode = if enabled {
            WorkspaceEncryptionMode::PostQuantumTeam
        } else {
            WorkspaceEncryptionMode::Plaintext
        };
        self.set_encryption_mode(mode, None, Some(signing_key))
    }

    /// Switches workspace encryption mode (admin-only when admins exist). Re-signs the policy.
    pub fn set_encryption_mode(
        &mut self,
        mode: WorkspaceEncryptionMode,
        passphrase: Option<&str>,
        signing_key: Option<&AdminSigningKeyPair>,
    ) -> Result<(), WorkspaceError> {
        let admin_id = if !self.security_policy.admins.is_empty() {
            let key = signing_key.ok_or(WorkspaceError::AdminRequired)?;
            Some(
                self.admin_id_for_key(key)
                    .ok_or(WorkspaceError::AdminRequired)?,
            )
        } else {
            None
        };

        let check = if mode == WorkspaceEncryptionMode::Passphrase {
            if let Some(pass) = passphrase.filter(|p| !p.is_empty()) {
                Some(create_passphrase_check(self.id, pass)?)
            } else if self.security_policy.passphrase_check.is_some() {
                self.security_policy.passphrase_check.clone()
            } else {
                return Err(WorkspaceError::PassphraseRequired);
            }
        } else {
            None
        };

        let enabled = mode.strips_shared_secrets();
        self.security_policy.encryption_mode = Some(mode);
        self.security_policy.encryption_enabled = enabled;
        self.security_policy.allow_plaintext_secrets = !enabled;
        self.security_policy.passphrase_check = check;
        self.security_policy.policy_version += 1;
        if let (Some(aid), Some(key)) = (admin_id, signing_key) {
            self.sign_policy(aid, key)?;
        }
        Ok(())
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

    /// Removes an admin by ID (admin-only; refuses to remove the last remaining admin) and re-signs.
    pub fn remove_admin(
        &mut self,
        target_admin_id: Ulid,
        signing_key: &AdminSigningKeyPair,
    ) -> Result<bool, WorkspaceError> {
        let caller_id = self
            .admin_id_for_key(signing_key)
            .ok_or(WorkspaceError::AdminRequired)?;
        if self.security_policy.admins.len() <= 1 {
            return Err(WorkspaceError::CannotRemoveLastAdmin);
        }
        let before = self.security_policy.admins.len();
        self.security_policy
            .admins
            .retain(|a| a.id != target_admin_id);
        let removed = self.security_policy.admins.len() != before;
        if removed {
            // Re-sign with the caller (or ensure caller wasn't the one removed).
            let signer = if caller_id == target_admin_id {
                return Err(WorkspaceError::AdminRequired);
            } else {
                caller_id
            };
            self.security_policy.policy_version += 1;
            self.sign_policy(signer, signing_key)?;
        }
        Ok(removed)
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
    #[serde(default, skip_serializing_if = "ListMergeMode::is_default")]
    pub client_certs_mode: ListMergeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_ca_certs: Option<Vec<PathBuf>>,
    #[serde(default, skip_serializing_if = "ListMergeMode::is_default")]
    pub custom_ca_certs_mode: ListMergeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_overrides: Option<Vec<KeyValue>>,
    #[serde(default, skip_serializing_if = "ListMergeMode::is_default")]
    pub resolve_overrides_mode: ListMergeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<DnsSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_redirects: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_redirects: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_version: Option<HttpVersionPref>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_version: Option<TlsVersionPref>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_post_quantum: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_content_mode: Option<LlmContentMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_view_mode: Option<LlmViewMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_parse_think_tags: Option<bool>,
}

/// Which configuration tier provided the effective value of a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingSource {
    Global,
    WorkspaceShared,
    WorkspaceLocal,
    Request,
}

/// Resolved LLM response presentation preferences across Global → Workspace → Request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveLlmSettings {
    pub content_mode: LlmContentMode,
    pub view_mode: LlmViewMode,
    pub parse_think_tags: bool,
}

/// Per-field winning tier for effective network & request settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveConfigSources {
    pub dns: SettingSource,
    pub resolve_overrides: SettingSource,
    pub proxy: SettingSource,
    pub http_version: SettingSource,
    pub tls_version: SettingSource,
    pub verify_tls: SettingSource,
    pub disable_post_quantum: SettingSource,
    pub client_certs: SettingSource,
    pub custom_ca_certs: SettingSource,
    pub timeout_secs: SettingSource,
    pub follow_redirects: SettingSource,
    pub max_redirects: SettingSource,
    pub cookies_enabled: SettingSource,
    pub llm_content_mode: SettingSource,
    pub llm_view_mode: SettingSource,
    pub llm_parse_think_tags: SettingSource,
}

impl Default for EffectiveConfigSources {
    fn default() -> Self {
        Self {
            dns: SettingSource::Global,
            resolve_overrides: SettingSource::Global,
            proxy: SettingSource::Global,
            http_version: SettingSource::Global,
            tls_version: SettingSource::Global,
            verify_tls: SettingSource::Global,
            disable_post_quantum: SettingSource::Global,
            client_certs: SettingSource::Global,
            custom_ca_certs: SettingSource::Global,
            timeout_secs: SettingSource::Global,
            follow_redirects: SettingSource::Global,
            max_redirects: SettingSource::Global,
            cookies_enabled: SettingSource::Global,
            llm_content_mode: SettingSource::Global,
            llm_view_mode: SettingSource::Global,
            llm_parse_think_tags: SettingSource::Global,
        }
    }
}

/// Fully resolved settings (values + per-field provenance) at either the workspace or request tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveRequestConfig {
    pub request: RequestSettings,
    pub llm: EffectiveLlmSettings,
    pub sources: EffectiveConfigSources,
}

impl EffectiveRequestConfig {
    /// Resolves effective settings for a workspace:
    /// `Global AppSettings` → `Workspace Shared Defaults` → `Workspace Machine-Local Overrides`.
    pub fn resolve_workspace(
        app: &AppSettings,
        shared_defaults: Option<&WorkspaceRequestDefaults>,
        local_overrides: &WorkspaceOverrides,
    ) -> Self {
        let mut request = app.request.clone();
        let mut llm = EffectiveLlmSettings {
            content_mode: app.llm_content_mode,
            view_mode: app.llm_view_mode,
            parse_think_tags: app.llm_parse_think_tags,
        };
        let mut sources = EffectiveConfigSources::default();

        if let Some(def) = shared_defaults {
            if let Some(v) = def.http_version {
                request.http_version = v;
                sources.http_version = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.tls_version {
                request.tls_version = v;
                sources.tls_version = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.disable_post_quantum {
                request.disable_post_quantum = v;
                sources.disable_post_quantum = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.timeout_secs {
                request.timeout_secs = v;
                sources.timeout_secs = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.follow_redirects {
                request.follow_redirects = v;
                sources.follow_redirects = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.max_redirects {
                request.max_redirects = v;
                sources.max_redirects = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.cookies_enabled {
                request.cookies_enabled = v;
                sources.cookies_enabled = SettingSource::WorkspaceShared;
            }
            if let Some(ref dns) = def.dns {
                request.dns = dns.clone();
                sources.dns = SettingSource::WorkspaceShared;
            }
            if let Some(ref overrides) = def.resolve_overrides {
                request.resolve_overrides = merge_resolve_overrides(
                    &request.resolve_overrides,
                    def.resolve_overrides_mode,
                    overrides,
                );
                sources.resolve_overrides = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.llm_content_mode {
                llm.content_mode = v;
                sources.llm_content_mode = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.llm_view_mode {
                llm.view_mode = v;
                sources.llm_view_mode = SettingSource::WorkspaceShared;
            }
            if let Some(v) = def.llm_parse_think_tags {
                llm.parse_think_tags = v;
                sources.llm_parse_think_tags = SettingSource::WorkspaceShared;
            }
        }

        if let Some(ref proxy) = local_overrides.proxy {
            request.proxy = proxy.clone();
            sources.proxy = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.verify_tls {
            request.verify_tls = v;
            sources.verify_tls = SettingSource::WorkspaceLocal;
        }
        if let Some(ref certs) = local_overrides.client_certs {
            request.client_certs = merge_client_certs(
                &request.client_certs,
                local_overrides.client_certs_mode,
                certs,
            );
            sources.client_certs = SettingSource::WorkspaceLocal;
        }
        if let Some(ref cas) = local_overrides.custom_ca_certs {
            request.custom_ca_certs = merge_custom_ca_certs(
                &request.custom_ca_certs,
                local_overrides.custom_ca_certs_mode,
                cas,
            );
            sources.custom_ca_certs = SettingSource::WorkspaceLocal;
        }
        if let Some(ref overrides) = local_overrides.resolve_overrides {
            request.resolve_overrides = merge_resolve_overrides(
                &request.resolve_overrides,
                local_overrides.resolve_overrides_mode,
                overrides,
            );
            sources.resolve_overrides = SettingSource::WorkspaceLocal;
        }
        if let Some(ref dns) = local_overrides.dns {
            request.dns = dns.clone();
            sources.dns = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.http_version {
            request.http_version = v;
            sources.http_version = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.tls_version {
            request.tls_version = v;
            sources.tls_version = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.disable_post_quantum {
            request.disable_post_quantum = v;
            sources.disable_post_quantum = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.timeout_secs {
            request.timeout_secs = v;
            sources.timeout_secs = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.follow_redirects {
            request.follow_redirects = v;
            sources.follow_redirects = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.max_redirects {
            request.max_redirects = v;
            sources.max_redirects = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.cookies_enabled {
            request.cookies_enabled = v;
            sources.cookies_enabled = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.llm_content_mode {
            llm.content_mode = v;
            sources.llm_content_mode = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.llm_view_mode {
            llm.view_mode = v;
            sources.llm_view_mode = SettingSource::WorkspaceLocal;
        }
        if let Some(v) = local_overrides.llm_parse_think_tags {
            llm.parse_think_tags = v;
            sources.llm_parse_think_tags = SettingSource::WorkspaceLocal;
        }

        Self {
            request,
            llm,
            sources,
        }
    }

    /// Layers per-request [`RequestOptions`] overrides on top of this workspace config.
    pub fn with_request_options(&self, options: &RequestOptions) -> Self {
        let mut out = self.clone();

        if !options.dns.is_default() {
            out.request.dns = options.dns.resolve_against(&self.request.dns);
            out.sources.dns = SettingSource::Request;
        }
        if let Some(ref overrides) = options.resolve_overrides {
            out.request.resolve_overrides = merge_resolve_overrides(
                &self.request.resolve_overrides,
                options.resolve_overrides_mode,
                overrides,
            );
            out.sources.resolve_overrides = SettingSource::Request;
        }
        if let Some(ref proxy) = options.proxy {
            out.request.proxy = proxy.clone();
            out.sources.proxy = SettingSource::Request;
        }
        if options.http_version != HttpVersionPref::Auto {
            out.request.http_version = options.http_version;
            out.sources.http_version = SettingSource::Request;
        }
        if options.tls_version != TlsVersionPref::Auto {
            out.request.tls_version = options.tls_version;
            out.sources.tls_version = SettingSource::Request;
        }
        if let Some(v) = options.verify_tls {
            out.request.verify_tls = v;
            out.sources.verify_tls = SettingSource::Request;
        }
        if let Some(v) = options.effective_disable_pq_override() {
            out.request.disable_post_quantum = v;
            out.sources.disable_post_quantum = SettingSource::Request;
        }
        if let Some(v) = options.timeout_secs {
            out.request.timeout_secs = v;
            out.sources.timeout_secs = SettingSource::Request;
        }
        if let Some(v) = options.follow_redirects {
            out.request.follow_redirects = v;
            out.sources.follow_redirects = SettingSource::Request;
        }
        if let Some(v) = options.max_redirects {
            out.request.max_redirects = v;
            out.sources.max_redirects = SettingSource::Request;
        }
        if let Some(v) = options.effective_cookies_override() {
            out.request.cookies_enabled = v;
            out.sources.cookies_enabled = SettingSource::Request;
        }
        if let Some(v) = options.llm_content_mode {
            out.llm.content_mode = v;
            out.sources.llm_content_mode = SettingSource::Request;
        }
        if let Some(v) = options.llm_view_mode {
            out.llm.view_mode = v;
            out.sources.llm_view_mode = SettingSource::Request;
        }
        if let Some(v) = options.llm_parse_think_tags {
            out.llm.parse_think_tags = v;
            out.sources.llm_parse_think_tags = SettingSource::Request;
        }

        out
    }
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
        let app = AppSettings {
            request: base.clone(),
            ..AppSettings::default()
        };
        EffectiveRequestConfig::resolve_workspace(&app, shared_defaults, self).request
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

/// Options passed when creating a new managed or external workspace.
#[derive(Clone, PartialEq, Eq)]
pub struct CreateWorkspaceOptions {
    pub name: String,
    pub description: String,
    pub color: Option<String>,
    pub creator_label: String,
    pub encryption_mode: WorkspaceEncryptionMode,
    pub passphrase: Option<String>,
}

impl std::fmt::Debug for CreateWorkspaceOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateWorkspaceOptions")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("color", &self.color)
            .field("creator_label", &self.creator_label)
            .field("encryption_mode", &self.encryption_mode)
            .field(
                "passphrase",
                &self.passphrase.as_deref().map(crate::model::redact_secret),
            )
            .finish()
    }
}

impl Default for CreateWorkspaceOptions {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            color: None,
            creator_label: "admin".into(),
            encryption_mode: WorkspaceEncryptionMode::PostQuantumTeam,
            passphrase: None,
        }
    }
}

/// How to handle opening a directory whose `workspace.meta.json` ID already exists in `workspaces.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DuplicateStrategy {
    /// Update the existing registry entry's path to point here (preserves local history, drafts, secrets).
    #[default]
    RelinkExisting,
    /// Mount as an independent copy with a fresh `local_state_id` (e.g. second `git worktree`).
    OpenAsIndependentCopy,
}

/// Options passed when mounting an existing external workspace directory after read-only inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenExternalOptions {
    pub dir: PathBuf,
    pub display_name: Option<String>,
    pub color: Option<String>,
    pub read_only: bool,
    pub duplicate_strategy: DuplicateStrategy,
}

/// Classification of an inspected directory on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectedDirKind {
    /// Directory contains a valid `workspace.meta.json`.
    Workspace(Box<WorkspaceMeta>),
    /// Directory has legacy GetCat data (`collections.json`, `requests/`, etc.) without `workspace.meta.json`.
    LegacyData { guessed_name: String },
    /// Directory has no recognizable GetCat workspace files.
    EmptyOrUnknown,
}

/// Existing workspace entry matching the same `workspace.meta.json` ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateWorkspaceInfo {
    pub existing_local_state_id: Ulid,
    pub existing_name: String,
    pub existing_path: PathBuf,
}

/// Strictly read-only inspection result for an existing external directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInspection {
    pub path: PathBuf,
    pub kind: InspectedDirKind,
    pub encryption_mode: WorkspaceEncryptionMode,
    pub policy_verification: PolicyVerification,
    pub user_role: UserWorkspaceRole,
    pub writable: bool,
    pub git_branch: Option<String>,
    pub request_count: usize,
    pub environment_count: usize,
    pub folder_count: usize,
    pub has_shared_secrets_file: bool,
    pub duplicate_of: Option<DuplicateWorkspaceInfo>,
}

/// On-disk snapshot of any registered workspace (active or inactive) for detail views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceEntrySnapshot {
    pub entry: WorkspaceEntry,
    pub shared_root: PathBuf,
    pub local_root: PathBuf,
    pub dir_exists: bool,
    pub writable: bool,
    pub meta: Option<WorkspaceMeta>,
    pub encryption_mode: WorkspaceEncryptionMode,
    pub policy_verification: PolicyVerification,
    pub user_role: UserWorkspaceRole,
    pub overrides: WorkspaceOverrides,
    pub git_branch: Option<String>,
    pub has_gitignore: bool,
    pub is_git_repo: bool,
    pub has_local_secrets_file: bool,
    pub has_shared_secrets_file: bool,
    pub request_count: usize,
    pub environment_count: usize,
    pub folder_count: usize,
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

    /// Creates a new managed workspace under `<app_root>/workspaces/<id>/` with full options.
    pub fn create_managed_with_options(
        &self,
        registry: &mut WorkspaceRegistry,
        opts: &CreateWorkspaceOptions,
        admin_signing: Option<&AdminSigningKeyPair>,
        creator_kem: Option<&HybridKemKeyPair>,
    ) -> Result<(WorkspaceEntry, WorkspaceMeta), WorkspaceError> {
        let meta = WorkspaceMeta::new_with_options(opts, admin_signing, creator_kem)?;
        let entry = WorkspaceEntry {
            local_state_id: meta.id,
            workspace_id: meta.id,
            name: meta.name.clone(),
            color: opts
                .color
                .clone()
                .or_else(|| Some(next_color(registry.workspaces.len()))),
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
        Ok((entry, meta))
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

    /// Creates a new external folder-backed workspace at `dir` with full options.
    pub fn create_external_with_options(
        &self,
        registry: &mut WorkspaceRegistry,
        dir: &Path,
        opts: &CreateWorkspaceOptions,
        admin_signing: Option<&AdminSigningKeyPair>,
        creator_kem: Option<&HybridKemKeyPair>,
    ) -> Result<(WorkspaceEntry, WorkspaceMeta), WorkspaceError> {
        let name = normalize_name(&opts.name)?;
        fs::create_dir_all(dir)?;
        let dir = fs::canonicalize(dir)?;
        if has_shared_workspace_data(&dir) {
            return Err(WorkspaceError::TargetNotEmpty(dir));
        }
        let mut normalized_opts = opts.clone();
        normalized_opts.name = name;
        let meta = WorkspaceMeta::new_with_options(&normalized_opts, admin_signing, creator_kem)?;
        let sync = if git::detect_git_root(&dir).is_some() {
            WorkspaceSyncConfig::GitWatch
        } else {
            WorkspaceSyncConfig::None
        };
        let entry = WorkspaceEntry {
            local_state_id: meta.id,
            workspace_id: meta.id,
            name: meta.name.clone(),
            color: opts
                .color
                .clone()
                .or_else(|| Some(next_color(registry.workspaces.len()))),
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
        Ok((entry, meta))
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

    /// Performs a strictly read-only inspection of `dir` without creating or modifying any files.
    ///
    /// Reads `workspace.meta.json` (if present), verifies its `ML-DSA-65` policy signature,
    /// identifies the encryption mode, evaluates the current device's role against `public_identity`,
    /// checks filesystem write permission, counts entities, and checks for duplicate workspace IDs.
    pub fn inspect_external_dir(
        &self,
        registry: &WorkspaceRegistry,
        dir: &Path,
        public_identity: &PublicIdentity,
    ) -> Result<WorkspaceInspection, WorkspaceError> {
        if !dir.is_dir() {
            return Err(WorkspaceError::MissingDirectory(dir.to_path_buf()));
        }
        let dir = fs::canonicalize(dir)?;
        let writable = dir_is_writable(&dir);
        let git_branch = git::current_git_branch(&dir);
        let (request_count, environment_count, folder_count) = count_workspace_entities(&dir);
        let has_shared_secrets_file = dir.join(SECRETS_SHARED_FILE).is_file();

        let meta_path = dir.join(WORKSPACE_META_FILE);
        match fs::read(&meta_path) {
            Ok(bytes) => {
                let meta = decode::<WorkspaceMeta>(&bytes)?;
                let encryption_mode = meta.security_policy.effective_encryption_mode();
                let policy_verification = meta.verify_policy();
                let user_role = meta.role_for_identity(public_identity);
                let duplicate_of = registry
                    .find_by_workspace_id(meta.id)
                    .filter(|w| w.shared_root(&self.app_root) != dir)
                    .map(|w| DuplicateWorkspaceInfo {
                        existing_local_state_id: w.local_state_id,
                        existing_name: w.name.clone(),
                        existing_path: w.shared_root(&self.app_root),
                    });
                Ok(WorkspaceInspection {
                    path: dir,
                    kind: InspectedDirKind::Workspace(Box::new(meta)),
                    encryption_mode,
                    policy_verification,
                    user_role,
                    writable,
                    git_branch,
                    request_count,
                    environment_count,
                    folder_count,
                    has_shared_secrets_file,
                    duplicate_of,
                })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let guessed_name = dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Workspace")
                    .to_string();
                let kind = if has_shared_workspace_data(&dir) {
                    InspectedDirKind::LegacyData { guessed_name }
                } else {
                    InspectedDirKind::EmptyOrUnknown
                };
                Ok(WorkspaceInspection {
                    path: dir,
                    kind,
                    encryption_mode: WorkspaceEncryptionMode::LocalOnly,
                    policy_verification: PolicyVerification::Unsigned,
                    user_role: UserWorkspaceRole::LocalOwner,
                    writable,
                    git_branch,
                    request_count,
                    environment_count,
                    folder_count,
                    has_shared_secrets_file,
                    duplicate_of: None,
                })
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Opens an existing external workspace directory after inspection, without mutating files in
    /// the external directory and honoring the caller's duplicate strategy, alias, color, and read-only flag.
    pub fn open_external_with_options(
        &self,
        registry: &mut WorkspaceRegistry,
        opts: &OpenExternalOptions,
    ) -> Result<WorkspaceEntry, WorkspaceError> {
        if !opts.dir.is_dir() {
            return Err(WorkspaceError::MissingDirectory(opts.dir.clone()));
        }
        let dir = fs::canonicalize(&opts.dir)?;

        // Already registered at this exact path: update local preferences if needed and return.
        if let Some(slot) = registry
            .workspaces
            .iter_mut()
            .find(|w| w.shared_root(&self.app_root) == dir)
        {
            if let Some(ref alias) = opts.display_name
                && !alias.trim().is_empty()
            {
                slot.name = alias.trim().to_string();
            }
            if opts.color.is_some() {
                slot.color = opts.color.clone();
            }
            slot.read_only = opts.read_only;
            slot.last_opened_at = now_ms();
            let entry = slot.clone();
            registry.active_workspace_id = Some(entry.local_state_id);
            self.save_registry(registry)?;
            return Ok(entry);
        }

        let meta_path = dir.join(WORKSPACE_META_FILE);
        let (workspace_id, default_name) = match fs::read(&meta_path) {
            Ok(bytes) => {
                let meta = decode::<WorkspaceMeta>(&bytes)?;
                (meta.id, meta.name)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !has_shared_workspace_data(&dir) {
                    return Err(WorkspaceError::NotAWorkspaceDirectory(dir));
                }
                let fallback_name = dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Workspace")
                    .to_string();
                // Do not write `workspace.meta.json` into the external directory when opening;
                // keep the existing directory untouched.
                (Ulid::generate(), fallback_name)
            }
            Err(e) => return Err(e.into()),
        };

        let display_name = opts
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or(default_name);

        // Handle duplicate workspace_id according to user's chosen strategy.
        if let Some(existing_id) = registry
            .find_by_workspace_id(workspace_id)
            .map(|w| w.local_state_id)
            && opts.duplicate_strategy == DuplicateStrategy::RelinkExisting
        {
            let slot = registry
                .get_mut(existing_id)
                .ok_or(WorkspaceError::NotFound(existing_id))?;
            slot.storage = WorkspaceStorage::External { path: dir.clone() };
            slot.name = display_name;
            if opts.color.is_some() {
                slot.color = opts.color.clone();
            }
            slot.read_only = opts.read_only;
            if git::detect_git_root(&dir).is_some()
                && matches!(slot.sync, WorkspaceSyncConfig::None)
            {
                slot.sync = WorkspaceSyncConfig::GitWatch;
            }
            slot.last_opened_at = now_ms();
            let entry = slot.clone();
            registry.active_workspace_id = Some(entry.local_state_id);
            self.save_registry(registry)?;
            return Ok(entry);
        }

        let local_state_id = if registry.get(workspace_id).is_some() {
            Ulid::generate()
        } else {
            workspace_id
        };
        let sync = if git::detect_git_root(&dir).is_some() {
            WorkspaceSyncConfig::GitWatch
        } else {
            WorkspaceSyncConfig::None
        };
        let entry = WorkspaceEntry {
            local_state_id,
            workspace_id,
            name: display_name,
            color: opts
                .color
                .clone()
                .or_else(|| Some(next_color(registry.workspaces.len()))),
            storage: WorkspaceStorage::External { path: dir },
            sync,
            read_only: opts.read_only,
            is_default: false,
            last_opened_at: now_ms(),
        };
        let layout = entry.layout(&self.app_root);
        let _ = fs::create_dir_all(layout.local_root());
        registry.active_workspace_id = Some(entry.local_state_id);
        registry.workspaces.push(entry.clone());
        self.save_registry(registry)?;
        Ok(entry)
    }

    /// Registers a new managed or external workspace pre-bound to a remote sync backend (for
    /// joining an existing remote OSS/S3/WebDAV workspace). Does not overwrite existing metadata
    /// when `remote_meta` is supplied.
    #[allow(clippy::too_many_arguments)]
    pub fn register_remote_workspace(
        &self,
        registry: &mut WorkspaceRegistry,
        name: &str,
        color: Option<String>,
        external_dir: Option<&Path>,
        sync_config: SyncConfig,
        remote_meta: Option<&WorkspaceMeta>,
        read_only: bool,
    ) -> Result<WorkspaceEntry, WorkspaceError> {
        let name = normalize_name(name)?;
        let workspace_id = remote_meta.map(|m| m.id).unwrap_or_else(Ulid::generate);
        let local_state_id = if registry.get(workspace_id).is_some() {
            Ulid::generate()
        } else {
            workspace_id
        };
        let storage = match external_dir {
            Some(dir) => {
                fs::create_dir_all(dir)?;
                WorkspaceStorage::External {
                    path: fs::canonicalize(dir)?,
                }
            }
            None => WorkspaceStorage::Managed,
        };
        let entry = WorkspaceEntry {
            local_state_id,
            workspace_id,
            name,
            color: color.or_else(|| Some(next_color(registry.workspaces.len()))),
            storage,
            sync: WorkspaceSyncConfig::Remote(sync_config),
            read_only,
            is_default: false,
            last_opened_at: now_ms(),
        };
        let layout = entry.layout(&self.app_root);
        layout.ensure()?;
        if let Some(meta) = remote_meta {
            let meta_bytes = encode(meta)?;
            if layout.is_external() {
                write_atomic_user(&layout.workspace_meta_path(), &meta_bytes)?;
            } else {
                write_atomic(&layout.workspace_meta_path(), &meta_bytes)?;
            }
        }
        registry.active_workspace_id = Some(entry.local_state_id);
        registry.workspaces.push(entry.clone());
        self.save_registry(registry)?;
        Ok(entry)
    }

    /// Reads an on-disk snapshot of any registered workspace (active or inactive) without changing
    /// the active workspace session.
    pub fn load_entry_snapshot(
        &self,
        entry: &WorkspaceEntry,
        public_identity: &PublicIdentity,
    ) -> WorkspaceEntrySnapshot {
        let shared_root = entry.shared_root(&self.app_root);
        let local_root = entry.local_root(&self.app_root);
        let layout = entry.layout(&self.app_root);
        let dir_exists = shared_root.is_dir();
        let writable = dir_exists && dir_is_writable(&shared_root);

        let meta = fs::read(layout.workspace_meta_path())
            .ok()
            .and_then(|bytes| decode::<WorkspaceMeta>(&bytes).ok());
        let (encryption_mode, policy_verification, user_role) = match &meta {
            Some(m) => (
                m.security_policy.effective_encryption_mode(),
                m.verify_policy(),
                m.role_for_identity(public_identity),
            ),
            None => (
                WorkspaceEncryptionMode::LocalOnly,
                PolicyVerification::Unsigned,
                UserWorkspaceRole::LocalOwner,
            ),
        };
        let overrides = fs::read(layout.workspace_overrides_path())
            .ok()
            .and_then(|bytes| decode::<WorkspaceOverrides>(&bytes).ok())
            .unwrap_or_default();
        let git_branch = if dir_exists {
            git::current_git_branch(&shared_root)
        } else {
            None
        };
        let is_git_repo = dir_exists && git::detect_git_root(&shared_root).is_some();
        let has_gitignore = dir_exists && shared_root.join(".gitignore").is_file();
        let has_local_secrets_file = layout.secrets_local_path().is_file();
        let has_shared_secrets_file = layout.secrets_shared_path().is_file();
        let (request_count, environment_count, folder_count) = if dir_exists {
            count_workspace_entities(&shared_root)
        } else {
            (0, 0, 0)
        };

        WorkspaceEntrySnapshot {
            entry: entry.clone(),
            shared_root,
            local_root,
            dir_exists,
            writable,
            meta,
            encryption_mode,
            policy_verification,
            user_role,
            overrides,
            git_branch,
            has_gitignore,
            is_git_repo,
            has_local_secrets_file,
            has_shared_secrets_file,
            request_count,
            environment_count,
            folder_count,
        }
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

pub(crate) fn normalize_name(name: &str) -> Result<String, WorkspaceError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(WorkspaceError::EmptyName);
    }
    Ok(trimmed.to_string())
}

pub(crate) fn next_color(count: usize) -> String {
    WORKSPACE_COLORS[count % WORKSPACE_COLORS.len()].to_string()
}

/// Checks whether `dir` is writable by the current process without creating any files.
fn dir_is_writable(dir: &Path) -> bool {
    let Ok(meta) = fs::metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.permissions().readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: `c_path` is a valid NUL-terminated path passed to POSIX `access(2)`.
            return unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 };
        }
    }
    true
}

fn count_json_files(dir: &Path) -> usize {
    fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let p = e.path();
                    p.is_file() && p.extension().is_some_and(|ext| ext == "json")
                })
                .count()
        })
        .unwrap_or(0)
}

fn count_workspace_entities(dir: &Path) -> (usize, usize, usize) {
    let reqs = count_json_files(&dir.join(REQUESTS_DIR));
    let envs = count_json_files(&dir.join(ENVIRONMENTS_DIR));
    let folders = count_json_files(&dir.join(FOLDERS_DIR));
    (reqs, envs, folders)
}

pub(crate) fn has_shared_workspace_data(dir: &Path) -> bool {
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

    #[test]
    fn four_encryption_modes_and_read_only_inspection_detect_roles_and_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let mgr = WorkspaceManager::new(app_root.clone());
        let mut reg = mgr.load_or_init().unwrap();

        let alice_sig = AdminSigningKeyPair::generate().unwrap();
        let alice_kem = HybridKemKeyPair::generate().unwrap();
        let bob_kem = HybridKemKeyPair::generate().unwrap();
        let carol_kem = HybridKemKeyPair::generate().unwrap();

        let alice_pub = PublicIdentity {
            kem_public_key_b64: Some(alice_kem.public_key_b64()),
            kem_fingerprint: Some(alice_kem.fingerprint()),
            admin_verify_key_b64: Some(alice_sig.public_key_b64()),
            admin_fingerprint: Some(alice_sig.fingerprint()),
        };
        let bob_pub = PublicIdentity {
            kem_public_key_b64: Some(bob_kem.public_key_b64()),
            kem_fingerprint: Some(bob_kem.fingerprint()),
            admin_verify_key_b64: None,
            admin_fingerprint: None,
        };
        let carol_pub = PublicIdentity {
            kem_public_key_b64: Some(carol_kem.public_key_b64()),
            kem_fingerprint: Some(carol_kem.fingerprint()),
            admin_verify_key_b64: None,
            admin_fingerprint: None,
        };

        // 1. Passphrase mode requires a passphrase and verifies it cleanly.
        let bad_pass = CreateWorkspaceOptions {
            name: "NoPass".into(),
            encryption_mode: WorkspaceEncryptionMode::Passphrase,
            passphrase: None,
            ..Default::default()
        };
        assert!(matches!(
            mgr.create_managed_with_options(&mut reg, &bad_pass, None, None),
            Err(WorkspaceError::PassphraseRequired)
        ));
        let pass_opts = CreateWorkspaceOptions {
            name: "PassTeam".into(),
            description: "Shared passphrase workspace".into(),
            encryption_mode: WorkspaceEncryptionMode::Passphrase,
            passphrase: Some("hunter2-team".into()),
            ..Default::default()
        };
        let (pass_entry, pass_meta) = mgr
            .create_managed_with_options(&mut reg, &pass_opts, Some(&alice_sig), Some(&alice_kem))
            .unwrap();
        assert_eq!(
            pass_meta.security_policy.effective_encryption_mode(),
            WorkspaceEncryptionMode::Passphrase
        );
        assert!(pass_meta.verify_passphrase("hunter2-team"));
        assert!(!pass_meta.verify_passphrase("wrong"));
        assert_eq!(pass_meta.verify_policy(), PolicyVerification::Valid);

        // 2. LocalOnly & Plaintext modes set expected secret-stripping behavior.
        let local_opts = CreateWorkspaceOptions {
            name: "LocalOnlyWS".into(),
            encryption_mode: WorkspaceEncryptionMode::LocalOnly,
            ..Default::default()
        };
        let (_, local_meta) = mgr
            .create_managed_with_options(&mut reg, &local_opts, None, None)
            .unwrap();
        assert_eq!(
            local_meta.security_policy.effective_encryption_mode(),
            WorkspaceEncryptionMode::LocalOnly
        );
        assert!(local_meta.security_policy.strips_shared_secrets());

        let plain_opts = CreateWorkspaceOptions {
            name: "PlainWS".into(),
            encryption_mode: WorkspaceEncryptionMode::Plaintext,
            ..Default::default()
        };
        let (_, plain_meta) = mgr
            .create_managed_with_options(&mut reg, &plain_opts, None, None)
            .unwrap();
        assert_eq!(
            plain_meta.security_policy.effective_encryption_mode(),
            WorkspaceEncryptionMode::Plaintext
        );
        assert!(!plain_meta.security_policy.strips_shared_secrets());

        // 3. PostQuantumTeam external workspace + read-only inspection for Admin / Authorized / Unauthorized.
        let pq_dir = dir.path().join("pq-ws");
        let pq_opts = CreateWorkspaceOptions {
            name: "PQ Team".into(),
            description: "Production gateway".into(),
            creator_label: "Alice".into(),
            encryption_mode: WorkspaceEncryptionMode::PostQuantumTeam,
            ..Default::default()
        };
        let (pq_entry, mut pq_meta) = mgr
            .create_external_with_options(
                &mut reg,
                &pq_dir,
                &pq_opts,
                Some(&alice_sig),
                Some(&alice_kem),
            )
            .unwrap();
        pq_meta
            .add_recipient(
                "Bob",
                &bob_kem.public_key_b64(),
                RecipientRole::Member,
                &alice_sig,
            )
            .unwrap();
        write_atomic_user(
            &pq_dir.join(WORKSPACE_META_FILE),
            &encode(&pq_meta).unwrap(),
        )
        .unwrap();

        let insp_alice = mgr.inspect_external_dir(&reg, &pq_dir, &alice_pub).unwrap();
        assert_eq!(insp_alice.user_role, UserWorkspaceRole::Admin);
        assert_eq!(insp_alice.policy_verification, PolicyVerification::Valid);
        assert_eq!(
            insp_alice.encryption_mode,
            WorkspaceEncryptionMode::PostQuantumTeam
        );
        assert!(insp_alice.writable);
        assert!(insp_alice.duplicate_of.is_none());

        let insp_bob = mgr.inspect_external_dir(&reg, &pq_dir, &bob_pub).unwrap();
        assert_eq!(insp_bob.user_role, UserWorkspaceRole::AuthorizedMember);

        let insp_carol = mgr.inspect_external_dir(&reg, &pq_dir, &carol_pub).unwrap();
        assert_eq!(insp_carol.user_role, UserWorkspaceRole::UnauthorizedMember);

        // 4. Inspecting an empty directory is strictly read-only and never writes workspace.meta.json.
        let empty_dir = dir.path().join("empty-dir");
        fs::create_dir_all(&empty_dir).unwrap();
        let insp_empty = mgr
            .inspect_external_dir(&reg, &empty_dir, &alice_pub)
            .unwrap();
        assert_eq!(insp_empty.kind, InspectedDirKind::EmptyOrUnknown);
        assert!(!empty_dir.join(WORKSPACE_META_FILE).exists());
        assert!(matches!(
            mgr.open_external_with_options(
                &mut reg,
                &OpenExternalOptions {
                    dir: empty_dir.clone(),
                    display_name: None,
                    color: None,
                    read_only: false,
                    duplicate_strategy: DuplicateStrategy::RelinkExisting,
                }
            ),
            Err(WorkspaceError::NotAWorkspaceDirectory(_))
        ));

        // 5. Duplicate workspace ID detection & RelinkExisting vs OpenAsIndependentCopy.
        let clone_dir = dir.path().join("pq-ws-clone");
        copy_shared_files(&pq_dir, &clone_dir).unwrap();
        let insp_dup = mgr
            .inspect_external_dir(&reg, &clone_dir, &alice_pub)
            .unwrap();
        assert_eq!(
            insp_dup
                .duplicate_of
                .as_ref()
                .unwrap()
                .existing_local_state_id,
            pq_entry.local_state_id
        );

        let copy_entry = mgr
            .open_external_with_options(
                &mut reg,
                &OpenExternalOptions {
                    dir: clone_dir.clone(),
                    display_name: Some("PQ Team (Copy)".into()),
                    color: Some("#10B981".into()),
                    read_only: true,
                    duplicate_strategy: DuplicateStrategy::OpenAsIndependentCopy,
                },
            )
            .unwrap();
        assert_ne!(copy_entry.local_state_id, pq_entry.local_state_id);
        assert_eq!(copy_entry.workspace_id, pq_entry.workspace_id);
        assert_eq!(copy_entry.name, "PQ Team (Copy)");
        assert!(copy_entry.read_only);

        // 6. Snapshot works for inactive workspaces too.
        let snap = mgr.load_entry_snapshot(&pass_entry, &alice_pub);
        assert_eq!(snap.encryption_mode, WorkspaceEncryptionMode::Passphrase);
        assert_eq!(snap.user_role, UserWorkspaceRole::Admin);
        assert!(snap.dir_exists);
    }

    #[test]
    fn default_creator_label_is_admin() {
        assert_eq!(CreateWorkspaceOptions::default().creator_label, "admin");
        let opts = CreateWorkspaceOptions {
            name: "My WS".into(),
            creator_label: "   ".into(),
            encryption_mode: WorkspaceEncryptionMode::PostQuantumTeam,
            ..Default::default()
        };
        let sig = AdminSigningKeyPair::generate().unwrap();
        let kem = HybridKemKeyPair::generate().unwrap();
        let meta = WorkspaceMeta::new_with_options(&opts, Some(&sig), Some(&kem)).unwrap();
        assert_eq!(meta.security_policy.admins[0].label, "admin");
        assert_eq!(meta.security_policy.recipients[0].label, "admin");
    }

    #[test]
    fn workspace_request_defaults_headers_roundtrip_and_preserve_signature() {
        let legacy_json = r#"{"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","name":"Legacy"}"#;
        let legacy: WorkspaceMeta = serde_json::from_str(legacy_json).unwrap();
        assert!(legacy.default_request.headers.is_empty());
        assert!(legacy.default_request.is_empty());
        let encoded_empty = String::from_utf8(encode(&legacy).unwrap()).unwrap();
        assert!(
            !encoded_empty.contains("default_request"),
            "{encoded_empty}"
        );

        let sig = AdminSigningKeyPair::generate().unwrap();
        let kem = HybridKemKeyPair::generate().unwrap();
        let mut meta = WorkspaceMeta::new_signed("Signed WS", "admin", &sig, &kem).unwrap();
        assert_eq!(meta.verify_policy(), PolicyVerification::Valid);

        meta.default_request.headers = vec![KeyValue::new("X-Tenant-Id", "{{tenant}}")];
        assert!(!meta.default_request.is_empty());
        let raw = encode(&meta).unwrap();
        let decoded: WorkspaceMeta = decode(&raw).unwrap();
        assert_eq!(
            decoded.default_request.headers,
            meta.default_request.headers
        );
        assert_eq!(decoded.verify_policy(), PolicyVerification::Valid);
    }

    #[test]
    fn effective_request_config_three_tier_precedence_and_list_merge_modes() {
        use crate::model::{
            DnsMode, DnsServer, DnsSettings, HttpVersionPref, ListMergeMode, LlmContentMode,
            LlmViewMode, ProxyMode, ProxySettings, RequestDnsOverride, RequestOptions,
            TlsVersionPref,
        };

        let mut app = AppSettings::default();
        app.request.http_version = HttpVersionPref::Http1;
        app.request.tls_version = TlsVersionPref::Tls13;
        app.request.timeout_secs = 30;
        app.request.cookies_enabled = false;
        app.request.proxy = ProxySettings {
            mode: ProxyMode::Manual,
            url: "http://global-proxy:8080".into(),
            no_proxy: String::new(),
        };
        app.request.dns = DnsSettings {
            mode: DnsMode::Custom,
            servers: vec![DnsServer::new("1.1.1.1")],
            ..DnsSettings::default()
        };
        app.request.resolve_overrides = vec![
            KeyValue::new("a.local", "10.0.0.1"),
            KeyValue::new("b.local", "10.0.0.2"),
        ];
        app.llm_content_mode = LlmContentMode::Rendered;
        app.llm_view_mode = LlmViewMode::Concise;

        let shared = WorkspaceRequestDefaults {
            timeout_secs: Some(15),
            http_version: Some(HttpVersionPref::Http2),
            dns: Some(DnsSettings {
                mode: DnsMode::Custom,
                servers: vec![DnsServer::new("10.10.0.53")],
                ..DnsSettings::default()
            }),
            resolve_overrides: Some(vec![
                KeyValue::new("b.local", "10.20.0.2"),
                KeyValue::new("c.local", "10.20.0.3"),
            ]),
            resolve_overrides_mode: ListMergeMode::Append,
            llm_content_mode: Some(LlmContentMode::Extracted),
            ..WorkspaceRequestDefaults::default()
        };

        let local = WorkspaceOverrides {
            verify_tls: Some(false),
            proxy: Some(ProxySettings {
                mode: ProxyMode::Manual,
                url: "http://local-proxy:7890".into(),
                no_proxy: "*.corp.local".into(),
            }),
            ..WorkspaceOverrides::default()
        };

        // 1. Workspace tier merges Global -> Shared -> Local with accurate provenance.
        let ws_cfg = EffectiveRequestConfig::resolve_workspace(&app, Some(&shared), &local);
        assert_eq!(ws_cfg.request.timeout_secs, 15);
        assert_eq!(ws_cfg.sources.timeout_secs, SettingSource::WorkspaceShared);
        assert_eq!(ws_cfg.request.http_version, HttpVersionPref::Http2);
        assert_eq!(ws_cfg.sources.http_version, SettingSource::WorkspaceShared);
        assert_eq!(ws_cfg.request.tls_version, TlsVersionPref::Tls13);
        assert_eq!(ws_cfg.sources.tls_version, SettingSource::Global);
        assert!(!ws_cfg.request.verify_tls);
        assert_eq!(ws_cfg.sources.verify_tls, SettingSource::WorkspaceLocal);
        assert_eq!(ws_cfg.request.proxy.url, "http://local-proxy:7890");
        assert_eq!(ws_cfg.sources.proxy, SettingSource::WorkspaceLocal);
        assert_eq!(ws_cfg.request.dns.servers[0].address, "10.10.0.53");
        assert_eq!(ws_cfg.sources.dns, SettingSource::WorkspaceShared);
        assert_eq!(ws_cfg.llm.content_mode, LlmContentMode::Extracted);
        assert_eq!(
            ws_cfg.sources.llm_content_mode,
            SettingSource::WorkspaceShared
        );
        // Append merge replaces b.local and keeps a.local + adds c.local.
        assert_eq!(ws_cfg.request.resolve_overrides.len(), 3);
        assert_eq!(ws_cfg.request.resolve_overrides[0].key, "a.local");
        assert_eq!(ws_cfg.request.resolve_overrides[1].key, "b.local");
        assert_eq!(ws_cfg.request.resolve_overrides[1].value, "10.20.0.2");
        assert_eq!(ws_cfg.request.resolve_overrides[2].key, "c.local");

        // 2. Request tier overrides proxy, DNS, symmetric cookies_enabled, and Replace hosts.
        let req_opts = RequestOptions {
            proxy: Some(ProxySettings {
                mode: ProxyMode::None,
                url: String::new(),
                no_proxy: String::new(),
            }),
            dns: RequestDnsOverride::System,
            cookies_enabled: Some(true),
            resolve_overrides: Some(vec![KeyValue::new("only.local", "127.0.0.1")]),
            resolve_overrides_mode: ListMergeMode::Replace,
            ..RequestOptions::default()
        };
        let req_cfg = ws_cfg.with_request_options(&req_opts);
        assert_eq!(req_cfg.request.proxy.mode, ProxyMode::None);
        assert_eq!(req_cfg.sources.proxy, SettingSource::Request);
        assert_eq!(req_cfg.request.dns.mode, DnsMode::System);
        assert_eq!(req_cfg.sources.dns, SettingSource::Request);
        assert!(req_cfg.request.cookies_enabled);
        assert_eq!(req_cfg.sources.cookies_enabled, SettingSource::Request);
        assert_eq!(req_cfg.request.resolve_overrides.len(), 1);
        assert_eq!(req_cfg.request.resolve_overrides[0].key, "only.local");
        assert_eq!(req_cfg.sources.resolve_overrides, SettingSource::Request);
        // Untouched fields keep Workspace / Global sources.
        assert_eq!(req_cfg.request.timeout_secs, 15);
        assert_eq!(req_cfg.sources.timeout_secs, SettingSource::WorkspaceShared);
        assert_eq!(req_cfg.request.tls_version, TlsVersionPref::Tls13);
        assert_eq!(req_cfg.sources.tls_version, SettingSource::Global);
        assert_eq!(req_cfg.llm.view_mode, LlmViewMode::Concise);
        assert_eq!(req_cfg.sources.llm_view_mode, SettingSource::Global);
    }
}
