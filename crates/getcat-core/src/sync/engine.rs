//! 3-way BYOS synchronization engine (Local vs Base Ledger vs Remote).
//!
//! Prevents silent overwrites and offline delete resurrection, backs up remotely deleted files
//! to `local-state/<id>/trash/`, supports optional client-side post-quantum E2EE, and degrades
//! gracefully to read-only mode on HTTP 403.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::crypto::{
    EncryptedEnvelope, HybridKemKeyPair, PassphraseEnvelope, open_envelope,
    open_passphrase_envelope, seal_envelope, seal_passphrase_envelope,
};
use crate::model::{Ulid, now_ms};
use crate::store::codec::{decode, encode};
use crate::store::disk::{
    COLLECTIONS_FILE, ENVIRONMENTS_DIR, FOLDERS_DIR, GLOBALS_FILE, REQUESTS_DIR,
    SECRETS_SHARED_FILE, VARIABLES_FILE, WORKSPACE_META_FILE, write_atomic, write_atomic_user,
};
use crate::sync::{RemoteObject, SyncBackend, SyncError};
use crate::workspace::WorkspaceMeta;

/// Per-file base snapshot recorded in `local-state/<id>/sync-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncLedgerEntry {
    pub local_sha256: String,
    pub remote_etag: String,
}

/// Local 3-way sync ledger (`sync-state.json`). Never uploaded to remote storage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncLedger {
    #[serde(default)]
    pub entries: BTreeMap<String, SyncLedgerEntry>,
    #[serde(default)]
    pub last_sync_ms: i64,
}

impl SyncLedger {
    pub fn load(path: &Path) -> Result<Self, SyncError> {
        match fs::read(path) {
            Ok(bytes) => decode(&bytes).map_err(|e| SyncError::InvalidConfig(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), SyncError> {
        let bytes = encode(self).map_err(|e| SyncError::InvalidConfig(e.to_string()))?;
        write_atomic(path, &bytes)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    BothModified,
    LocalModifiedRemoteDeleted,
    LocalDeletedRemoteModified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncConflict {
    pub path: String,
    pub kind: ConflictKind,
    pub local_bytes: Option<Vec<u8>>,
    pub remote_bytes: Option<Vec<u8>>,
    pub remote_etag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    KeepLocal,
    UseRemote,
    KeepBothAsCopy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub pulled: Vec<String>,
    pub pushed: Vec<String>,
    pub deleted_local: Vec<String>,
    pub deleted_remote: Vec<String>,
    pub conflicts: Vec<SyncConflict>,
    pub read_only_fallback: bool,
}

/// Optional client-side E2EE parameters for zero-knowledge remote buckets.
pub enum SyncE2eeContext<'a> {
    Pq {
        workspace_id: Ulid,
        recipients: &'a [(Ulid, Vec<u8>)],
        identity: &'a HybridKemKeyPair,
        recipient_id: Option<Ulid>,
    },
    Passphrase {
        workspace_id: Ulid,
        passphrase: &'a str,
    },
}

/// Detected client-side encryption wrapper on a remote bucket/WebDAV directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RemoteE2eeKind {
    #[default]
    None,
    PostQuantum,
    Passphrase,
}

/// Read-only remote workspace inspection result returned by [`probe_remote_workspace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteProbeResult {
    pub object_count: usize,
    pub request_count: usize,
    pub environment_count: usize,
    pub folder_count: usize,
    pub has_meta: bool,
    pub has_shared_secrets: bool,
    pub e2ee_kind: RemoteE2eeKind,
    /// True when remote objects are E2EE-encrypted and could not be decrypted with the supplied
    /// identity or passphrase.
    pub e2ee_locked: bool,
    pub meta: Option<WorkspaceMeta>,
}

/// Performs a strictly read-only probe of a remote sync backend (`LIST` + optional `GET` of
/// `workspace.meta.json`) to verify connectivity, detect E2EE format, and preview workspace
/// metadata without writing any objects.
pub async fn probe_remote_workspace<B: SyncBackend>(
    backend: &B,
    pq_identity: Option<&HybridKemKeyPair>,
    passphrase: Option<&str>,
) -> Result<RemoteProbeResult, SyncError> {
    let listed = backend.list().await?;
    let syncable: Vec<RemoteObject> = listed
        .into_iter()
        .filter(|obj| is_syncable_shared_path(&obj.path))
        .collect();

    let mut request_count = 0usize;
    let mut environment_count = 0usize;
    let mut folder_count = 0usize;
    let mut has_meta = false;
    let mut has_shared_secrets = false;
    for obj in &syncable {
        if obj.path == WORKSPACE_META_FILE {
            has_meta = true;
        } else if obj.path == SECRETS_SHARED_FILE {
            has_shared_secrets = true;
        } else if obj.path.starts_with("requests/") {
            request_count += 1;
        } else if obj.path.starts_with("environments/") {
            environment_count += 1;
        } else if obj.path.starts_with("folders/") {
            folder_count += 1;
        }
    }

    let mut e2ee_kind = RemoteE2eeKind::None;
    let mut e2ee_locked = false;
    let mut meta = None;

    if has_meta {
        let (wire, _) = backend.get(WORKSPACE_META_FILE).await?;
        if let Ok(parsed_meta) = decode::<WorkspaceMeta>(&wire) {
            meta = Some(parsed_meta);
        } else if let Ok(env) = decode::<EncryptedEnvelope>(&wire) {
            e2ee_kind = RemoteE2eeKind::PostQuantum;
            if let Some(id) = pq_identity
                && let Ok(plain) = open_envelope(&env, None, id)
                && let Ok(parsed_meta) = decode::<WorkspaceMeta>(&plain)
            {
                meta = Some(parsed_meta);
            } else {
                e2ee_locked = true;
            }
        } else if let Ok(env) = decode::<PassphraseEnvelope>(&wire) {
            e2ee_kind = RemoteE2eeKind::Passphrase;
            if let Some(pass) = passphrase.filter(|p| !p.is_empty())
                && let Ok(plain) = open_passphrase_envelope(&env, pass)
                && let Ok(parsed_meta) = decode::<WorkspaceMeta>(&plain)
            {
                meta = Some(parsed_meta);
            } else {
                e2ee_locked = true;
            }
        }
    }

    Ok(RemoteProbeResult {
        object_count: syncable.len(),
        request_count,
        environment_count,
        folder_count,
        has_meta,
        has_shared_secrets,
        e2ee_kind,
        e2ee_locked,
        meta,
    })
}

/// Options controlling one sync pass.
pub struct SyncRunOptions<'a> {
    pub shared_root: &'a Path,
    pub local_root: &'a Path,
    pub external_perms: bool,
    pub read_only: bool,
    pub e2ee: Option<SyncE2eeContext<'a>>,
}

/// Scans only shareable files inside `shared_root` and computes their SHA-256 hex hashes.
pub fn scan_local_shared_files(shared_root: &Path) -> Result<BTreeMap<String, String>, SyncError> {
    let mut map = BTreeMap::new();
    for root_file in [
        WORKSPACE_META_FILE,
        GLOBALS_FILE,
        COLLECTIONS_FILE,
        VARIABLES_FILE,
        SECRETS_SHARED_FILE,
    ] {
        let path = shared_root.join(root_file);
        if path.is_file() {
            let bytes = fs::read(&path)?;
            map.insert(root_file.to_string(), sha256_hex(&bytes));
        }
    }
    for sub in [FOLDERS_DIR, ENVIRONMENTS_DIR, REQUESTS_DIR] {
        let dir = shared_root.join(sub);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|e| e == "json") {
                let rel = format!("{sub}/{}", entry.file_name().to_string_lossy());
                let bytes = fs::read(&path)?;
                map.insert(rel, sha256_hex(&bytes));
            }
        }
    }
    Ok(map)
}

/// Runs a full 3-way synchronization pass against `backend`.
pub async fn run_sync<B: SyncBackend>(
    backend: &B,
    opts: &SyncRunOptions<'_>,
) -> Result<SyncReport, SyncError> {
    let ledger_path = opts.local_root.join("sync-state.json");
    let mut ledger = SyncLedger::load(&ledger_path)?;
    let local_files = scan_local_shared_files(opts.shared_root)?;
    let remote_list = backend.list().await?;
    let remote_map: BTreeMap<String, RemoteObject> = remote_list
        .into_iter()
        .filter(|obj| is_syncable_shared_path(&obj.path))
        .map(|obj| (obj.path.clone(), obj))
        .collect();

    let mut all_paths: BTreeSet<String> = BTreeSet::new();
    all_paths.extend(local_files.keys().cloned());
    all_paths.extend(remote_map.keys().cloned());
    all_paths.extend(ledger.entries.keys().cloned());

    let mut report = SyncReport::default();
    let mut read_only = opts.read_only;

    for rel in all_paths {
        let local_hash = local_files.get(&rel);
        let remote_obj = remote_map.get(&rel);
        let base = ledger.entries.get(&rel).cloned();

        match (local_hash, base, remote_obj) {
            // Unchanged on both sides.
            (Some(lh), Some(b), Some(r)) if lh == &b.local_sha256 && r.etag == b.remote_etag => {}

            // Only remote exists (new file from teammate) -> pull.
            (None, None, Some(r)) => {
                let (wire, etag) = backend.get(&rel).await?;
                let plain = unwrap_wire(&wire, opts.e2ee.as_ref())?;
                write_shared_file(opts.shared_root, &rel, &plain, opts.external_perms)?;
                ledger.entries.insert(
                    rel.clone(),
                    SyncLedgerEntry {
                        local_sha256: sha256_hex(&plain),
                        remote_etag: if etag.is_empty() {
                            r.etag.clone()
                        } else {
                            etag
                        },
                    },
                );
                report.pulled.push(rel);
            }

            // Only remote modified (local matches base) -> pull.
            (Some(lh), Some(b), Some(r)) if lh == &b.local_sha256 && r.etag != b.remote_etag => {
                let (wire, etag) = backend.get(&rel).await?;
                let plain = unwrap_wire(&wire, opts.e2ee.as_ref())?;
                write_shared_file(opts.shared_root, &rel, &plain, opts.external_perms)?;
                ledger.entries.insert(
                    rel.clone(),
                    SyncLedgerEntry {
                        local_sha256: sha256_hex(&plain),
                        remote_etag: if etag.is_empty() {
                            r.etag.clone()
                        } else {
                            etag
                        },
                    },
                );
                report.pulled.push(rel);
            }

            // Only local exists (new local file) -> push.
            (Some(lh), None, None) => {
                if read_only {
                    continue;
                }
                let local_bytes = fs::read(opts.shared_root.join(&rel))?;
                let wire = wrap_wire(&local_bytes, opts.e2ee.as_ref())?;
                match backend.put(&rel, wire, None, true).await {
                    Ok(new_etag) => {
                        ledger.entries.insert(
                            rel.clone(),
                            SyncLedgerEntry {
                                local_sha256: lh.clone(),
                                remote_etag: new_etag,
                            },
                        );
                        report.pushed.push(rel);
                    }
                    Err(SyncError::AccessDenied) => {
                        read_only = true;
                        report.read_only_fallback = true;
                    }
                    Err(SyncError::PreconditionFailed) => {
                        let (r_wire, r_etag) = backend.get(&rel).await?;
                        let r_plain = unwrap_wire(&r_wire, opts.e2ee.as_ref())?;
                        report.conflicts.push(SyncConflict {
                            path: rel,
                            kind: ConflictKind::BothModified,
                            local_bytes: Some(local_bytes),
                            remote_bytes: Some(r_plain),
                            remote_etag: Some(r_etag),
                        });
                    }
                    Err(e) => return Err(e),
                }
            }

            // Only local modified (remote matches base) -> push with If-Match.
            (Some(lh), Some(b), Some(r)) if lh != &b.local_sha256 && r.etag == b.remote_etag => {
                if read_only {
                    continue;
                }
                let local_bytes = fs::read(opts.shared_root.join(&rel))?;
                let wire = wrap_wire(&local_bytes, opts.e2ee.as_ref())?;
                match backend.put(&rel, wire, Some(&r.etag), false).await {
                    Ok(new_etag) => {
                        ledger.entries.insert(
                            rel.clone(),
                            SyncLedgerEntry {
                                local_sha256: lh.clone(),
                                remote_etag: new_etag,
                            },
                        );
                        report.pushed.push(rel);
                    }
                    Err(SyncError::AccessDenied) => {
                        read_only = true;
                        report.read_only_fallback = true;
                    }
                    Err(SyncError::PreconditionFailed) => {
                        let (r_wire, r_etag) = backend.get(&rel).await?;
                        let r_plain = unwrap_wire(&r_wire, opts.e2ee.as_ref())?;
                        report.conflicts.push(SyncConflict {
                            path: rel,
                            kind: ConflictKind::BothModified,
                            local_bytes: Some(local_bytes),
                            remote_bytes: Some(r_plain),
                            remote_etag: Some(r_etag),
                        });
                    }
                    Err(e) => return Err(e),
                }
            }

            // Local deleted & remote unchanged -> delete remote.
            (None, Some(b), Some(r)) if r.etag == b.remote_etag => {
                if read_only {
                    continue;
                }
                match backend.delete(&rel, Some(&r.etag)).await {
                    Ok(()) => {
                        ledger.entries.remove(&rel);
                        report.deleted_remote.push(rel);
                    }
                    Err(SyncError::AccessDenied) => {
                        read_only = true;
                        report.read_only_fallback = true;
                    }
                    Err(SyncError::PreconditionFailed) => {
                        let (r_wire, r_etag) = backend.get(&rel).await?;
                        let r_plain = unwrap_wire(&r_wire, opts.e2ee.as_ref())?;
                        report.conflicts.push(SyncConflict {
                            path: rel,
                            kind: ConflictKind::LocalDeletedRemoteModified,
                            local_bytes: None,
                            remote_bytes: Some(r_plain),
                            remote_etag: Some(r_etag),
                        });
                    }
                    Err(e) => return Err(e),
                }
            }

            // Remote deleted & local unchanged -> move local file to recoverable trash.
            (Some(lh), Some(b), None) if lh == &b.local_sha256 => {
                trash_local_file(opts.shared_root, opts.local_root, &rel)?;
                ledger.entries.remove(&rel);
                report.deleted_local.push(rel);
            }

            // Deleted on both sides -> clean up ledger.
            (None, Some(_), None) => {
                ledger.entries.remove(&rel);
            }

            // True conflicts!
            (Some(_), None, Some(r)) | (Some(_), Some(_), Some(r)) => {
                let local_bytes = fs::read(opts.shared_root.join(&rel))?;
                let (r_wire, r_etag) = backend.get(&rel).await?;
                let r_plain = unwrap_wire(&r_wire, opts.e2ee.as_ref())?;
                if sha256_hex(&local_bytes) == sha256_hex(&r_plain) {
                    // Identical content: converge ledger with zero conflict.
                    ledger.entries.insert(
                        rel,
                        SyncLedgerEntry {
                            local_sha256: sha256_hex(&local_bytes),
                            remote_etag: if r_etag.is_empty() {
                                r.etag.clone()
                            } else {
                                r_etag
                            },
                        },
                    );
                } else {
                    report.conflicts.push(SyncConflict {
                        path: rel,
                        kind: ConflictKind::BothModified,
                        local_bytes: Some(local_bytes),
                        remote_bytes: Some(r_plain),
                        remote_etag: Some(if r_etag.is_empty() {
                            r.etag.clone()
                        } else {
                            r_etag
                        }),
                    });
                }
            }
            (Some(_), Some(_), None) => {
                let local_bytes = fs::read(opts.shared_root.join(&rel))?;
                report.conflicts.push(SyncConflict {
                    path: rel,
                    kind: ConflictKind::LocalModifiedRemoteDeleted,
                    local_bytes: Some(local_bytes),
                    remote_bytes: None,
                    remote_etag: None,
                });
            }
            (None, Some(_), Some(r)) => {
                let (r_wire, r_etag) = backend.get(&rel).await?;
                let r_plain = unwrap_wire(&r_wire, opts.e2ee.as_ref())?;
                report.conflicts.push(SyncConflict {
                    path: rel,
                    kind: ConflictKind::LocalDeletedRemoteModified,
                    local_bytes: None,
                    remote_bytes: Some(r_plain),
                    remote_etag: Some(if r_etag.is_empty() {
                        r.etag.clone()
                    } else {
                        r_etag
                    }),
                });
            }
            (None, None, None) => {}
        }
    }

    ledger.last_sync_ms = now_ms();
    ledger.save(&ledger_path)?;
    Ok(report)
}

/// Applies an explicit user conflict resolution and updates both remote and local ledger.
pub async fn resolve_conflict<B: SyncBackend>(
    backend: &B,
    opts: &SyncRunOptions<'_>,
    conflict: &SyncConflict,
    resolution: ConflictResolution,
) -> Result<(), SyncError> {
    let ledger_path = opts.local_root.join("sync-state.json");
    let mut ledger = SyncLedger::load(&ledger_path)?;
    match resolution {
        ConflictResolution::UseRemote => {
            if let Some(ref remote_bytes) = conflict.remote_bytes {
                write_shared_file(
                    opts.shared_root,
                    &conflict.path,
                    remote_bytes,
                    opts.external_perms,
                )?;
                ledger.entries.insert(
                    conflict.path.clone(),
                    SyncLedgerEntry {
                        local_sha256: sha256_hex(remote_bytes),
                        remote_etag: conflict.remote_etag.clone().unwrap_or_default(),
                    },
                );
            } else {
                trash_local_file(opts.shared_root, opts.local_root, &conflict.path)?;
                ledger.entries.remove(&conflict.path);
            }
        }
        ConflictResolution::KeepLocal => {
            if let Some(ref local_bytes) = conflict.local_bytes {
                let wire = wrap_wire(local_bytes, opts.e2ee.as_ref())?;
                let new_etag = backend
                    .put(&conflict.path, wire, conflict.remote_etag.as_deref(), false)
                    .await?;
                ledger.entries.insert(
                    conflict.path.clone(),
                    SyncLedgerEntry {
                        local_sha256: sha256_hex(local_bytes),
                        remote_etag: new_etag,
                    },
                );
            } else {
                backend
                    .delete(&conflict.path, conflict.remote_etag.as_deref())
                    .await?;
                ledger.entries.remove(&conflict.path);
            }
        }
        ConflictResolution::KeepBothAsCopy => {
            // Save local version under a conflict-copy sibling name, then accept remote.
            if let Some(ref local_bytes) = conflict.local_bytes {
                let copy_path = conflict_copy_rel_path(&conflict.path);
                write_shared_file(
                    opts.shared_root,
                    &copy_path,
                    local_bytes,
                    opts.external_perms,
                )?;
            }
            if let Some(ref remote_bytes) = conflict.remote_bytes {
                write_shared_file(
                    opts.shared_root,
                    &conflict.path,
                    remote_bytes,
                    opts.external_perms,
                )?;
                ledger.entries.insert(
                    conflict.path.clone(),
                    SyncLedgerEntry {
                        local_sha256: sha256_hex(remote_bytes),
                        remote_etag: conflict.remote_etag.clone().unwrap_or_default(),
                    },
                );
            }
        }
    }
    ledger.last_sync_ms = now_ms();
    ledger.save(&ledger_path)?;
    Ok(())
}

fn is_syncable_shared_path(rel: &str) -> bool {
    if matches!(
        rel,
        WORKSPACE_META_FILE
            | GLOBALS_FILE
            | COLLECTIONS_FILE
            | VARIABLES_FILE
            | SECRETS_SHARED_FILE
    ) {
        return true;
    }
    let Some((dir, file)) = rel.split_once('/') else {
        return false;
    };
    !file.contains('/')
        && file.ends_with(".json")
        && matches!(dir, FOLDERS_DIR | ENVIRONMENTS_DIR | REQUESTS_DIR)
}

fn wrap_wire(plain: &[u8], e2ee: Option<&SyncE2eeContext<'_>>) -> Result<Vec<u8>, SyncError> {
    let Some(ctx) = e2ee else {
        return Ok(plain.to_vec());
    };
    match ctx {
        SyncE2eeContext::Pq {
            workspace_id,
            recipients,
            ..
        } => {
            let env = seal_envelope(*workspace_id, recipients, plain)?;
            encode(&env).map_err(|e| SyncError::InvalidConfig(e.to_string()))
        }
        SyncE2eeContext::Passphrase {
            workspace_id,
            passphrase,
        } => {
            let env = seal_passphrase_envelope(*workspace_id, passphrase, plain)?;
            encode(&env).map_err(|e| SyncError::InvalidConfig(e.to_string()))
        }
    }
}

fn unwrap_wire(wire: &[u8], e2ee: Option<&SyncE2eeContext<'_>>) -> Result<Vec<u8>, SyncError> {
    let Some(ctx) = e2ee else {
        return Ok(wire.to_vec());
    };
    match ctx {
        SyncE2eeContext::Pq {
            identity,
            recipient_id,
            ..
        } => {
            let env: EncryptedEnvelope =
                decode(wire).map_err(|e| SyncError::InvalidConfig(e.to_string()))?;
            let plain = open_envelope(&env, *recipient_id, identity)?;
            Ok(plain.to_vec())
        }
        SyncE2eeContext::Passphrase { passphrase, .. } => {
            let env: PassphraseEnvelope =
                decode(wire).map_err(|e| SyncError::InvalidConfig(e.to_string()))?;
            let plain = open_passphrase_envelope(&env, passphrase)?;
            Ok(plain.to_vec())
        }
    }
}

fn write_shared_file(
    shared_root: &Path,
    rel: &str,
    bytes: &[u8],
    external_perms: bool,
) -> Result<(), SyncError> {
    let dest = shared_root.join(rel);
    if external_perms {
        write_atomic_user(&dest, bytes)?;
    } else {
        write_atomic(&dest, bytes)?;
    }
    Ok(())
}

fn trash_local_file(shared_root: &Path, local_root: &Path, rel: &str) -> Result<(), SyncError> {
    let src = shared_root.join(rel);
    if !src.is_file() {
        return Ok(());
    }
    let bytes = fs::read(&src)?;
    let trash_dest: PathBuf = local_root
        .join("trash")
        .join(now_ms().to_string())
        .join(rel);
    write_atomic(&trash_dest, &bytes)?;
    fs::remove_file(&src)?;
    Ok(())
}

fn conflict_copy_rel_path(rel: &str) -> String {
    let id = Ulid::generate();
    match rel.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}.conflict-{id}.{ext}"),
        None => format!("{rel}.conflict-{id}"),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::encode_hex(&Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type ObjectMap = BTreeMap<String, (Vec<u8>, String)>;

    #[derive(Clone, Default)]
    struct MemoryBackend {
        objects: Arc<Mutex<ObjectMap>>,
        read_only: bool,
    }

    impl MemoryBackend {
        fn insert_raw(&self, path: &str, bytes: &[u8], etag: &str) {
            self.objects
                .lock()
                .unwrap()
                .insert(path.to_string(), (bytes.to_vec(), etag.to_string()));
        }
    }

    impl SyncBackend for MemoryBackend {
        fn list(&self) -> crate::sync::BoxFuture<'_, Result<Vec<RemoteObject>, SyncError>> {
            Box::pin(async move {
                let map = self.objects.lock().unwrap();
                Ok(map
                    .iter()
                    .map(|(k, (v, etag))| RemoteObject {
                        path: k.clone(),
                        etag: etag.clone(),
                        size: v.len() as u64,
                    })
                    .collect())
            })
        }

        fn get<'a>(
            &'a self,
            path: &'a str,
        ) -> crate::sync::BoxFuture<'a, Result<(Vec<u8>, String), SyncError>> {
            Box::pin(async move {
                let map = self.objects.lock().unwrap();
                map.get(path)
                    .cloned()
                    .ok_or_else(|| SyncError::NotFound(path.to_string()))
            })
        }

        fn put<'a>(
            &'a self,
            path: &'a str,
            bytes: Vec<u8>,
            if_match: Option<&'a str>,
            if_none_match: bool,
        ) -> crate::sync::BoxFuture<'a, Result<String, SyncError>> {
            Box::pin(async move {
                if self.read_only {
                    return Err(SyncError::AccessDenied);
                }
                let mut map = self.objects.lock().unwrap();
                if if_none_match && map.contains_key(path) {
                    return Err(SyncError::PreconditionFailed);
                }
                if let Some(expected) = if_match {
                    match map.get(path) {
                        Some((_, cur)) if cur == expected => {}
                        _ => return Err(SyncError::PreconditionFailed),
                    }
                }
                let etag = sha256_hex(&bytes);
                map.insert(path.to_string(), (bytes, etag.clone()));
                Ok(etag)
            })
        }

        fn delete<'a>(
            &'a self,
            path: &'a str,
            if_match: Option<&'a str>,
        ) -> crate::sync::BoxFuture<'a, Result<(), SyncError>> {
            Box::pin(async move {
                if self.read_only {
                    return Err(SyncError::AccessDenied);
                }
                let mut map = self.objects.lock().unwrap();
                if let Some(expected) = if_match
                    && let Some((_, cur)) = map.get(path)
                    && cur != expected
                {
                    return Err(SyncError::PreconditionFailed);
                }
                map.remove(path);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn three_way_sync_handles_push_pull_delete_without_resurrection_and_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let a_shared = dir.path().join("a-shared");
        let a_local = dir.path().join("a-local");
        let b_shared = dir.path().join("b-shared");
        let b_local = dir.path().join("b-local");
        fs::create_dir_all(a_shared.join("requests")).unwrap();
        fs::create_dir_all(&a_local).unwrap();
        fs::create_dir_all(b_shared.join("requests")).unwrap();
        fs::create_dir_all(&b_local).unwrap();

        let backend = MemoryBackend::default();
        fs::write(a_shared.join("requests/01A.json"), b"{\"v\":1}").unwrap();

        let opts_a = SyncRunOptions {
            shared_root: &a_shared,
            local_root: &a_local,
            external_perms: false,
            read_only: false,
            e2ee: None,
        };
        let opts_b = SyncRunOptions {
            shared_root: &b_shared,
            local_root: &b_local,
            external_perms: false,
            read_only: false,
            e2ee: None,
        };

        // Alice pushes 01A.json; Bob pulls it.
        let r1 = run_sync(&backend, &opts_a).await.unwrap();
        assert_eq!(r1.pushed, vec!["requests/01A.json"]);
        let r2 = run_sync(&backend, &opts_b).await.unwrap();
        assert_eq!(r2.pulled, vec!["requests/01A.json"]);
        assert_eq!(
            fs::read(b_shared.join("requests/01A.json")).unwrap(),
            b"{\"v\":1}"
        );

        // Alice deletes 01A.json -> remote deletes it -> Bob deletes locally (and backs up to trash)
        // instead of resurrecting it!
        fs::remove_file(a_shared.join("requests/01A.json")).unwrap();
        let r3 = run_sync(&backend, &opts_a).await.unwrap();
        assert_eq!(r3.deleted_remote, vec!["requests/01A.json"]);
        let r4 = run_sync(&backend, &opts_b).await.unwrap();
        assert_eq!(r4.deleted_local, vec!["requests/01A.json"]);
        assert!(!b_shared.join("requests/01A.json").exists());
        assert!(b_local.join("trash").is_dir());

        // Concurrent edits produce a lossless conflict that can be resolved.
        fs::write(a_shared.join("globals.json"), b"{\"a\":1}").unwrap();
        run_sync(&backend, &opts_a).await.unwrap();
        run_sync(&backend, &opts_b).await.unwrap();
        fs::write(a_shared.join("globals.json"), b"{\"a\":2}").unwrap();
        fs::write(b_shared.join("globals.json"), b"{\"a\":3}").unwrap();
        run_sync(&backend, &opts_a).await.unwrap();
        let r_conflict = run_sync(&backend, &opts_b).await.unwrap();
        assert_eq!(r_conflict.conflicts.len(), 1);
        assert_eq!(r_conflict.conflicts[0].kind, ConflictKind::BothModified);

        resolve_conflict(
            &backend,
            &opts_b,
            &r_conflict.conflicts[0],
            ConflictResolution::UseRemote,
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read(b_shared.join("globals.json")).unwrap(),
            b"{\"a\":2}"
        );
    }

    #[tokio::test]
    async fn e2ee_sync_keeps_remote_ciphertext_only_and_read_only_403_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let ws_id = Ulid::generate();
        let alice = HybridKemKeyPair::generate().unwrap();
        let alice_id = Ulid::generate();
        let recipients = vec![(alice_id, alice.public_key_bytes().to_vec())];

        let shared = dir.path().join("shared");
        let local = dir.path().join("local");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(&local).unwrap();
        fs::write(
            shared.join("globals.json"),
            b"{\"secret_url\":\"internal\"}",
        )
        .unwrap();

        let backend = MemoryBackend::default();
        let opts = SyncRunOptions {
            shared_root: &shared,
            local_root: &local,
            external_perms: false,
            read_only: false,
            e2ee: Some(SyncE2eeContext::Pq {
                workspace_id: ws_id,
                recipients: &recipients,
                identity: &alice,
                recipient_id: Some(alice_id),
            }),
        };
        let r = run_sync(&backend, &opts).await.unwrap();
        assert_eq!(r.pushed, vec!["globals.json"]);
        let raw_remote = backend.objects.lock().unwrap()["globals.json"].0.clone();
        assert!(!String::from_utf8_lossy(&raw_remote).contains("internal"));

        // Read-only backend (403) falls back cleanly instead of failing.
        let ro_backend = MemoryBackend {
            objects: Arc::new(Mutex::new(BTreeMap::new())),
            read_only: true,
        };
        ro_backend.insert_raw("globals.json", b"{\"ok\":true}", "e1");
        let shared2 = dir.path().join("shared2");
        let local2 = dir.path().join("local2");
        fs::create_dir_all(&shared2).unwrap();
        fs::create_dir_all(&local2).unwrap();
        fs::write(shared2.join("requests/new.json"), b"{}").ok();
        fs::create_dir_all(shared2.join("requests")).unwrap();
        fs::write(shared2.join("requests/new.json"), b"{\"version\":1}").unwrap();
        let opts_ro = SyncRunOptions {
            shared_root: &shared2,
            local_root: &local2,
            external_perms: false,
            read_only: false,
            e2ee: None,
        };
        let r_ro = run_sync(&ro_backend, &opts_ro).await.unwrap();
        assert!(r_ro.read_only_fallback);
        assert_eq!(r_ro.pulled, vec!["globals.json"]);
    }

    #[tokio::test]
    async fn probe_remote_workspace_detects_plain_pq_and_passphrase_e2ee() {
        let ws_id = Ulid::generate();
        let meta = WorkspaceMeta::new_unsigned(ws_id, "Remote API");
        let meta_bytes = encode(&meta).unwrap();

        // Plaintext remote bucket
        let plain_backend = MemoryBackend::default();
        plain_backend.insert_raw(WORKSPACE_META_FILE, &meta_bytes, "e-meta");
        plain_backend.insert_raw("requests/01A.json", b"{}", "e-req");
        let res = probe_remote_workspace(&plain_backend, None, None)
            .await
            .unwrap();
        assert_eq!(res.object_count, 2);
        assert_eq!(res.request_count, 1);
        assert_eq!(res.e2ee_kind, RemoteE2eeKind::None);
        assert!(!res.e2ee_locked);
        assert_eq!(res.meta.as_ref().unwrap().name, "Remote API");

        // Passphrase E2EE remote bucket
        let pass_env = seal_passphrase_envelope(ws_id, "team-secret", &meta_bytes).unwrap();
        let pass_wire = encode(&pass_env).unwrap();
        let pass_backend = MemoryBackend::default();
        pass_backend.insert_raw(WORKSPACE_META_FILE, &pass_wire, "e-pass");
        let locked = probe_remote_workspace(&pass_backend, None, Some("wrong"))
            .await
            .unwrap();
        assert_eq!(locked.e2ee_kind, RemoteE2eeKind::Passphrase);
        assert!(locked.e2ee_locked);
        assert!(locked.meta.is_none());

        let unlocked = probe_remote_workspace(&pass_backend, None, Some("team-secret"))
            .await
            .unwrap();
        assert_eq!(unlocked.e2ee_kind, RemoteE2eeKind::Passphrase);
        assert!(!unlocked.e2ee_locked);
        assert_eq!(unlocked.meta.as_ref().unwrap().name, "Remote API");
    }
}
