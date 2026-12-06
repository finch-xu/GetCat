//! Secure key storage backed by the host OS keychain when available, with a strict `0600`
//! local fallback file for headless / portable environments and an in-memory implementation
//! for deterministic unit tests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto::{CryptoError, decode_b64, encode_b64, random_bytes};
use crate::store::disk::write_atomic;

const SERVICE_NAME: &str = "com.getcat.app";
const MASTER_KEY_ACCOUNT: &str = "local-vault-master-key";
const FALLBACK_KEYFILE_NAME: &str = ".keystore.local.json";

/// Storage abstraction for sensitive key material (vault master keys, KEM/signing identities,
/// and sync backend credentials).
pub trait KeyStore: Send + Sync {
    fn get_secret(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError>;
    fn set_secret(&self, account: &str, value: &[u8]) -> Result<(), CryptoError>;
    fn delete_secret(&self, account: &str) -> Result<(), CryptoError>;

    /// Loads or lazily creates the 32-byte local vault master key.
    fn get_or_create_master_key(&self) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
        if let Some(existing) = self.get_secret(MASTER_KEY_ACCOUNT)?
            && existing.len() == 32
        {
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&existing);
            return Ok(key);
        }
        let key = Zeroizing::new(random_bytes::<32>()?);
        self.set_secret(MASTER_KEY_ACCOUNT, &*key)?;
        Ok(key)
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

/// Strict `0600` file-backed keystore (used as a fallback on headless Linux, portable builds,
/// or when the OS keychain refuses access).
#[derive(Clone)]
pub struct FileKeyStore {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl FileKeyStore {
    pub fn in_dir(app_data_dir: &std::path::Path) -> Self {
        Self {
            path: app_data_dir.join(FALLBACK_KEYFILE_NAME),
            lock: Arc::new(Mutex::new(())),
        }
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
}

impl KeyStore for FileKeyStore {
    fn get_secret(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let file = self.read_file()?;
        match file.entries.get(account) {
            Some(encoded) => {
                let raw = decode_b64(encoded)?;
                #[cfg(windows)]
                let raw = dpapi_unprotect(&raw).unwrap_or(raw);
                Ok(Some(Zeroizing::new(raw)))
            }
            None => Ok(None),
        }
    }

    fn set_secret(&self, account: &str, value: &[u8]) -> Result<(), CryptoError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.read_file()?;
        file.version = 1;
        #[cfg(windows)]
        let to_store = dpapi_protect(value).unwrap_or_else(|_| value.to_vec());
        #[cfg(not(windows))]
        let to_store = value.to_vec();
        file.entries
            .insert(account.to_string(), encode_b64(&to_store));
        self.write_file(&file)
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

/// Platform-native keystore that prefers macOS Keychain / Windows DPAPI and transparently falls
/// back to a `0600` local file when OS keychain services are unavailable.
#[derive(Clone)]
pub struct OsKeyStore {
    fallback: FileKeyStore,
    prefer_os: bool,
}

impl OsKeyStore {
    /// Creates an OS-backed keystore using `app_data_dir` for the fallback file (and Windows DPAPI blobs).
    pub fn new(app_data_dir: &std::path::Path, prefer_os: bool) -> Self {
        Self {
            fallback: FileKeyStore::in_dir(app_data_dir),
            prefer_os,
        }
    }
}

impl KeyStore for OsKeyStore {
    fn get_secret(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        #[cfg(target_os = "macos")]
        if self.prefer_os {
            match security_framework::passwords::get_generic_password(SERVICE_NAME, account) {
                Ok(bytes) => return Ok(Some(Zeroizing::new(bytes))),
                Err(err) => {
                    // errSecItemNotFound (-25300): check fallback in case key was created offline.
                    tracing::debug!(%err, account, "macOS keychain lookup missed; checking fallback");
                }
            }
        }
        let _ = (SERVICE_NAME, self.prefer_os);
        self.fallback.get_secret(account)
    }

    fn set_secret(&self, account: &str, value: &[u8]) -> Result<(), CryptoError> {
        #[cfg(target_os = "macos")]
        if self.prefer_os {
            match security_framework::passwords::set_generic_password(SERVICE_NAME, account, value)
            {
                Ok(()) => return Ok(()),
                Err(err) => {
                    tracing::warn!(%err, account, "macOS keychain write failed; using 0600 fallback");
                }
            }
        }
        self.fallback.set_secret(account, value)
    }

    fn delete_secret(&self, account: &str) -> Result<(), CryptoError> {
        #[cfg(target_os = "macos")]
        if self.prefer_os {
            let _ = security_framework::passwords::delete_generic_password(SERVICE_NAME, account);
        }
        self.fallback.delete_secret(account)
    }
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    use windows_sys::Win32::System::Memory::LocalFree;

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
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(CryptoError::Keystore("CryptProtectData failed".into()));
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let out = slice.to_vec();
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(out)
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };
    use windows_sys::Win32::System::Memory::LocalFree;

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
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(CryptoError::Keystore("CryptUnprotectData failed".into()));
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let out = slice.to_vec();
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_keystore_master_key_is_stable() {
        let ks = MemoryKeyStore::default();
        let k1 = ks.get_or_create_master_key().unwrap();
        let k2 = ks.get_or_create_master_key().unwrap();
        assert_eq!(k1.as_slice(), k2.as_slice());
    }

    #[test]
    fn file_keystore_roundtrips_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let ks = FileKeyStore::in_dir(dir.path());
        assert!(ks.get_secret("tok").unwrap().is_none());
        ks.set_secret("tok", b"secret-bytes").unwrap();
        assert_eq!(
            ks.get_secret("tok").unwrap().unwrap().as_slice(),
            b"secret-bytes"
        );
        ks.delete_secret("tok").unwrap();
        assert!(ks.get_secret("tok").unwrap().is_none());
    }
}
