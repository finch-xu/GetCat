//! Native cryptographic & encoding helpers exposed to the JS `crypto` global.
//! Reuses the workspace's existing `md-5`, `sha2`, `aws-lc-rs`, `base64`, and `uuid` crates.

use aws_lc_rs::hmac;
use base64::Engine as _;
use md5::Md5;
use sha2::{Digest as _, Sha256, Sha512};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestEncoding {
    Hex,
    Base64,
}

impl DigestEncoding {
    pub fn parse(raw: Option<&str>) -> Result<Self, &'static str> {
        match raw.map(str::trim) {
            None | Some("") | Some("hex") => Ok(Self::Hex),
            Some("base64") => Ok(Self::Base64),
            Some(_) => Err("unsupported encoding (expected \"hex\" or \"base64\")"),
        }
    }

    pub fn format(self, bytes: &[u8]) -> String {
        match self {
            Self::Hex => crate::encode_hex(bytes),
            Self::Base64 => base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }
}

pub fn md5_digest(data: &[u8], enc: DigestEncoding) -> String {
    let digest = Md5::digest(data);
    enc.format(&digest)
}

pub fn sha256_digest(data: &[u8], enc: DigestEncoding) -> String {
    let digest = Sha256::digest(data);
    enc.format(&digest)
}

pub fn sha512_digest(data: &[u8], enc: DigestEncoding) -> String {
    let digest = Sha512::digest(data);
    enc.format(&digest)
}

pub fn hmac_md5(key: &[u8], data: &[u8], enc: DigestEncoding) -> String {
    // RFC 2104 64-byte block HMAC for MD5 (reuses `md5::Md5` without extra HMAC crates).
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let hashed = Md5::digest(key);
        k[..hashed.len()].copy_from_slice(&hashed);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Md5::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Md5::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner_digest);
    enc.format(&outer.finalize())
}

pub fn hmac_sha256(key: &[u8], data: &[u8], enc: DigestEncoding) -> String {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&k, data);
    enc.format(tag.as_ref())
}

pub fn hmac_sha512(key: &[u8], data: &[u8], enc: DigestEncoding) -> String {
    let k = hmac::Key::new(hmac::HMAC_SHA512, key);
    let tag = hmac::sign(&k, data);
    enc.format(tag.as_ref())
}

pub fn base64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn base64_decode(encoded: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|e| format!("invalid base64: {e}"))?;
    String::from_utf8(bytes).map_err(|e| format!("decoded bytes are not valid UTF-8: {e}"))
}

pub fn uuid_v4() -> String {
    Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_hmacs_match_known_vectors() {
        assert_eq!(
            md5_digest(b"abc", DigestEncoding::Hex),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            sha256_digest(b"abc", DigestEncoding::Hex),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // RFC 2202 test vector 1 for HMAC-MD5
        assert_eq!(
            hmac_md5(&[0x0b; 16], b"Hi There", DigestEncoding::Hex),
            "9294727a3638bb1c13f48ef8158bfc9d"
        );
        // RFC 4231 test vector 2 for HMAC-SHA256
        assert_eq!(
            hmac_sha256(
                b"Jefe",
                b"what do ya want for nothing?",
                DigestEncoding::Hex
            ),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let b64 = hmac_sha256(
            b"Jefe",
            b"what do ya want for nothing?",
            DigestEncoding::Base64,
        );
        assert_eq!(b64, "W9zBRr9gdU5qBCQmCJV1x1oAPwidJzmDnexYuWTsOEM=");
        assert_eq!(base64_decode(&base64_encode(b"hello")).unwrap(), "hello");
        assert_eq!(uuid_v4().len(), 36);
    }
}
