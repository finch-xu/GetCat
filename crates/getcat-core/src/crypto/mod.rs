//! Post-quantum and hybrid cryptography for GetCat workspaces.
//!
//! - **Key encapsulation (KEM)**: Hybrid `ML-KEM-768 + X25519` (NIST FIPS 203 + X25519) combined
//!   through HKDF-SHA256. Security holds as long as *either* ML-KEM-768 or X25519 remains unbroken,
//!   protecting long-lived Git/S3 ciphertexts against both AI-assisted ECC cryptanalysis and
//!   future quantum computers.
//! - **Admin policy signatures**: Pure post-quantum `ML-DSA-65` (NIST FIPS 204), avoiding single
//!   reliance on 256-bit elliptic-curve signatures.
//! - **Symmetric encryption**: 256-bit `ChaCha20-Poly1305` (quantum-resistant symmetric AEAD).

pub mod keystore;
pub mod leak_guard;
pub mod vault;

use std::num::NonZeroU32;

use aws_lc_rs::{
    aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey},
    agreement::{self, PrivateKey as AgreementPrivateKey, UnparsedPublicKey, X25519},
    hkdf::{self, HKDF_SHA256},
    kem::{Ciphertext, DecapsulationKey, EncapsulationKey, ML_KEM_768},
    pbkdf2::{self, PBKDF2_HMAC_SHA256},
    rand::{SecureRandom, SystemRandom},
    signature::{self, KeyPair, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use crate::model::Ulid;

pub const KEM_ALG_MLKEM768_X25519: &str = "mlkem768x25519";
pub const SIG_ALG_ML_DSA_65: &str = "ml-dsa-65";
pub const ENVELOPE_ALG_V1: &str = "mlkem768x25519+chacha20poly1305";
pub const PASSPHRASE_ENVELOPE_ALG_V1: &str = "pbkdf2-sha256+chacha20poly1305";
pub const PASSPHRASE_KDF_ITERATIONS: u32 = 210_000;

const ML_KEM_768_PUB_LEN: usize = 1184;
const ML_KEM_768_CT_LEN: usize = 1088;
const X25519_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const SALT_LEN: usize = 16;
const ML_DSA_65_SIG_LEN: usize = 3309;

const HYBRID_KEM_INFO: &[u8] = b"getcat-pq-kem-mlkem768x25519-v1";
const ENVELOPE_AAD_PREFIX: &[u8] = b"getcat-envelope-v1:";
const PASSPHRASE_CHECK_TOKEN: &[u8] = b"getcat-passphrase-check-v1";

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("Cryptographic operation failed: {0}")]
    Crypto(String),
    #[error("Invalid key or ciphertext encoding: {0}")]
    InvalidEncoding(String),
    #[error("Signature verification failed")]
    InvalidSignature,
    #[error("No matching recipient key to decrypt this envelope")]
    NoMatchingRecipient,
    #[error("Keystore error: {0}")]
    Keystore(String),
    #[error("OS keychain access was denied or canceled")]
    KeystoreAccessDenied,
    #[error("OS keychain requires user interaction to unlock")]
    KeystoreInteractionRequired,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Computes a short human-readable 8-hex-character fingerprint (e.g. `A3F9-7C12`)
/// from SHA-256 of raw public key bytes.
pub fn key_fingerprint(public_key_bytes: &[u8]) -> String {
    let digest = Sha256::digest(public_key_bytes);
    format!(
        "{:02X}{:02X}-{:02X}{:02X}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

/// Generates `N` cryptographically secure random bytes.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], CryptoError> {
    let rng = SystemRandom::new();
    let mut buf = [0u8; N];
    rng.fill(&mut buf)
        .map_err(|_| CryptoError::Crypto("OS random generator failed".into()))?;
    Ok(buf)
}

/// Encrypts `plaintext` with 256-bit `ChaCha20-Poly1305`, prepending a fresh random 12-byte nonce.
pub fn aead_seal(
    key: &[u8; KEY_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let nonce_bytes: [u8; NONCE_LEN] = random_bytes()?;
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, key)
        .map_err(|_| CryptoError::Crypto("invalid AEAD key".into()))?;
    let less_safe = LessSafeKey::new(unbound);
    let mut in_out = plaintext.to_vec();
    less_safe
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad),
            &mut in_out,
        )
        .map_err(|_| CryptoError::Crypto("AEAD seal failed".into()))?;
    let mut out = Vec::with_capacity(NONCE_LEN + in_out.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&in_out);
    Ok(out)
}

/// Decrypts a blob produced by [`aead_seal`].
pub fn aead_open(
    key: &[u8; KEY_LEN],
    aad: &[u8],
    blob: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if blob.len() < NONCE_LEN + CHACHA20_POLY1305.tag_len() {
        return Err(CryptoError::InvalidEncoding("ciphertext too short".into()));
    }
    let (nonce_slice, ct) = blob.split_at(NONCE_LEN);
    let nonce_bytes: [u8; NONCE_LEN] = nonce_slice
        .try_into()
        .map_err(|_| CryptoError::InvalidEncoding("invalid nonce".into()))?;
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, key)
        .map_err(|_| CryptoError::Crypto("invalid AEAD key".into()))?;
    let less_safe = LessSafeKey::new(unbound);
    let mut buf = Zeroizing::new(ct.to_vec());
    let plain = less_safe
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad),
            &mut buf,
        )
        .map_err(|_| CryptoError::Crypto("AEAD authentication failed".into()))?;
    let len = plain.len();
    buf.truncate(len);
    Ok(buf)
}

/// Hybrid `ML-KEM-768 + X25519` private identity used to decrypt shared workspace envelopes.
#[derive(Clone)]
pub struct HybridKemKeyPair {
    /// Raw ML-KEM-768 decapsulation key bytes (2400 bytes).
    ml_kem_secret: Zeroizing<Vec<u8>>,
    /// Raw X25519 private key bytes (32 bytes).
    x25519_secret: Zeroizing<[u8; X25519_LEN]>,
    /// Cached public key bytes: `ml_kem_pub (1184) || x25519_pub (32)`.
    public_key: Vec<u8>,
}

impl std::fmt::Debug for HybridKemKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridKemKeyPair")
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

/// Serializable representation of [`HybridKemKeyPair`] for secure storage in an encrypted keystore.
#[derive(Serialize, Deserialize)]
struct StoredKemKey {
    alg: String,
    ml_kem_secret_b64: String,
    ml_kem_public_b64: String,
    x25519_secret_b64: String,
}

impl HybridKemKeyPair {
    /// Generates a fresh `ML-KEM-768 + X25519` hybrid key pair.
    pub fn generate() -> Result<Self, CryptoError> {
        let ml_dk = DecapsulationKey::generate(&ML_KEM_768)
            .map_err(|_| CryptoError::Crypto("ML-KEM-768 keygen failed".into()))?;
        let ml_pub = ml_dk
            .encapsulation_key()
            .and_then(|ek| ek.key_bytes())
            .map_err(|_| CryptoError::Crypto("ML-KEM-768 pubkey export failed".into()))?;
        let ml_sec = ml_dk
            .key_bytes()
            .map_err(|_| CryptoError::Crypto("ML-KEM-768 secret export failed".into()))?;

        let x_sec: [u8; X25519_LEN] = random_bytes()?;
        let x_priv = AgreementPrivateKey::from_private_key(&X25519, &x_sec)
            .map_err(|_| CryptoError::Crypto("X25519 keygen failed".into()))?;
        let x_pub = x_priv
            .compute_public_key()
            .map_err(|_| CryptoError::Crypto("X25519 pubkey failed".into()))?;

        let mut public_key = Vec::with_capacity(ML_KEM_768_PUB_LEN + X25519_LEN);
        public_key.extend_from_slice(ml_pub.as_ref());
        public_key.extend_from_slice(x_pub.as_ref());

        Ok(Self {
            ml_kem_secret: Zeroizing::new(ml_sec.as_ref().to_vec()),
            x25519_secret: Zeroizing::new(x_sec),
            public_key,
        })
    }

    pub fn to_secret_bytes(&self) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let stored = StoredKemKey {
            alg: KEM_ALG_MLKEM768_X25519.into(),
            ml_kem_secret_b64: B64.encode(&*self.ml_kem_secret),
            ml_kem_public_b64: B64.encode(&self.public_key[..ML_KEM_768_PUB_LEN]),
            x25519_secret_b64: B64.encode(*self.x25519_secret),
        };
        Ok(Zeroizing::new(serde_json::to_vec(&stored)?))
    }

    pub fn from_secret_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let stored: StoredKemKey = serde_json::from_slice(bytes)?;
        if stored.alg != KEM_ALG_MLKEM768_X25519 {
            return Err(CryptoError::InvalidEncoding(format!(
                "unsupported KEM algorithm: {}",
                stored.alg
            )));
        }
        let ml_sec = Zeroizing::new(
            B64.decode(&stored.ml_kem_secret_b64)
                .map_err(|e| CryptoError::InvalidEncoding(e.to_string()))?,
        );
        let ml_pub = B64
            .decode(&stored.ml_kem_public_b64)
            .map_err(|e| CryptoError::InvalidEncoding(e.to_string()))?;
        let x_vec = Zeroizing::new(
            B64.decode(&stored.x25519_secret_b64)
                .map_err(|e| CryptoError::InvalidEncoding(e.to_string()))?,
        );
        let x_sec: [u8; X25519_LEN] = x_vec
            .as_slice()
            .try_into()
            .map_err(|_| CryptoError::InvalidEncoding("invalid X25519 secret length".into()))?;

        // Validate both ML-KEM secret and public keys against AWS-LC.
        let _ = DecapsulationKey::new(&ML_KEM_768, &ml_sec)
            .map_err(|_| CryptoError::InvalidEncoding("invalid ML-KEM-768 secret key".into()))?;
        let _ = EncapsulationKey::new(&ML_KEM_768, &ml_pub)
            .map_err(|_| CryptoError::InvalidEncoding("invalid ML-KEM-768 public key".into()))?;

        let x_priv = AgreementPrivateKey::from_private_key(&X25519, &x_sec)
            .map_err(|_| CryptoError::InvalidEncoding("invalid X25519 secret key".into()))?;
        let x_pub = x_priv
            .compute_public_key()
            .map_err(|_| CryptoError::Crypto("X25519 pubkey failed".into()))?;

        let mut public_key = Vec::with_capacity(ML_KEM_768_PUB_LEN + X25519_LEN);
        public_key.extend_from_slice(&ml_pub);
        public_key.extend_from_slice(x_pub.as_ref());

        Ok(Self {
            ml_kem_secret: ml_sec,
            x25519_secret: Zeroizing::new(x_sec),
            public_key,
        })
    }

    pub fn public_key_bytes(&self) -> &[u8] {
        &self.public_key
    }

    pub fn public_key_b64(&self) -> String {
        B64.encode(&self.public_key)
    }

    pub fn fingerprint(&self) -> String {
        key_fingerprint(&self.public_key)
    }

    /// Decapsulates a hybrid ciphertext produced by [`hybrid_encapsulate`].
    pub fn decapsulate(&self, ciphertext: &[u8]) -> Result<Zeroizing<[u8; KEY_LEN]>, CryptoError> {
        if ciphertext.len() != X25519_LEN + ML_KEM_768_CT_LEN {
            return Err(CryptoError::InvalidEncoding(
                "invalid hybrid KEM ciphertext length".into(),
            ));
        }
        let (ephem_x_pub, ml_ct) = ciphertext.split_at(X25519_LEN);
        let ml_dk = DecapsulationKey::new(&ML_KEM_768, &self.ml_kem_secret)
            .map_err(|_| CryptoError::Crypto("invalid ML-KEM-768 decapsulation key".into()))?;
        let ml_ss = ml_dk
            .decapsulate(Ciphertext::from(ml_ct))
            .map_err(|_| CryptoError::Crypto("ML-KEM-768 decapsulation failed".into()))?;

        let x_priv = AgreementPrivateKey::from_private_key(&X25519, &*self.x25519_secret)
            .map_err(|_| CryptoError::Crypto("invalid X25519 secret key".into()))?;
        let peer_pub = UnparsedPublicKey::new(&X25519, ephem_x_pub);
        let recipient_x_pub = &self.public_key[ML_KEM_768_PUB_LEN..];

        let mut x_ss = Zeroizing::new([0u8; X25519_LEN]);
        agreement::agree(
            &x_priv,
            peer_pub,
            CryptoError::Crypto("X25519 agreement failed".into()),
            |shared| {
                if shared.len() != X25519_LEN {
                    return Err(CryptoError::Crypto(
                        "unexpected X25519 shared length".into(),
                    ));
                }
                x_ss.copy_from_slice(shared);
                Ok(())
            },
        )?;

        combine_hybrid_secret(ml_ss.as_ref(), &*x_ss, ml_ct, ephem_x_pub, recipient_x_pub)
    }
}

/// Encapsulates a fresh 32-byte shared secret to a recipient's hybrid public key
/// (`ml_kem_768_pub (1184) || x25519_pub (32)`).
pub fn hybrid_encapsulate(
    recipient_public_key: &[u8],
) -> Result<(Vec<u8>, Zeroizing<[u8; KEY_LEN]>), CryptoError> {
    if recipient_public_key.len() != ML_KEM_768_PUB_LEN + X25519_LEN {
        return Err(CryptoError::InvalidEncoding(
            "invalid hybrid KEM public key length".into(),
        ));
    }
    let (ml_pub_bytes, recipient_x_pub) = recipient_public_key.split_at(ML_KEM_768_PUB_LEN);
    let ml_ek = EncapsulationKey::new(&ML_KEM_768, ml_pub_bytes)
        .map_err(|_| CryptoError::InvalidEncoding("invalid ML-KEM-768 public key".into()))?;
    let (ml_ct, ml_ss) = ml_ek
        .encapsulate()
        .map_err(|_| CryptoError::Crypto("ML-KEM-768 encapsulation failed".into()))?;

    let ephem_x_priv = AgreementPrivateKey::generate(&X25519)
        .map_err(|_| CryptoError::Crypto("ephemeral X25519 keygen failed".into()))?;
    let ephem_x_pub = ephem_x_priv
        .compute_public_key()
        .map_err(|_| CryptoError::Crypto("ephemeral X25519 pubkey failed".into()))?;
    let peer_pub = UnparsedPublicKey::new(&X25519, recipient_x_pub);

    let mut x_ss = Zeroizing::new([0u8; X25519_LEN]);
    agreement::agree(
        &ephem_x_priv,
        peer_pub,
        CryptoError::Crypto("X25519 agreement failed".into()),
        |shared| {
            if shared.len() != X25519_LEN {
                return Err(CryptoError::Crypto(
                    "unexpected X25519 shared length".into(),
                ));
            }
            x_ss.copy_from_slice(shared);
            Ok(())
        },
    )?;

    let shared = combine_hybrid_secret(
        ml_ss.as_ref(),
        &*x_ss,
        ml_ct.as_ref(),
        ephem_x_pub.as_ref(),
        recipient_x_pub,
    )?;

    let mut ciphertext = Vec::with_capacity(X25519_LEN + ML_KEM_768_CT_LEN);
    ciphertext.extend_from_slice(ephem_x_pub.as_ref());
    ciphertext.extend_from_slice(ml_ct.as_ref());
    Ok((ciphertext, shared))
}

fn combine_hybrid_secret(
    ml_ss: &[u8],
    x_ss: &[u8],
    ml_ct: &[u8],
    ephem_x_pub: &[u8],
    recipient_x_pub: &[u8],
) -> Result<Zeroizing<[u8; KEY_LEN]>, CryptoError> {
    let mut ikm = Zeroizing::new(Vec::with_capacity(
        ml_ss.len() + x_ss.len() + ml_ct.len() + ephem_x_pub.len() + recipient_x_pub.len(),
    ));
    ikm.extend_from_slice(ml_ss);
    ikm.extend_from_slice(x_ss);
    ikm.extend_from_slice(ml_ct);
    ikm.extend_from_slice(ephem_x_pub);
    ikm.extend_from_slice(recipient_x_pub);

    let salt = hkdf::Salt::new(HKDF_SHA256, b"getcat-pq-kem-salt-v1");
    let prk = salt.extract(&ikm);
    let info = [HYBRID_KEM_INFO];
    let okm = prk
        .expand(&info, HKDF_SHA256)
        .map_err(|_| CryptoError::Crypto("HKDF expand failed".into()))?;
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    okm.fill(key.as_mut())
        .map_err(|_| CryptoError::Crypto("HKDF fill failed".into()))?;
    Ok(key)
}

/// Pure post-quantum `ML-DSA-65` (FIPS 204) signing key pair backed by a 32-byte root seed.
#[derive(Clone)]
pub struct AdminSigningKeyPair {
    seed: Zeroizing<[u8; 32]>,
    public_key: Vec<u8>,
}

impl std::fmt::Debug for AdminSigningKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminSigningKeyPair")
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

impl AdminSigningKeyPair {
    /// Generates a fresh 32-byte seed and derives the corresponding `ML-DSA-65` key pair.
    pub fn generate() -> Result<Self, CryptoError> {
        let seed: [u8; 32] = random_bytes()?;
        Self::from_seed(seed)
    }

    pub fn from_seed(seed: [u8; 32]) -> Result<Self, CryptoError> {
        let seed = Zeroizing::new(seed);
        let kp = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &*seed)
            .map_err(|_| CryptoError::Crypto("ML-DSA-65 seed expansion failed".into()))?;
        let public_key = kp.public_key().as_ref().to_vec();
        Ok(Self { seed, public_key })
    }

    pub fn seed_bytes(&self) -> &[u8; 32] {
        &self.seed
    }

    pub fn seed_b64(&self) -> String {
        B64.encode(*self.seed)
    }

    pub fn from_seed_b64(encoded: &str) -> Result<Self, CryptoError> {
        let mut raw = B64
            .decode(encoded.trim())
            .map_err(|e| CryptoError::InvalidEncoding(e.to_string()))?;
        let seed: [u8; 32] = raw
            .as_slice()
            .try_into()
            .map_err(|_| CryptoError::InvalidEncoding("ML-DSA-65 seed must be 32 bytes".into()))?;
        raw.zeroize();
        Self::from_seed(seed)
    }

    pub fn public_key_bytes(&self) -> &[u8] {
        &self.public_key
    }

    pub fn public_key_b64(&self) -> String {
        B64.encode(&self.public_key)
    }

    pub fn fingerprint(&self) -> String {
        key_fingerprint(&self.public_key)
    }

    /// Signs `message` with `ML-DSA-65`.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let kp = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &*self.seed)
            .map_err(|_| CryptoError::Crypto("ML-DSA-65 key reconstruction failed".into()))?;
        let mut sig = vec![0u8; ML_DSA_65_SIG_LEN];
        let written = kp
            .sign(message, &mut sig)
            .map_err(|_| CryptoError::Crypto("ML-DSA-65 signing failed".into()))?;
        sig.truncate(written);
        Ok(sig)
    }
}

/// Verifies an `ML-DSA-65` signature over `message`.
pub fn verify_ml_dsa_65(
    public_key: &[u8],
    message: &[u8],
    signature_bytes: &[u8],
) -> Result<(), CryptoError> {
    let verifier = signature::UnparsedPublicKey::new(&ML_DSA_65, public_key);
    verifier
        .verify(message, signature_bytes)
        .map_err(|_| CryptoError::InvalidSignature)
}

/// One recipient's wrapped copy of the envelope data encryption key (DEK).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeRecipient {
    pub recipient_id: Ulid,
    pub kem_ciphertext_b64: String,
    pub wrapped_dek_b64: String,
}

/// Multi-recipient post-quantum encrypted envelope (used for `secrets.shared.enc` and E2EE sync).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedEnvelope {
    pub alg: String,
    pub workspace_id: Ulid,
    pub recipients: Vec<EnvelopeRecipient>,
    pub payload_b64: String,
}

/// Encrypts `plaintext` for every `(recipient_id, kem_public_key_bytes)` pair using
/// `ML-KEM-768 + X25519` hybrid key encapsulation and `ChaCha20-Poly1305` AEAD.
pub fn seal_envelope(
    workspace_id: Ulid,
    recipients: &[(Ulid, Vec<u8>)],
    plaintext: &[u8],
) -> Result<EncryptedEnvelope, CryptoError> {
    if recipients.is_empty() {
        return Err(CryptoError::InvalidEncoding(
            "envelope must have at least one recipient".into(),
        ));
    }
    let dek = Zeroizing::new(random_bytes::<KEY_LEN>()?);
    let aad = envelope_aad(workspace_id);
    let payload = aead_seal(&dek, &aad, plaintext)?;

    let mut wrapped = Vec::with_capacity(recipients.len());
    for (recipient_id, pub_key) in recipients {
        let (kem_ct, kek) = hybrid_encapsulate(pub_key)?;
        let wrap_aad = recipient_wrap_aad(workspace_id, *recipient_id);
        let wrapped_dek = aead_seal(&kek, &wrap_aad, &*dek)?;
        wrapped.push(EnvelopeRecipient {
            recipient_id: *recipient_id,
            kem_ciphertext_b64: B64.encode(&kem_ct),
            wrapped_dek_b64: B64.encode(&wrapped_dek),
        });
    }

    Ok(EncryptedEnvelope {
        alg: ENVELOPE_ALG_V1.into(),
        workspace_id,
        recipients: wrapped,
        payload_b64: B64.encode(&payload),
    })
}

/// Decrypts an [`EncryptedEnvelope`] using `identity` (matching either `recipient_id` if provided,
/// or trying all slots).
pub fn open_envelope(
    envelope: &EncryptedEnvelope,
    recipient_id: Option<Ulid>,
    identity: &HybridKemKeyPair,
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if envelope.alg != ENVELOPE_ALG_V1 {
        return Err(CryptoError::InvalidEncoding(format!(
            "unsupported envelope algorithm: {}",
            envelope.alg
        )));
    }
    let aad = envelope_aad(envelope.workspace_id);
    let payload = B64
        .decode(&envelope.payload_b64)
        .map_err(|e| CryptoError::InvalidEncoding(e.to_string()))?;

    for slot in &envelope.recipients {
        if let Some(expected) = recipient_id
            && slot.recipient_id != expected
        {
            continue;
        }
        let Ok(kem_ct) = B64.decode(&slot.kem_ciphertext_b64) else {
            continue;
        };
        let Ok(wrapped_dek) = B64.decode(&slot.wrapped_dek_b64) else {
            continue;
        };
        let Ok(kek) = identity.decapsulate(&kem_ct) else {
            continue;
        };
        let wrap_aad = recipient_wrap_aad(envelope.workspace_id, slot.recipient_id);
        if let Ok(dek_vec) = aead_open(&kek, &wrap_aad, &wrapped_dek)
            && dek_vec.len() == KEY_LEN
        {
            let mut dek = Zeroizing::new([0u8; KEY_LEN]);
            dek.copy_from_slice(&dek_vec);
            return aead_open(&dek, &aad, &payload);
        }
    }

    Err(CryptoError::NoMatchingRecipient)
}

fn envelope_aad(workspace_id: Ulid) -> Vec<u8> {
    let mut aad = Vec::with_capacity(ENVELOPE_AAD_PREFIX.len() + 26);
    aad.extend_from_slice(ENVELOPE_AAD_PREFIX);
    aad.extend_from_slice(workspace_id.to_string().as_bytes());
    aad
}

fn recipient_wrap_aad(workspace_id: Ulid, recipient_id: Ulid) -> Vec<u8> {
    format!("getcat-dek-wrap-v1:{workspace_id}:{recipient_id}").into_bytes()
}

pub fn decode_b64(input: &str) -> Result<Vec<u8>, CryptoError> {
    B64.decode(input.trim())
        .map_err(|e| CryptoError::InvalidEncoding(e.to_string()))
}

pub fn encode_b64(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

/// Passphrase-encrypted envelope using PBKDF2-HMAC-SHA256 + 256-bit `ChaCha20-Poly1305`.
///
/// Used when a small team selects shared-passphrase encryption (`WorkspaceEncryptionMode::Passphrase`)
/// instead of per-member public-key exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassphraseEnvelope {
    pub alg: String,
    pub workspace_id: Ulid,
    pub salt_b64: String,
    pub iterations: u32,
    pub payload_b64: String,
}

fn passphrase_aad(workspace_id: Ulid, salt: &[u8], iterations: u32) -> Vec<u8> {
    let mut aad = format!("getcat-passphrase-v1:{workspace_id}:{iterations}:").into_bytes();
    aad.extend_from_slice(salt);
    aad
}

/// Derives a 256-bit AEAD key from `passphrase` and `salt` via PBKDF2-HMAC-SHA256.
pub fn derive_passphrase_key(
    passphrase: &str,
    salt: &[u8],
    iterations: u32,
) -> Result<Zeroizing<[u8; KEY_LEN]>, CryptoError> {
    if passphrase.is_empty() {
        return Err(CryptoError::InvalidEncoding(
            "passphrase cannot be empty".into(),
        ));
    }
    let iters = NonZeroU32::new(iterations).ok_or_else(|| {
        CryptoError::InvalidEncoding("KDF iteration count must be non-zero".into())
    })?;
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        iters,
        salt,
        passphrase.as_bytes(),
        key.as_mut(),
    );
    Ok(key)
}

/// Encrypts `plaintext` with a passphrase-derived 256-bit key (`PBKDF2-HMAC-SHA256 + ChaCha20-Poly1305`).
pub fn seal_passphrase_envelope(
    workspace_id: Ulid,
    passphrase: &str,
    plaintext: &[u8],
) -> Result<PassphraseEnvelope, CryptoError> {
    let salt: [u8; SALT_LEN] = random_bytes()?;
    let key = derive_passphrase_key(passphrase, &salt, PASSPHRASE_KDF_ITERATIONS)?;
    let aad = passphrase_aad(workspace_id, &salt, PASSPHRASE_KDF_ITERATIONS);
    let payload = aead_seal(&key, &aad, plaintext)?;
    Ok(PassphraseEnvelope {
        alg: PASSPHRASE_ENVELOPE_ALG_V1.into(),
        workspace_id,
        salt_b64: B64.encode(salt),
        iterations: PASSPHRASE_KDF_ITERATIONS,
        payload_b64: B64.encode(&payload),
    })
}

/// Decrypts a [`PassphraseEnvelope`] using `passphrase`.
pub fn open_passphrase_envelope(
    envelope: &PassphraseEnvelope,
    passphrase: &str,
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if envelope.alg != PASSPHRASE_ENVELOPE_ALG_V1 {
        return Err(CryptoError::InvalidEncoding(format!(
            "unsupported passphrase envelope algorithm: {}",
            envelope.alg
        )));
    }
    let salt = decode_b64(&envelope.salt_b64)?;
    if salt.len() < 8 {
        return Err(CryptoError::InvalidEncoding(
            "passphrase salt too short".into(),
        ));
    }
    let payload = decode_b64(&envelope.payload_b64)?;
    let key = derive_passphrase_key(passphrase, &salt, envelope.iterations)?;
    let aad = passphrase_aad(envelope.workspace_id, &salt, envelope.iterations);
    aead_open(&key, &aad, &payload)
}

/// Creates a verification check envelope stored in `workspace.meta.json` so opening an existing
/// passphrase-encrypted workspace can verify the passphrase immediately.
pub fn create_passphrase_check(
    workspace_id: Ulid,
    passphrase: &str,
) -> Result<PassphraseEnvelope, CryptoError> {
    seal_passphrase_envelope(workspace_id, passphrase, PASSPHRASE_CHECK_TOKEN)
}

/// Verifies `passphrase` against a stored passphrase check envelope.
pub fn verify_passphrase_check(
    envelope: &PassphraseEnvelope,
    workspace_id: Ulid,
    passphrase: &str,
) -> bool {
    if envelope.workspace_id != workspace_id {
        return false;
    }
    open_passphrase_envelope(envelope, passphrase)
        .is_ok_and(|plain| plain.as_slice() == PASSPHRASE_CHECK_TOKEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aead_roundtrip_and_tamper_detection() {
        let key = random_bytes::<32>().unwrap();
        let blob = aead_seal(&key, b"aad", b"top-secret-token").unwrap();
        let plain = aead_open(&key, b"aad", &blob).unwrap();
        assert_eq!(plain.as_slice(), b"top-secret-token");

        // Wrong AAD fails authentication.
        assert!(aead_open(&key, b"wrong", &blob).is_err());

        // Flipped bit fails authentication.
        let mut tampered = blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(aead_open(&key, b"aad", &tampered).is_err());
    }

    #[test]
    fn hybrid_mlkem768_x25519_roundtrip_and_serialization() {
        let kp = HybridKemKeyPair::generate().unwrap();
        assert_eq!(kp.public_key_bytes().len(), ML_KEM_768_PUB_LEN + X25519_LEN);
        assert_eq!(kp.fingerprint().len(), 9); // XXXX-XXXX

        let serialized = kp.to_secret_bytes().unwrap();
        let restored = HybridKemKeyPair::from_secret_bytes(&serialized).unwrap();
        assert_eq!(restored.public_key_bytes(), kp.public_key_bytes());

        let (ct, ss_sender) = hybrid_encapsulate(kp.public_key_bytes()).unwrap();
        let ss_receiver = restored.decapsulate(&ct).unwrap();
        assert_eq!(ss_sender.as_slice(), ss_receiver.as_slice());
    }

    #[test]
    fn ml_dsa_65_sign_and_verify_detects_tampering() {
        let admin = AdminSigningKeyPair::generate().unwrap();
        let restored = AdminSigningKeyPair::from_seed_b64(&admin.seed_b64()).unwrap();
        assert_eq!(restored.public_key_bytes(), admin.public_key_bytes());

        let msg = b"workspace-policy-v1";
        let sig = restored.sign(msg).unwrap();
        verify_ml_dsa_65(admin.public_key_bytes(), msg, &sig).unwrap();

        assert!(matches!(
            verify_ml_dsa_65(admin.public_key_bytes(), b"tampered-policy", &sig),
            Err(CryptoError::InvalidSignature)
        ));
    }

    #[test]
    fn multi_recipient_envelope_allows_authorized_and_blocks_revoked() {
        let ws = Ulid::generate();
        let alice = HybridKemKeyPair::generate().unwrap();
        let bob = HybridKemKeyPair::generate().unwrap();
        let mallory = HybridKemKeyPair::generate().unwrap();
        let alice_id = Ulid::generate();
        let bob_id = Ulid::generate();

        let env = seal_envelope(
            ws,
            &[
                (alice_id, alice.public_key_bytes().to_vec()),
                (bob_id, bob.public_key_bytes().to_vec()),
            ],
            br#"{"API_KEY":"sk-live-123"}"#,
        )
        .unwrap();

        assert_eq!(
            open_envelope(&env, Some(alice_id), &alice)
                .unwrap()
                .as_slice(),
            br#"{"API_KEY":"sk-live-123"}"#
        );
        assert_eq!(
            open_envelope(&env, None, &bob).unwrap().as_slice(),
            br#"{"API_KEY":"sk-live-123"}"#
        );
        assert!(matches!(
            open_envelope(&env, None, &mallory),
            Err(CryptoError::NoMatchingRecipient)
        ));
    }

    #[test]
    fn passphrase_envelope_roundtrip_and_check_verification() {
        let ws = Ulid::generate();
        let env = seal_passphrase_envelope(ws, "correct-horse-battery", b"secret-json").unwrap();
        let plain = open_passphrase_envelope(&env, "correct-horse-battery").unwrap();
        assert_eq!(plain.as_slice(), b"secret-json");
        assert!(open_passphrase_envelope(&env, "wrong-passphrase").is_err());

        let check = create_passphrase_check(ws, "team-pass-42").unwrap();
        assert!(verify_passphrase_check(&check, ws, "team-pass-42"));
        assert!(!verify_passphrase_check(&check, ws, "wrong"));
        assert!(!verify_passphrase_check(
            &check,
            Ulid::generate(),
            "team-pass-42"
        ));
    }
}
