//! Secure key storage with strict `0600` local file storage by default and optional opt-in
//! integration with host OS keychains (macOS Keychain / Windows DPAPI).
//!
//! When OS keychain integration is disabled (the default), GetCat never touches macOS Keychain
//! or Windows DPAPI APIs and stores all key material exclusively in `.keystore.local.json`
//! inside the data directory. When enabled, keys are cached in process memory (`Zeroizing`)
//! and macOS Keychain errors distinguish missing items (`errSecItemNotFound`) from user denial
//! or interaction-required states so denied requests never overwrite existing keys.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto::{CryptoError, decode_b64, encode_b64, random_bytes};
use crate::store::codec::{decode, encode};
use crate::store::disk::write_atomic;

#[cfg(all(target_os = "macos", debug_assertions))]
const SERVICE_NAME: &str = "com.getcat.app.debug";
#[cfg(all(target_os = "macos", not(debug_assertions)))]
const SERVICE_NAME: &str = "com.getcat.app";

#[cfg(target_os = "macos")]
const ERR_SEC_USER_CANCELED: i32 = -128;
#[cfg(target_os = "macos")]
const ERR_SEC_AUTH_FAILED: i32 = -25293;
#[cfg(target_os = "macos")]
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
#[cfg(target_os = "macos")]
const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;

/// Process-wide lock around macOS Keychain calls because `SecKeychainSetUserInteractionAllowed`
/// toggles a process-global flag during non-interactive probes.
#[cfg(target_os = "macos")]
static MACOS_KEYCHAIN_LOCK: Mutex<()> = Mutex::new(());

pub const MASTER_KEY_ACCOUNT: &str = "local-vault-master-key";
pub const FALLBACK_KEYFILE_NAME: &str = ".keystore.local.json";
pub const IDENTITY_PUBLIC_FILE: &str = "identity-public.json";

/// Non-secret public keys and fingerprints cached in `<app_root>/identity-public.json` so UI
/// views and workspace admin checks never need to read private keys or trigger OS keychain prompts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kem_public_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kem_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_verify_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_fingerprint: Option<String>,
}

impl PublicIdentity {
    pub fn is_empty(&self) -> bool {
        self.kem_public_key_b64.is_none() && self.admin_verify_key_b64.is_none()
    }

    pub fn is_complete(&self) -> bool {
        self.kem_public_key_b64.is_some()
            && self.kem_fingerprint.is_some()
            && self.admin_verify_key_b64.is_some()
            && self.admin_fingerprint.is_some()
    }

    pub fn kem_info(&self) -> Option<(String, String)> {
        Some((
            self.kem_public_key_b64.clone()?,
            self.kem_fingerprint.clone()?,
        ))
    }

    pub fn admin_info(&self) -> Option<(String, String)> {
        Some((
            self.admin_verify_key_b64.clone()?,
            self.admin_fingerprint.clone()?,
        ))
    }

    /// Loads cached public identity metadata from `app_root`. Missing or unreadable files return
    /// an empty cache without touching private keys.
    pub fn load(app_root: &Path) -> Self {
        let path = app_root.join(IDENTITY_PUBLIC_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => decode::<Self>(&bytes).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Atomically persists non-secret public identity metadata under `app_root`.
    pub fn save(&self, app_root: &Path) -> Result<(), CryptoError> {
        let path = app_root.join(IDENTITY_PUBLIC_FILE);
        let bytes = encode(self).map_err(|e| CryptoError::Keystore(e.to_string()))?;
        write_atomic(&path, &bytes)?;
        Ok(())
    }
}

/// Storage abstraction for sensitive key material (vault master keys, KEM/signing identities,
/// and sync backend credentials).
pub trait KeyStore: Send + Sync {
    fn get_secret(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError>;

    /// Non-interactive lookup that never displays an OS authentication prompt.
    /// Returns `Err(CryptoError::KeystoreInteractionRequired)` when the OS keychain would
    /// require user interaction to unlock or authorize access.
    fn get_secret_silent(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        self.get_secret(account)
    }

    fn set_secret(&self, account: &str, value: &[u8]) -> Result<(), CryptoError>;
    fn delete_secret(&self, account: &str) -> Result<(), CryptoError>;

    /// Reads the 32-byte local vault master key if it exists, without creating one.
    fn get_master_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, CryptoError> {
        decode_master_key(self.get_secret(MASTER_KEY_ACCOUNT)?)
    }

    /// Non-interactive read of the 32-byte local vault master key, without creating one.
    fn get_master_key_silent(&self) -> Result<Option<Zeroizing<[u8; 32]>>, CryptoError> {
        decode_master_key(self.get_secret_silent(MASTER_KEY_ACCOUNT)?)
    }

    /// Loads or lazily creates the 32-byte local vault master key.
    /// Never overwrites an existing key when OS keychain access is denied or locked.
    fn get_or_create_master_key(&self) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
        if let Some(existing) = self.get_master_key()? {
            return Ok(existing);
        }
        let key = Zeroizing::new(random_bytes::<32>()?);
        self.set_secret(MASTER_KEY_ACCOUNT, &*key)?;
        Ok(key)
    }
}

fn decode_master_key(
    raw: Option<Zeroizing<Vec<u8>>>,
) -> Result<Option<Zeroizing<[u8; 32]>>, CryptoError> {
    match raw {
        Some(existing) if existing.len() == 32 => {
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&existing);
            Ok(Some(key))
        }
        Some(_) => Err(CryptoError::InvalidEncoding(
            "local vault master key has unexpected length".into(),
        )),
        None => Ok(None),
    }
}

/// Pure in-memory keystore for tests and ephemeral CLI runs.
#[derive(Clone, Default)]
pub struct MemoryKeyStore {
    entries: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
}

impl KeyStore for MemoryKeyStore {
    fn get_secret(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        Ok(map.get(account).map(|v| Zeroizing::new(v.clone())))
    }

    fn set_secret(&self, account: &str, value: &[u8]) -> Result<(), CryptoError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(account.to_string(), value.to_vec());
        Ok(())
    }

    fn delete_secret(&self, account: &str) -> Result<(), CryptoError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(account);
        Ok(())
    }
}

#[derive(Default, Serialize, Deserialize)]
struct FallbackFile {
    version: u8,
    entries: BTreeMap<String, String>,
}

/// Strict `0600` file-backed keystore (default local backend; never touches OS keychain APIs
/// unless DPAPI is explicitly requested on Windows).
#[derive(Clone)]
pub struct FileKeyStore {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl FileKeyStore {
    pub fn in_dir(app_data_dir: &Path) -> Self {
        Self {
            path: app_data_dir.join(FALLBACK_KEYFILE_NAME),
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn list_accounts(&self) -> Result<Vec<String>, CryptoError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let file = self.read_file()?;
        Ok(file.entries.keys().cloned().collect())
    }

    pub fn has_entries(&self) -> bool {
        self.list_accounts().is_ok_and(|keys| !keys.is_empty())
    }

    fn read_file(&self) -> Result<FallbackFile, CryptoError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FallbackFile {
                version: 1,
                entries: BTreeMap::new(),
            }),
            Err(e) => Err(e.into()),
        }
    }

    fn write_file(&self, file: &FallbackFile) -> Result<(), CryptoError> {
        let mut bytes = serde_json::to_vec_pretty(file)?;
        bytes.push(b'\n');
        write_atomic(&self.path, &bytes)?;
        Ok(())
    }

    fn get_secret_inner(
        &self,
        account: &str,
        try_dpapi: bool,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let file = self.read_file()?;
        match file.entries.get(account) {
            Some(encoded) => {
                let raw = decode_b64(encoded)?;
                #[cfg(windows)]
                let raw = if try_dpapi {
                    dpapi_unprotect(&raw).unwrap_or(raw)
                } else {
                    raw
                };
                #[cfg(not(windows))]
                let _ = try_dpapi;
                Ok(Some(Zeroizing::new(raw)))
            }
            None => Ok(None),
        }
    }

    fn set_secret_inner(
        &self,
        account: &str,
        value: &[u8],
        use_dpapi: bool,
    ) -> Result<(), CryptoError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.read_file()?;
        file.version = 1;
        #[cfg(windows)]
        let to_store = if use_dpapi {
            dpapi_protect(value)?
        } else {
            value.to_vec()
        };
        #[cfg(not(windows))]
        let to_store = {
            let _ = use_dpapi;
            value.to_vec()
        };
        file.entries
            .insert(account.to_string(), encode_b64(&to_store));
        self.write_file(&file)
    }

    #[cfg(target_os = "macos")]
    fn remove_accounts(&self, accounts: &[String]) -> Result<(), CryptoError> {
        if accounts.is_empty() {
            return Ok(());
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.read_file()?;
        let mut changed = false;
        for account in accounts {
            if file.entries.remove(account).is_some() {
                changed = true;
            }
        }
        if changed {
            self.write_file(&file)?;
        }
        Ok(())
    }
}

impl KeyStore for FileKeyStore {
    fn get_secret(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        self.get_secret_inner(account, false)
    }

    fn set_secret(&self, account: &str, value: &[u8]) -> Result<(), CryptoError> {
        self.set_secret_inner(account, value, false)
    }

    fn delete_secret(&self, account: &str) -> Result<(), CryptoError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.read_file()?;
        if file.entries.remove(account).is_some() {
            self.write_file(&file)?;
        }
        Ok(())
    }
}

/// Runtime-configurable keystore backed by a strict `0600` local file by default, with optional
/// opt-in OS keychain integration (macOS Keychain / Windows DPAPI) and an in-memory session cache.
#[derive(Clone)]
pub struct OsKeyStore {
    fallback: FileKeyStore,
    use_os: Arc<AtomicBool>,
    cache: Arc<Mutex<BTreeMap<String, Zeroizing<Vec<u8>>>>>,
}

impl OsKeyStore {
    /// Creates a keystore under `app_data_dir`. When `use_os` is `false` (the default), OS
    /// keychain APIs are never invoked.
    pub fn new(app_data_dir: &Path, use_os: bool) -> Self {
        Self {
            fallback: FileKeyStore::in_dir(app_data_dir),
            use_os: Arc::new(AtomicBool::new(use_os)),
            cache: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Returns true on platforms where an OS keychain backend is implemented.
    pub const fn supports_os_keychain() -> bool {
        cfg!(any(target_os = "macos", windows))
    }

    pub fn uses_os_keychain(&self) -> bool {
        self.use_os.load(Ordering::Acquire)
    }

    pub fn set_uses_os_keychain(&self, enabled: bool) {
        self.use_os.store(enabled, Ordering::Release);
    }

    pub fn clear_cache(&self) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.clear();
    }

    /// Pure in-memory cache lookup (never touches disk or OS keychain).
    pub fn cached_secret(&self, account: &str) -> Option<Zeroizing<Vec<u8>>> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.get(account).cloned()
    }

    pub fn has_local_fallback_entries(&self) -> bool {
        self.fallback.has_entries()
    }

    fn put_cache(&self, account: &str, value: &[u8]) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert(account.to_string(), Zeroizing::new(value.to_vec()));
    }

    fn remove_cache(&self, account: &str) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.remove(account);
    }

    fn get_secret_inner(
        &self,
        account: &str,
        allow_interaction: bool,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        if let Some(cached) = self.cached_secret(account) {
            return Ok(Some(cached));
        }

        let use_os = self.uses_os_keychain();

        #[cfg(target_os = "macos")]
        if use_os && let Some(bytes) = macos_get_secret(account, allow_interaction)? {
            self.put_cache(account, &bytes);
            return Ok(Some(bytes));
        }

        #[cfg(not(target_os = "macos"))]
        let _ = allow_interaction;

        let found = self.fallback.get_secret_inner(account, use_os)?;
        if let Some(ref bytes) = found {
            self.put_cache(account, bytes);
        }
        Ok(found)
    }

    /// Migrates all secrets currently stored in `.keystore.local.json` into the OS keychain and
    /// enables OS keychain mode. If no local entries exist, enables OS keychain mode immediately
    /// without prompting the OS. If any OS keychain write fails or is canceled, aborts cleanly
    /// leaving local storage and settings intact.
    pub fn migrate_to_os_keychain(&self) -> Result<usize, CryptoError> {
        let accounts = self.fallback.list_accounts()?;
        if accounts.is_empty() {
            self.set_uses_os_keychain(true);
            return Ok(0);
        }

        let mut loaded: Vec<(String, Zeroizing<Vec<u8>>)> = Vec::with_capacity(accounts.len());
        for account in &accounts {
            if let Some(secret) = self.fallback.get_secret_inner(account, false)? {
                loaded.push((account.clone(), secret));
            }
        }

        for (account, secret) in &loaded {
            #[cfg(target_os = "macos")]
            macos_set_secret(account, secret)?;

            #[cfg(windows)]
            self.fallback.set_secret_inner(account, secret, true)?;

            #[cfg(not(any(target_os = "macos", windows)))]
            let _ = (account, secret);
        }

        self.set_uses_os_keychain(true);
        for (account, secret) in &loaded {
            self.put_cache(account, secret);
        }

        #[cfg(target_os = "macos")]
        {
            let migrated_accounts: Vec<String> = loaded.iter().map(|(a, _)| a.clone()).collect();
            let _ = self.fallback.remove_accounts(&migrated_accounts);
        }

        Ok(loaded.len())
    }

    /// Exports known secrets from the OS keychain back to `.keystore.local.json` (`0600`, no OS
    /// keychain dependency) and disables OS keychain mode. Aborts cleanly if reading from the OS
    /// keychain is denied so existing encrypted vaults remain decryptable.
    pub fn migrate_to_local_file(&self, known_accounts: &[String]) -> Result<usize, CryptoError> {
        let mut all_accounts: BTreeSet<String> = known_accounts.iter().cloned().collect();
        {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            for key in cache.keys() {
                all_accounts.insert(key.clone());
            }
        }
        if let Ok(local_keys) = self.fallback.list_accounts() {
            for key in local_keys {
                all_accounts.insert(key);
            }
        }

        let was_using_os = self.uses_os_keychain();
        let mut exported: Vec<(String, Zeroizing<Vec<u8>>)> = Vec::new();
        for account in &all_accounts {
            if let Some(cached) = self.cached_secret(account) {
                exported.push((account.clone(), cached));
                continue;
            }
            #[cfg(target_os = "macos")]
            if was_using_os && let Some(secret) = macos_get_secret(account, true)? {
                exported.push((account.clone(), secret));
                continue;
            }
            if let Some(secret) = self.fallback.get_secret_inner(account, was_using_os)? {
                exported.push((account.clone(), secret));
            }
        }

        for (account, secret) in &exported {
            self.fallback.set_secret_inner(account, secret, false)?;
            self.put_cache(account, secret);
        }

        self.set_uses_os_keychain(false);

        #[cfg(target_os = "macos")]
        if was_using_os {
            for (account, _) in &exported {
                let _ = macos_delete_secret(account);
            }
        }

        Ok(exported.len())
    }
}

impl KeyStore for OsKeyStore {
    fn get_secret(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        self.get_secret_inner(account, true)
    }

    fn get_secret_silent(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        self.get_secret_inner(account, false)
    }

    fn set_secret(&self, account: &str, value: &[u8]) -> Result<(), CryptoError> {
        let use_os = self.uses_os_keychain();

        #[cfg(target_os = "macos")]
        if use_os {
            macos_set_secret(account, value)?;
            self.put_cache(account, value);
            return Ok(());
        }

        self.fallback.set_secret_inner(account, value, use_os)?;
        self.put_cache(account, value);
        Ok(())
    }

    fn delete_secret(&self, account: &str) -> Result<(), CryptoError> {
        self.remove_cache(account);
        #[cfg(target_os = "macos")]
        if self.uses_os_keychain() {
            let _ = macos_delete_secret(account);
        }
        self.fallback.delete_secret(account)
    }
}

#[cfg(target_os = "macos")]
fn map_macos_keychain_err(err: security_framework::base::Error) -> CryptoError {
    match err.code() {
        ERR_SEC_INTERACTION_NOT_ALLOWED => CryptoError::KeystoreInteractionRequired,
        ERR_SEC_USER_CANCELED | ERR_SEC_AUTH_FAILED => CryptoError::KeystoreAccessDenied,
        _ => CryptoError::Keystore(err.to_string()),
    }
}

#[cfg(target_os = "macos")]
fn macos_get_secret(
    account: &str,
    allow_interaction: bool,
) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
    let _guard = MACOS_KEYCHAIN_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _ui_lock = if !allow_interaction {
        Some(
            security_framework::os::macos::keychain::SecKeychain::disable_user_interaction()
                .map_err(map_macos_keychain_err)?,
        )
    } else {
        None
    };

    match security_framework::passwords::get_generic_password(SERVICE_NAME, account) {
        Ok(bytes) => Ok(Some(Zeroizing::new(bytes))),
        Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
        Err(err) => Err(map_macos_keychain_err(err)),
    }
}

#[cfg(target_os = "macos")]
fn macos_set_secret(account: &str, value: &[u8]) -> Result<(), CryptoError> {
    let _guard = MACOS_KEYCHAIN_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    security_framework::passwords::set_generic_password(SERVICE_NAME, account, value)
        .map_err(map_macos_keychain_err)
}

#[cfg(target_os = "macos")]
fn macos_delete_secret(account: &str) -> Result<(), CryptoError> {
    let _guard = MACOS_KEYCHAIN_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match security_framework::passwords::delete_generic_password(SERVICE_NAME, account) {
        Ok(()) => Ok(()),
        Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
        Err(err) => Err(map_macos_keychain_err(err)),
    }
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| CryptoError::Keystore("secret too large for DPAPI".into()))?,
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: Valid pointers and lengths; `LocalFree` releases the OS-allocated output buffer.
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(CryptoError::Keystore("CryptProtectData failed".into()));
    }
    // SAFETY: `CryptProtectData` succeeded with a non-null `pbData` valid for `cbData` bytes.
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let out = slice.to_vec();
    // SAFETY: `output.pbData` was allocated by `CryptProtectData` and must be freed with `LocalFree`.
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(out)
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len())
            .map_err(|_| CryptoError::Keystore("ciphertext too large for DPAPI".into()))?,
        pbData: ciphertext.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: Valid pointers and lengths; `LocalFree` releases the OS-allocated output buffer.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(CryptoError::Keystore("CryptUnprotectData failed".into()));
    }
    // SAFETY: `CryptUnprotectData` succeeded with a non-null `pbData` valid for `cbData` bytes.
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let out = slice.to_vec();
    // SAFETY: `output.pbData` was allocated by `CryptUnprotectData` and must be freed with `LocalFree`.
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DenyingKeyStore;

    impl KeyStore for DenyingKeyStore {
        fn get_secret(&self, _account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
            Err(CryptoError::KeystoreAccessDenied)
        }

        fn set_secret(&self, _account: &str, _value: &[u8]) -> Result<(), CryptoError> {
            panic!("set_secret must never be called when get_secret is denied");
        }

        fn delete_secret(&self, _account: &str) -> Result<(), CryptoError> {
            Ok(())
        }
    }

    #[test]
    fn memory_keystore_master_key_is_stable() {
        let ks = MemoryKeyStore::default();
        assert!(ks.get_master_key().unwrap().is_none());
        let k1 = ks.get_or_create_master_key().unwrap();
        let k2 = ks.get_or_create_master_key().unwrap();
        assert_eq!(k1.as_slice(), k2.as_slice());
        assert_eq!(ks.get_master_key().unwrap().unwrap().as_slice(), &*k1);
    }

    #[test]
    fn denied_keystore_does_not_overwrite_master_key() {
        let ks = DenyingKeyStore;
        let err = ks.get_or_create_master_key().unwrap_err();
        assert!(matches!(err, CryptoError::KeystoreAccessDenied));
    }

    #[test]
    fn file_keystore_roundtrips_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let ks = FileKeyStore::in_dir(dir.path());
        assert!(!ks.has_entries());
        assert!(ks.get_secret("tok").unwrap().is_none());
        ks.set_secret("tok", b"secret-bytes").unwrap();
        assert!(ks.has_entries());
        assert_eq!(ks.list_accounts().unwrap(), vec!["tok".to_string()]);
        assert_eq!(
            ks.get_secret("tok").unwrap().unwrap().as_slice(),
            b"secret-bytes"
        );
        ks.delete_secret("tok").unwrap();
        assert!(ks.get_secret("tok").unwrap().is_none());
        assert!(!ks.has_entries());
    }

    #[test]
    fn os_keystore_local_mode_caches_and_never_creates_on_read() {
        let dir = tempfile::tempdir().unwrap();
        let ks = OsKeyStore::new(dir.path(), false);
        assert!(!ks.uses_os_keychain());
        assert!(ks.get_master_key_silent().unwrap().is_none());
        assert!(!dir.path().join(FALLBACK_KEYFILE_NAME).exists());

        ks.set_secret("k1", b"val-1").unwrap();
        assert_eq!(ks.cached_secret("k1").unwrap().as_slice(), b"val-1");

        // Deleting on disk still serves from in-memory session cache until cleared.
        std::fs::remove_file(dir.path().join(FALLBACK_KEYFILE_NAME)).unwrap();
        assert_eq!(ks.get_secret("k1").unwrap().unwrap().as_slice(), b"val-1");

        ks.clear_cache();
        assert!(ks.get_secret("k1").unwrap().is_none());
    }

    #[test]
    fn public_identity_roundtrips_without_private_keys() {
        let dir = tempfile::tempdir().unwrap();
        assert!(PublicIdentity::load(dir.path()).is_empty());

        let pub_id = PublicIdentity {
            kem_public_key_b64: Some("kem-pub".into()),
            kem_fingerprint: Some("1122-3344".into()),
            admin_verify_key_b64: Some("admin-pub".into()),
            admin_fingerprint: Some("5566-7788".into()),
        };
        pub_id.save(dir.path()).unwrap();
        let loaded = PublicIdentity::load(dir.path());
        assert_eq!(loaded, pub_id);
        assert!(loaded.is_complete());
        assert_eq!(
            loaded.kem_info(),
            Some(("kem-pub".into(), "1122-3344".into()))
        );
        assert_eq!(
            loaded.admin_info(),
            Some(("admin-pub".into(), "5566-7788".into()))
        );
    }
}
