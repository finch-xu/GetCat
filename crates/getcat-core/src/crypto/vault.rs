//! Encrypted local secrets vault (`secrets.enc`) and post-quantum team shared secrets
//! (`secrets.shared.enc`) with host allowlisting (`allowed_hosts`) and UI concealment.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::client_cert::host_matches;
use crate::crypto::{
    CryptoError, EncryptedEnvelope, HybridKemKeyPair, PassphraseEnvelope, aead_open, aead_seal,
    open_envelope, open_passphrase_envelope, seal_envelope, seal_passphrase_envelope,
};
use crate::model::Ulid;
use crate::store::codec::{decode, encode};
use crate::store::disk::{write_atomic, write_atomic_user};

const LOCAL_VAULT_AAD: &[u8] = b"getcat-local-secrets-v1";

/// Personal secrets stored only in the machine-local `local-state/<id>/secrets.enc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSecrets {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub globals: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub environments: BTreeMap<Ulid, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folders: BTreeMap<Ulid, BTreeMap<String, String>>,
}

impl LocalSecrets {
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

    pub fn set_global(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.globals.insert(key.into(), value.into());
    }

    pub fn set_env(&mut self, env_id: Ulid, key: impl Into<String>, value: impl Into<String>) {
        self.environments
            .entry(env_id)
            .or_default()
            .insert(key.into(), value.into());
    }

    pub fn set_folder(
        &mut self,
        folder_id: Ulid,
        key: impl Into<String>,
        value: impl Into<String>,
    ) {
        self.folders
            .entry(folder_id)
            .or_default()
            .insert(key.into(), value.into());
    }

    /// Encrypts and atomically writes `secrets.enc` with `0600` permissions.
    pub fn save_encrypted(&self, path: &Path, master_key: &[u8; 32]) -> Result<(), CryptoError> {
        let json = serde_json::to_vec(self)?;
        let blob = aead_seal(master_key, LOCAL_VAULT_AAD, &json)?;
        write_atomic(path, &blob)?;
        Ok(())
    }

    /// Reads and decrypts `secrets.enc`. Missing file returns an empty vault.
    pub fn load_encrypted(path: &Path, master_key: &[u8; 32]) -> Result<Self, CryptoError> {
        let blob = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let plain = aead_open(master_key, LOCAL_VAULT_AAD, &blob)?;
        Ok(serde_json::from_slice(&plain)?)
    }
}

/// One shared team secret inside `secrets.shared.enc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamSecretEntry {
    pub key: String,
    pub value: String,
    /// Host allowlist (`api.example.com` or `*.example.com`). Empty means any host is allowed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
    /// Hide value in UI, block copying, and redact from history/code export.
    #[serde(default = "default_true")]
    pub conceal_in_ui: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

fn default_true() -> bool {
    true
}

impl TeamSecretEntry {
    /// Checks whether this secret is permitted to be sent to `target_url`.
    pub fn is_allowed_for_url(&self, target_url: &str) -> bool {
        host_allowed_for_url(&self.allowed_hosts, target_url)
    }
}

/// Checks whether `target_url`'s host satisfies `allowed_hosts`.
/// Empty list permits all hosts; entries support exact hostnames and `*.example.com` wildcards.
pub fn host_allowed_for_url(allowed_hosts: &[String], target_url: &str) -> bool {
    if allowed_hosts.is_empty() {
        return true;
    }
    let Ok(parsed) = Url::parse(target_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    allowed_hosts
        .iter()
        .any(|pattern| pattern.trim() == "*" || host_matches(pattern, host))
}

/// Plaintext payload stored inside `secrets.shared.enc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamSecrets {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub globals: Vec<TeamSecretEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub environments: BTreeMap<Ulid, Vec<TeamSecretEntry>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folders: BTreeMap<Ulid, Vec<TeamSecretEntry>>,
}

impl TeamSecrets {
    pub fn is_empty(&self) -> bool {
        self.globals.is_empty() && self.environments.is_empty() && self.folders.is_empty()
    }

    pub fn lookup(
        &self,
        env_id: Option<Ulid>,
        folder_chain: &[Ulid],
        key: &str,
    ) -> Option<&TeamSecretEntry> {
        if let Some(eid) = env_id
            && let Some(entry) = self
                .environments
                .get(&eid)
                .and_then(|list| list.iter().find(|e| e.key == key))
        {
            return Some(entry);
        }
        for fid in folder_chain.iter().rev() {
            if let Some(entry) = self
                .folders
                .get(fid)
                .and_then(|list| list.iter().find(|e| e.key == key))
            {
                return Some(entry);
            }
        }
        self.globals.iter().find(|e| e.key == key)
    }

    pub fn remove(&mut self, env_id: Option<Ulid>, key: &str) -> bool {
        let list = match env_id {
            Some(eid) => match self.environments.get_mut(&eid) {
                Some(l) => l,
                None => return false,
            },
            None => &mut self.globals,
        };
        let before = list.len();
        list.retain(|e| e.key != key);
        list.len() != before
    }

    /// Encrypts team secrets into a multi-recipient post-quantum envelope and saves it to `path`.
    pub fn save_encrypted(
        &self,
        path: &Path,
        workspace_id: Ulid,
        recipients: &[(Ulid, Vec<u8>)],
        external: bool,
    ) -> Result<(), CryptoError> {
        let plaintext = serde_json::to_vec(self)?;
        let envelope = seal_envelope(workspace_id, recipients, &plaintext)?;
        let bytes = encode(&envelope).map_err(|e| CryptoError::Crypto(e.to_string()))?;
        if external {
            write_atomic_user(path, &bytes)?;
        } else {
            write_atomic(path, &bytes)?;
        }
        Ok(())
    }

    /// Reads and decrypts `secrets.shared.enc` using `identity`. Missing file returns empty.
    pub fn load_encrypted(
        path: &Path,
        recipient_id: Option<Ulid>,
        identity: &HybridKemKeyPair,
    ) -> Result<Self, CryptoError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let envelope: EncryptedEnvelope =
            decode(&bytes).map_err(|e| CryptoError::InvalidEncoding(e.to_string()))?;
        let plain = open_envelope(&envelope, recipient_id, identity)?;
        Ok(serde_json::from_slice(&plain)?)
    }

    /// Encrypts team secrets into a passphrase-derived envelope and saves it to `path`.
    pub fn save_passphrase_encrypted(
        &self,
        path: &Path,
        workspace_id: Ulid,
        passphrase: &str,
        external: bool,
    ) -> Result<(), CryptoError> {
        let plaintext = serde_json::to_vec(self)?;
        let envelope = seal_passphrase_envelope(workspace_id, passphrase, &plaintext)?;
        let bytes = encode(&envelope).map_err(|e| CryptoError::Crypto(e.to_string()))?;
        if external {
            write_atomic_user(path, &bytes)?;
        } else {
            write_atomic(path, &bytes)?;
        }
        Ok(())
    }

    /// Reads and decrypts a passphrase-encrypted `secrets.shared.enc`. Missing file returns empty.
    pub fn load_passphrase_encrypted(path: &Path, passphrase: &str) -> Result<Self, CryptoError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let envelope: PassphraseEnvelope =
            decode(&bytes).map_err(|e| CryptoError::InvalidEncoding(e.to_string()))?;
        let plain = open_passphrase_envelope(&envelope, passphrase)?;
        Ok(serde_json::from_slice(&plain)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::random_bytes;

    #[test]
    fn local_secrets_encrypt_and_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.enc");
        let master = random_bytes::<32>().unwrap();
        let env_id = Ulid::generate();
        let mut secrets = LocalSecrets::default();
        secrets.set_global("G_KEY", "g-val");
        secrets.set_env(env_id, "API_TOKEN", "tok-123");
        secrets.save_encrypted(&path, &master).unwrap();

        let raw = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("tok-123"));

        let loaded = LocalSecrets::load_encrypted(&path, &master).unwrap();
        assert_eq!(loaded, secrets);

        let wrong_key = random_bytes::<32>().unwrap();
        assert!(LocalSecrets::load_encrypted(&path, &wrong_key).is_err());
    }

    #[test]
    fn team_secrets_host_allowlist_blocks_foreign_hosts() {
        let entry = TeamSecretEntry {
            key: "PROD_KEY".into(),
            value: "sk-live-abc".into(),
            allowed_hosts: vec!["api.company.com".into(), "*.internal.dev".into()],
            conceal_in_ui: true,
            description: "Production API key".into(),
        };
        assert!(entry.is_allowed_for_url("https://api.company.com/v1/orders"));
        assert!(entry.is_allowed_for_url("https://pay.internal.dev/charge"));
        assert!(!entry.is_allowed_for_url("https://httpbin.org/anything"));
        assert!(!entry.is_allowed_for_url("http://127.0.0.1:8080/steal"));
    }

    #[test]
    fn team_secrets_pq_envelope_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.shared.enc");
        let ws_id = Ulid::generate();
        let alice = HybridKemKeyPair::generate().unwrap();
        let bob = HybridKemKeyPair::generate().unwrap();
        let alice_id = Ulid::generate();
        let bob_id = Ulid::generate();

        let mut secrets = TeamSecrets::default();
        secrets.globals.push(TeamSecretEntry {
            key: "SHARED_TOKEN".into(),
            value: "shh-42".into(),
            allowed_hosts: vec!["*.example.com".into()],
            conceal_in_ui: true,
            description: String::new(),
        });
        secrets
            .save_encrypted(
                &path,
                ws_id,
                &[
                    (alice_id, alice.public_key_bytes().to_vec()),
                    (bob_id, bob.public_key_bytes().to_vec()),
                ],
                true,
            )
            .unwrap();

        let loaded = TeamSecrets::load_encrypted(&path, Some(bob_id), &bob).unwrap();
        assert_eq!(loaded, secrets);
    }

    #[test]
    fn team_secrets_passphrase_envelope_roundtrip_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.shared.enc");
        let ws_id = Ulid::generate();
        let mut secrets = TeamSecrets::default();
        secrets.globals.push(TeamSecretEntry {
            key: "OSS_KEY".into(),
            value: "secret-val".into(),
            allowed_hosts: vec![],
            conceal_in_ui: true,
            description: String::new(),
        });
        secrets
            .save_passphrase_encrypted(&path, ws_id, "my-team-pass", false)
            .unwrap();
        let loaded = TeamSecrets::load_passphrase_encrypted(&path, "my-team-pass").unwrap();
        assert_eq!(loaded, secrets);
        assert!(TeamSecrets::load_passphrase_encrypted(&path, "wrong-pass").is_err());

        let mut mut_secrets = loaded;
        assert!(mut_secrets.remove(None, "OSS_KEY"));
        assert!(!mut_secrets.remove(None, "OSS_KEY"));
        assert!(mut_secrets.is_empty());
    }
}
