//! Dynamic JWT Bearer signing (RFC 7519 / RFC 7515 / RFC 8037) using `aws-lc-rs` and `base64`.
//!
//! Supports HMAC (`HS256`, `HS384`, `HS512`) and asymmetric PEM private keys (`RS256`, `ES256`,
//! `EdDSA`). Automatically injects `iat` (Unix seconds) into the JSON claims object when absent.

use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::hmac;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, Ed25519KeyPair, RSA_PKCS1_SHA256,
};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::pem::PemObject;
use serde_json::{Map, Value};

use crate::model::JwtAlgorithm;

/// Configuration for dynamic JWT Bearer signing (after `{{var}}` resolution).
#[derive(Clone, PartialEq, Eq)]
pub struct JwtConfig {
    pub algorithm: JwtAlgorithm,
    pub secret: String,
    pub secret_base64: bool,
    pub payload: String,
    pub header_prefix: String,
}

impl std::fmt::Debug for JwtConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtConfig")
            .field("algorithm", &self.algorithm)
            .field("secret_base64", &self.secret_base64)
            .field("header_prefix", &self.header_prefix)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JwtError {
    #[error("JWT payload must be a JSON object: {0}")]
    InvalidPayload(String),
    #[error("invalid JWT signing key: {0}")]
    InvalidKey(String),
    #[error("JWT signing failed: {0}")]
    Sign(String),
}

/// Formats the `Authorization` header value for a signed JWT token.
pub fn authorization_header_value(header_prefix: &str, token: &str) -> String {
    let prefix = header_prefix.trim();
    if prefix.is_empty() {
        token.to_string()
    } else {
        format!("{prefix} {token}")
    }
}

/// Signs a JWT using the current system wall-clock time for auto-injected `iat`.
pub fn sign_jwt(config: &JwtConfig) -> Result<String, JwtError> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    sign_jwt_at(config, now_secs)
}

/// Signs a JWT with an explicit Unix timestamp (seconds) for deterministic testing.
pub fn sign_jwt_at(config: &JwtConfig, now_secs: u64) -> Result<String, JwtError> {
    let header_json = format!(r#"{{"alg":"{}","typ":"JWT"}}"#, config.algorithm.as_str());
    let payload_bytes = prepare_payload(&config.payload, now_secs)?;

    let header_b64 = URL_SAFE_NO_PAD.encode(header_json.as_bytes());
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_bytes);
    let signing_input = format!("{header_b64}.{payload_b64}");

    let signature = match config.algorithm {
        JwtAlgorithm::Hs256 => sign_hmac(config, &hmac::HMAC_SHA256, signing_input.as_bytes())?,
        JwtAlgorithm::Hs384 => sign_hmac(config, &hmac::HMAC_SHA384, signing_input.as_bytes())?,
        JwtAlgorithm::Hs512 => sign_hmac(config, &hmac::HMAC_SHA512, signing_input.as_bytes())?,
        JwtAlgorithm::Rs256 => sign_rs256(config, signing_input.as_bytes())?,
        JwtAlgorithm::Es256 => sign_es256(config, signing_input.as_bytes())?,
        JwtAlgorithm::EdDsa => sign_eddsa(config, signing_input.as_bytes())?,
    };

    let sig_b64 = URL_SAFE_NO_PAD.encode(&signature);
    Ok(format!("{signing_input}.{sig_b64}"))
}

fn prepare_payload(raw: &str, now_secs: u64) -> Result<Vec<u8>, JwtError> {
    let trimmed = raw.trim();
    let mut map = if trimmed.is_empty() {
        Map::new()
    } else {
        let stripped = crate::body::jsonc::strip_json_comments(trimmed);
        let value: Value =
            serde_json::from_str(&stripped).map_err(|e| JwtError::InvalidPayload(e.to_string()))?;
        match value {
            Value::Object(m) => m,
            other => {
                return Err(JwtError::InvalidPayload(format!(
                    "expected JSON object, got {}",
                    value_kind(&other)
                )));
            }
        }
    };
    if !map.contains_key("iat") {
        map.insert("iat".to_string(), Value::Number(now_secs.into()));
    }
    serde_json::to_vec(&Value::Object(map)).map_err(|e| JwtError::InvalidPayload(e.to_string()))
}

fn value_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn decode_base64_flexible(input: &str) -> Result<Vec<u8>, JwtError> {
    let compact: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    STANDARD
        .decode(&compact)
        .or_else(|_| STANDARD_NO_PAD.decode(&compact))
        .or_else(|_| URL_SAFE.decode(&compact))
        .or_else(|_| URL_SAFE_NO_PAD.decode(&compact))
        .map_err(|e| JwtError::InvalidKey(format!("invalid base64 secret: {e}")))
}

fn hmac_key_bytes(config: &JwtConfig) -> Result<Vec<u8>, JwtError> {
    let bytes = if config.secret_base64 {
        decode_base64_flexible(&config.secret)?
    } else {
        config.secret.as_bytes().to_vec()
    };
    if bytes.is_empty() {
        return Err(JwtError::InvalidKey("JWT secret is empty".to_string()));
    }
    Ok(bytes)
}

fn sign_hmac(
    config: &JwtConfig,
    alg: &hmac::Algorithm,
    signing_input: &[u8],
) -> Result<Vec<u8>, JwtError> {
    let key_bytes = hmac_key_bytes(config)?;
    let key = hmac::Key::new(*alg, &key_bytes);
    let tag = hmac::sign(&key, signing_input);
    Ok(tag.as_ref().to_vec())
}

/// Extracts private key bytes: parses PEM (PKCS#8, PKCS#1, or SEC1) or raw DER when `secret_base64`
/// is enabled.
fn parse_private_key(config: &JwtConfig) -> Result<PrivateKeyDer<'static>, JwtError> {
    let trimmed = config.secret.trim();
    if trimmed.is_empty() {
        return Err(JwtError::InvalidKey("private key is empty".to_string()));
    }
    if trimmed.contains("-----BEGIN ") {
        return PrivateKeyDer::from_pem_slice(trimmed.as_bytes())
            .map_err(|e| JwtError::InvalidKey(format!("failed to parse private key PEM: {e}")));
    }
    if config.secret_base64 {
        let der = decode_base64_flexible(trimmed)?;
        // Also support base64-encoded PEM text for convenience.
        if der.starts_with(b"-----BEGIN ") {
            return PrivateKeyDer::from_pem_slice(&der).map_err(|e| {
                JwtError::InvalidKey(format!("failed to parse base64-encoded PEM: {e}"))
            });
        }
        return Ok(PrivateKeyDer::Pkcs8(der.into()));
    }
    Err(JwtError::InvalidKey(
        "expected PEM private key (-----BEGIN ...-----) or base64-encoded DER".to_string(),
    ))
}

fn sign_rs256(config: &JwtConfig, signing_input: &[u8]) -> Result<Vec<u8>, JwtError> {
    let key_der = parse_private_key(config)?;
    let key_pair = match &key_der {
        PrivateKeyDer::Pkcs8(der) => rsa::KeyPair::from_pkcs8(der.secret_pkcs8_der())
            .or_else(|_| rsa::KeyPair::from_der(der.secret_pkcs8_der())),
        PrivateKeyDer::Pkcs1(der) => rsa::KeyPair::from_der(der.secret_pkcs1_der()),
        _ => {
            return Err(JwtError::InvalidKey(
                "RS256 requires an RSA PKCS#8 or PKCS#1 private key".to_string(),
            ));
        }
    }
    .map_err(|e| JwtError::InvalidKey(format!("invalid RSA private key: {e}")))?;

    let rng = SystemRandom::new();
    let mut sig = vec![0u8; key_pair.public_modulus_len()];
    key_pair
        .sign(&RSA_PKCS1_SHA256, &rng, signing_input, &mut sig)
        .map_err(|_| JwtError::Sign("RSA signing failed".to_string()))?;
    Ok(sig)
}

fn sign_es256(config: &JwtConfig, signing_input: &[u8]) -> Result<Vec<u8>, JwtError> {
    let key_der = parse_private_key(config)?;
    let key_pair = match &key_der {
        PrivateKeyDer::Pkcs8(der) => {
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der.secret_pkcs8_der())
                .or_else(|_| {
                    EcdsaKeyPair::from_private_key_der(
                        &ECDSA_P256_SHA256_FIXED_SIGNING,
                        der.secret_pkcs8_der(),
                    )
                })
        }
        PrivateKeyDer::Sec1(der) => EcdsaKeyPair::from_private_key_der(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            der.secret_sec1_der(),
        ),
        _ => {
            return Err(JwtError::InvalidKey(
                "ES256 requires an ECDSA P-256 PKCS#8 or SEC1 private key".to_string(),
            ));
        }
    }
    .map_err(|e| JwtError::InvalidKey(format!("invalid ECDSA P-256 private key: {e}")))?;

    let rng = SystemRandom::new();
    let sig = key_pair
        .sign(&rng, signing_input)
        .map_err(|_| JwtError::Sign("ECDSA signing failed".to_string()))?;
    Ok(sig.as_ref().to_vec())
}

fn sign_eddsa(config: &JwtConfig, signing_input: &[u8]) -> Result<Vec<u8>, JwtError> {
    let key_der = parse_private_key(config)?;
    let key_pair = match &key_der {
        PrivateKeyDer::Pkcs8(der) => {
            Ed25519KeyPair::from_pkcs8_maybe_unchecked(der.secret_pkcs8_der())
                .map_err(|e| JwtError::InvalidKey(format!("invalid Ed25519 private key: {e}")))?
        }
        _ => {
            return Err(JwtError::InvalidKey(
                "EdDSA requires an Ed25519 PKCS#8 private key".to_string(),
            ));
        }
    };
    let sig = key_pair.sign(signing_input);
    Ok(sig.as_ref().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{
        ECDSA_P256_SHA256_FIXED, ED25519, KeyPair as _, RSA_PKCS1_2048_8192_SHA256,
        UnparsedPublicKey,
    };

    fn split_jwt(token: &str) -> (Value, Value, String, Vec<u8>) {
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3, "JWT must have 3 dot-separated parts");
        let header: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        let payload: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        (header, payload, format!("{}.{}", parts[0], parts[1]), sig)
    }

    #[test]
    fn hs256_hs384_hs512_sign_verify_and_auto_inject_iat() {
        for (alg, hmac_alg, name) in [
            (JwtAlgorithm::Hs256, hmac::HMAC_SHA256, "HS256"),
            (JwtAlgorithm::Hs384, hmac::HMAC_SHA384, "HS384"),
            (JwtAlgorithm::Hs512, hmac::HMAC_SHA512, "HS512"),
        ] {
            let cfg = JwtConfig {
                algorithm: alg,
                secret: "super-secret-key".into(),
                secret_base64: false,
                payload: r#"{"sub":"user-42"}"#.into(),
                header_prefix: "Bearer".into(),
            };
            let jwt = sign_jwt_at(&cfg, 1_700_000_000).unwrap();
            let (header, payload, input, sig) = split_jwt(&jwt);
            assert_eq!(header["alg"], name);
            assert_eq!(header["typ"], "JWT");
            assert_eq!(payload["sub"], "user-42");
            assert_eq!(payload["iat"], 1_700_000_000);

            let key = hmac::Key::new(hmac_alg, b"super-secret-key");
            hmac::verify(&key, input.as_bytes(), &sig).unwrap();
        }
    }

    #[test]
    fn preserves_explicit_iat_and_supports_base64_secret() {
        let raw_secret = b"binary\x00secret\xffbytes";
        let cfg = JwtConfig {
            algorithm: JwtAlgorithm::Hs256,
            secret: STANDARD.encode(raw_secret),
            secret_base64: true,
            payload: r#"{"sub":"alice","iat":12345}"#.into(),
            header_prefix: "JWT".into(),
        };
        let jwt = sign_jwt_at(&cfg, 9_999_999).unwrap();
        let (_, payload, input, sig) = split_jwt(&jwt);
        assert_eq!(payload["iat"], 12345);
        let key = hmac::Key::new(hmac::HMAC_SHA256, raw_secret);
        hmac::verify(&key, input.as_bytes(), &sig).unwrap();
        assert_eq!(
            authorization_header_value(&cfg.header_prefix, &jwt),
            format!("JWT {jwt}")
        );
        assert_eq!(authorization_header_value("", &jwt), jwt);
    }

    #[test]
    fn rs256_signs_and_verifies_with_pem_key() {
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_RSA_SHA256).unwrap();
        let pem = kp.serialize_pem();
        let der = kp.serialize_der();
        let rsa_kp = rsa::KeyPair::from_pkcs8(&der).unwrap();

        let cfg = JwtConfig {
            algorithm: JwtAlgorithm::Rs256,
            secret: pem,
            secret_base64: false,
            payload: r#"{"iss":"getcat"}"#.into(),
            header_prefix: "Bearer".into(),
        };
        let jwt = sign_jwt_at(&cfg, 1_700_000_123).unwrap();
        let (header, payload, input, sig) = split_jwt(&jwt);
        assert_eq!(header["alg"], "RS256");
        assert_eq!(payload["iss"], "getcat");
        assert_eq!(payload["iat"], 1_700_000_123);

        let pub_key = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, rsa_kp.public_key());
        pub_key.verify(input.as_bytes(), &sig).unwrap();
    }

    #[test]
    fn es256_signs_and_verifies_fixed_ieee_p1363_signature() {
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let pem = kp.serialize_pem();
        let der = kp.serialize_der();
        let ec_kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der).unwrap();

        let cfg = JwtConfig {
            algorithm: JwtAlgorithm::Es256,
            secret: pem,
            secret_base64: false,
            payload: String::new(),
            header_prefix: "Bearer".into(),
        };
        let jwt = sign_jwt_at(&cfg, 1_700_000_456).unwrap();
        let (header, payload, input, sig) = split_jwt(&jwt);
        assert_eq!(header["alg"], "ES256");
        assert_eq!(payload["iat"], 1_700_000_456);
        assert_eq!(sig.len(), 64, "ES256 JWS signature must be 64-byte R||S");

        let pub_key = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, ec_kp.public_key());
        pub_key.verify(input.as_bytes(), &sig).unwrap();
    }

    #[test]
    fn eddsa_signs_and_verifies_ed25519_jwt() {
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
        let pem = kp.serialize_pem();
        let der = kp.serialize_der();
        let ed_kp = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der).unwrap();

        let cfg = JwtConfig {
            algorithm: JwtAlgorithm::EdDsa,
            secret: pem,
            secret_base64: false,
            payload: r#"{"scope":"admin"}"#.into(),
            header_prefix: "Bearer".into(),
        };
        let jwt = sign_jwt_at(&cfg, 1_700_000_789).unwrap();
        let (header, payload, input, sig) = split_jwt(&jwt);
        assert_eq!(header["alg"], "EdDSA");
        assert_eq!(payload["scope"], "admin");
        assert_eq!(payload["iat"], 1_700_000_789);
        assert_eq!(sig.len(), 64);

        let pub_key = UnparsedPublicKey::new(&ED25519, ed_kp.public_key());
        pub_key.verify(input.as_bytes(), &sig).unwrap();
    }

    #[test]
    fn rejects_invalid_payload_and_empty_key() {
        let bad_payload = JwtConfig {
            algorithm: JwtAlgorithm::Hs256,
            secret: "k".into(),
            secret_base64: false,
            payload: "[1, 2, 3]".into(),
            header_prefix: "Bearer".into(),
        };
        assert!(matches!(
            sign_jwt_at(&bad_payload, 1),
            Err(JwtError::InvalidPayload(_))
        ));

        let empty_key = JwtConfig {
            algorithm: JwtAlgorithm::Hs256,
            secret: String::new(),
            secret_base64: false,
            payload: "{}".into(),
            header_prefix: "Bearer".into(),
        };
        assert!(matches!(
            sign_jwt_at(&empty_key, 1),
            Err(JwtError::InvalidKey(_))
        ));
    }
}
