//! RFC 5389 / 8489 STUN and RFC 5766 / 6156 TURN binary wire codec, URI parser,
//! long-term key derivation, and TURN REST ephemeral credential generator.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use aws_lc_rs::hmac;
use base64::Engine as _;
use md5::{Digest as _, Md5};

use crate::model::StunTurnTransport;

use super::{IceScheme, ParsedIceUri, ResolvedTransport, StunTurnError, resolve_transport};

pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
pub const STUN_HEADER_LEN: usize = 20;

// STUN / TURN Message Types (RFC 5389 / 5766)
pub const MSG_BINDING_REQUEST: u16 = 0x0001;
pub const MSG_BINDING_RESPONSE: u16 = 0x0101;
pub const MSG_BINDING_ERROR: u16 = 0x0111;

pub const MSG_ALLOCATE_REQUEST: u16 = 0x0003;
pub const MSG_ALLOCATE_RESPONSE: u16 = 0x0103;
pub const MSG_ALLOCATE_ERROR: u16 = 0x0113;

pub const MSG_REFRESH_REQUEST: u16 = 0x0004;
pub const MSG_REFRESH_RESPONSE: u16 = 0x0104;
pub const MSG_REFRESH_ERROR: u16 = 0x0114;

pub const MSG_SEND_INDICATION: u16 = 0x0016;
pub const MSG_DATA_INDICATION: u16 = 0x0017;

pub const MSG_CREATE_PERMISSION_REQUEST: u16 = 0x0008;
pub const MSG_CREATE_PERMISSION_RESPONSE: u16 = 0x0108;
pub const MSG_CREATE_PERMISSION_ERROR: u16 = 0x0118;

pub const MSG_CHANNEL_BIND_REQUEST: u16 = 0x0009;
pub const MSG_CHANNEL_BIND_RESPONSE: u16 = 0x0109;
pub const MSG_CHANNEL_BIND_ERROR: u16 = 0x0119;

// STUN / TURN Attribute Types
pub const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
pub const ATTR_USERNAME: u16 = 0x0006;
pub const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
pub const ATTR_ERROR_CODE: u16 = 0x0009;
pub const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
pub const ATTR_LIFETIME: u16 = 0x000D;
pub const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
pub const ATTR_DATA: u16 = 0x0013;
pub const ATTR_REALM: u16 = 0x0014;
pub const ATTR_NONCE: u16 = 0x0015;
pub const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
pub const ATTR_SOFTWARE: u16 = 0x8022;
pub const ATTR_FINGERPRINT: u16 = 0x8028;
pub const ATTR_RESPONSE_ORIGIN: u16 = 0x802B;
pub const ATTR_OTHER_ADDRESS: u16 = 0x802C;
pub const ATTR_CHANGED_ADDRESS: u16 = 0x0005;

/// Requested-Transport value for UDP (`17 << 24`).
pub const TRANSPORT_UDP_VALUE: u32 = 17 << 24;

const FINGERPRINT_XOR: u32 = 0x5354_554E;

/// A single raw STUN/TURN attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunAttr {
    pub kind: u16,
    pub value: Vec<u8>,
}

/// Decoded STUN/TURN message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunMessage {
    pub msg_type: u16,
    pub transaction_id: [u8; 12],
    pub attrs: Vec<StunAttr>,
}

impl StunMessage {
    pub fn new(msg_type: u16, transaction_id: [u8; 12]) -> Self {
        Self {
            msg_type,
            transaction_id,
            attrs: Vec::new(),
        }
    }

    pub fn with_random_tid(msg_type: u16) -> Self {
        let tid: [u8; 12] = uuid::Uuid::new_v4().as_bytes()[..12]
            .try_into()
            .unwrap_or([0x42; 12]);
        Self::new(msg_type, tid)
    }

    pub fn push_attr(&mut self, kind: u16, value: Vec<u8>) {
        self.attrs.push(StunAttr { kind, value });
    }

    pub fn push_str(&mut self, kind: u16, s: &str) {
        self.push_attr(kind, s.as_bytes().to_vec());
    }

    pub fn push_u32(&mut self, kind: u16, val: u32) {
        self.push_attr(kind, val.to_be_bytes().to_vec());
    }

    pub fn push_u16_padded(&mut self, kind: u16, val: u16) {
        let mut buf = [0u8; 4];
        buf[..2].copy_from_slice(&val.to_be_bytes());
        self.push_attr(kind, buf.to_vec());
    }

    pub fn push_xor_addr(&mut self, kind: u16, addr: SocketAddr) {
        self.push_attr(kind, encode_xor_addr(addr, &self.transaction_id));
    }

    pub fn push_plain_addr(&mut self, kind: u16, addr: SocketAddr) {
        self.push_attr(kind, encode_mapped_addr(addr));
    }

    pub fn find_attr(&self, kind: u16) -> Option<&[u8]> {
        self.attrs
            .iter()
            .find(|a| a.kind == kind)
            .map(|a| a.value.as_slice())
    }

    pub fn attr_str(&self, kind: u16) -> Option<String> {
        self.find_attr(kind)
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub fn attr_u32(&self, kind: u16) -> Option<u32> {
        let bytes = self.find_attr(kind)?;
        let arr: [u8; 4] = bytes.try_into().ok()?;
        Some(u32::from_be_bytes(arr))
    }

    pub fn mapped_addr(&self) -> Option<SocketAddr> {
        if let Some(xor) = self.find_attr(ATTR_XOR_MAPPED_ADDRESS)
            && let Some(addr) = decode_xor_addr(xor, &self.transaction_id)
        {
            return Some(addr);
        }
        self.find_attr(ATTR_MAPPED_ADDRESS)
            .and_then(decode_mapped_addr)
    }

    pub fn xor_addr(&self, kind: u16) -> Option<SocketAddr> {
        self.find_attr(kind)
            .and_then(|v| decode_xor_addr(v, &self.transaction_id))
    }

    pub fn plain_addr(&self, kind: u16) -> Option<SocketAddr> {
        self.find_attr(kind).and_then(decode_mapped_addr)
    }

    /// Decode alternate-server address from RFC 5780 `OTHER-ADDRESS` or legacy RFC 3489 `CHANGED-ADDRESS`.
    pub fn other_addr(&self) -> Option<SocketAddr> {
        self.plain_addr(ATTR_OTHER_ADDRESS)
            .or_else(|| self.plain_addr(ATTR_CHANGED_ADDRESS))
    }

    pub fn error_code(&self) -> Option<(u16, String)> {
        let bytes = self.find_attr(ATTR_ERROR_CODE)?;
        if bytes.len() < 4 {
            return None;
        }
        let class = u16::from(bytes[2] & 0x07);
        let number = u16::from(bytes[3]);
        let code = class * 100 + number;
        let reason = String::from_utf8_lossy(&bytes[4..]).into_owned();
        Some((code, reason))
    }

    /// Encode into wire bytes, optionally appending `MESSAGE-INTEGRITY` (keyed by `integrity_key`)
    /// and always appending `FINGERPRINT` when `with_fingerprint` is true.
    pub fn encode(&self, integrity_key: Option<&[u8]>, with_fingerprint: bool) -> Vec<u8> {
        let mut body = Vec::new();
        for attr in &self.attrs {
            write_attr(&mut body, attr.kind, &attr.value);
        }

        let mut out = Vec::with_capacity(STUN_HEADER_LEN + body.len() + 32);
        out.extend_from_slice(&self.msg_type.to_be_bytes());
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        out.extend_from_slice(&self.transaction_id);
        out.extend_from_slice(&body);

        if let Some(key) = integrity_key {
            // Length in header during HMAC calculation includes MESSAGE-INTEGRITY (4 + 20 bytes),
            // excluding FINGERPRINT.
            let len_with_mi = (out.len() - STUN_HEADER_LEN + 24) as u16;
            out[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
            let signing_key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
            let tag = hmac::sign(&signing_key, &out);
            write_attr(&mut out, ATTR_MESSAGE_INTEGRITY, tag.as_ref());
        }

        if with_fingerprint {
            let len_with_fp = (out.len() - STUN_HEADER_LEN + 8) as u16;
            out[2..4].copy_from_slice(&len_with_fp.to_be_bytes());
            let crc = crc32_ieee(&out) ^ FINGERPRINT_XOR;
            write_attr(&mut out, ATTR_FINGERPRINT, &crc.to_be_bytes());
        }

        out
    }

    /// Decode a STUN/TURN message from wire bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, StunTurnError> {
        if bytes.len() < STUN_HEADER_LEN {
            return Err(StunTurnError::Protocol(format!(
                "STUN packet too short ({} bytes)",
                bytes.len()
            )));
        }
        if bytes[0] & 0b1100_0000 != 0 {
            return Err(StunTurnError::Protocol(
                "top two bits of STUN message must be zero".to_string(),
            ));
        }
        let cookie = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if cookie != STUN_MAGIC_COOKIE {
            return Err(StunTurnError::Protocol(format!(
                "invalid STUN magic cookie: 0x{cookie:08x}"
            )));
        }
        let msg_type = u16::from_be_bytes([bytes[0], bytes[1]]);
        let msg_len = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
        let total = STUN_HEADER_LEN + msg_len;
        if bytes.len() < total {
            return Err(StunTurnError::Protocol(format!(
                "truncated STUN body: expected {total} bytes, got {}",
                bytes.len()
            )));
        }
        let mut tid = [0u8; 12];
        tid.copy_from_slice(&bytes[8..20]);

        let mut attrs = Vec::new();
        let mut pos = STUN_HEADER_LEN;
        while pos + 4 <= total {
            let kind = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]);
            let len = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
            pos += 4;
            if pos + len > total {
                return Err(StunTurnError::Protocol(format!(
                    "truncated STUN attribute 0x{kind:04x}"
                )));
            }
            attrs.push(StunAttr {
                kind,
                value: bytes[pos..pos + len].to_vec(),
            });
            let padded = (len + 3) & !3;
            pos = (pos + padded).min(total);
        }

        Ok(Self {
            msg_type,
            transaction_id: tid,
            attrs,
        })
    }
}

/// Returns the expected full STUN packet byte length if `buf` holds at least a 20-byte header
/// with valid magic cookie, or `Err` if malformed. Used for TCP/TLS stream framing.
pub fn peek_stun_packet_len(buf: &[u8]) -> Result<Option<usize>, StunTurnError> {
    if buf.len() < 4 {
        return Ok(None);
    }
    // Check TURN ChannelData frame (top two bits == 01).
    if (buf[0] & 0b1100_0000) == 0b0100_0000 {
        let payload_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        let padded = (payload_len + 3) & !3;
        return Ok(Some(4 + padded));
    }
    if buf.len() < STUN_HEADER_LEN {
        return Ok(None);
    }
    let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    if cookie != STUN_MAGIC_COOKIE {
        return Err(StunTurnError::Protocol(format!(
            "unexpected frame on TCP/TLS stream (magic 0x{cookie:08x})"
        )));
    }
    let body_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    Ok(Some(STUN_HEADER_LEN + body_len))
}

/// Encode a TURN ChannelData frame (4-byte header + payload).
pub fn encode_channel_data(channel: u16, payload: &[u8], pad_for_stream: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len() + 3);
    out.extend_from_slice(&channel.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    if pad_for_stream {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    out
}

/// Decode a TURN ChannelData frame, returning `(channel_number, payload)`.
pub fn decode_channel_data(bytes: &[u8]) -> Option<(u16, &[u8])> {
    if bytes.len() < 4 {
        return None;
    }
    if (bytes[0] & 0b1100_0000) != 0b0100_0000 {
        return None;
    }
    let channel = u16::from_be_bytes([bytes[0], bytes[1]]);
    let len = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
    if bytes.len() < 4 + len {
        return None;
    }
    Some((channel, &bytes[4..4 + len]))
}

/// Compute TURN long-term credential key: `MD5(username ":" realm ":" password)`.
pub fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(username.as_bytes());
    hasher.update(b":");
    hasher.update(realm.as_bytes());
    hasher.update(b":");
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

/// Generate ephemeral TURN REST credentials (coturn `use-auth-secret` convention):
/// `username = "{expiry}:{base_user}"` (or `"{expiry}"` if `base_user` is empty)
/// `credential = base64(HMAC-SHA1(shared_secret, username))`.
pub fn generate_rest_credentials(
    base_user: &str,
    shared_secret: &str,
    ttl_secs: u64,
    now_unix_secs: u64,
) -> (String, String) {
    let expiry = now_unix_secs.saturating_add(ttl_secs.max(1));
    let trimmed = base_user.trim();
    let username = if trimmed.is_empty() {
        expiry.to_string()
    } else {
        format!("{expiry}:{trimmed}")
    };
    let key = hmac::Key::new(
        hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        shared_secret.as_bytes(),
    );
    let tag = hmac::sign(&key, username.as_bytes());
    let credential = base64::engine::general_purpose::STANDARD.encode(tag.as_ref());
    (username, credential)
}

/// Parse an ICE server URI (`stun:`, `stuns:`, `turn:`, `turns:`) with optional `:port` and
/// `?transport=udp|tcp`.
pub fn parse_ice_uri(
    raw: &str,
    transport_override: StunTurnTransport,
) -> Result<ParsedIceUri, StunTurnError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StunTurnError::EmptyTarget);
    }

    let (scheme_str, rest) = trimmed.split_once(':').ok_or_else(|| {
        StunTurnError::InvalidUri(
            "missing scheme (expected stun:, stuns:, turn:, or turns:)".to_string(),
        )
    })?;
    let scheme = match scheme_str.to_ascii_lowercase().as_str() {
        "stun" => IceScheme::Stun,
        "stuns" => IceScheme::Stuns,
        "turn" => IceScheme::Turn,
        "turns" => IceScheme::Turns,
        other => {
            return Err(StunTurnError::InvalidUri(format!(
                "unsupported scheme '{other}:' (expected stun:, stuns:, turn:, or turns:)"
            )));
        }
    };

    // Strip optional `//` if a user typed `stun://host:port`.
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (authority_part, query_part) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let authority = authority_part.trim_end_matches('/');
    if authority.is_empty() {
        return Err(StunTurnError::InvalidUri("missing host".to_string()));
    }

    let (host, port) = parse_host_port(authority, scheme.default_port())?;
    let mut query_transport = None;
    if let Some(q) = query_part {
        for pair in q.split('&').filter(|s| !s.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k.eq_ignore_ascii_case("transport") {
                query_transport = match v.to_ascii_lowercase().as_str() {
                    "udp" => Some(ResolvedTransport::Udp),
                    "tcp" => Some(ResolvedTransport::Tcp),
                    other => {
                        return Err(StunTurnError::InvalidUri(format!(
                            "unsupported ?transport={other}"
                        )));
                    }
                };
            }
        }
    }

    let transport = resolve_transport(scheme, query_transport, transport_override);
    Ok(ParsedIceUri {
        raw: trimmed.to_string(),
        scheme,
        host,
        port,
        transport,
        query_transport,
    })
}

fn parse_host_port(authority: &str, default_port: u16) -> Result<(String, u16), StunTurnError> {
    if let Some(after_open) = authority.strip_prefix('[') {
        let (host, after_close) = after_open
            .split_once(']')
            .ok_or_else(|| StunTurnError::InvalidUri("unclosed '[' in IPv6 host".to_string()))?;
        if host.is_empty() {
            return Err(StunTurnError::InvalidUri("empty IPv6 host".to_string()));
        }
        let port = if after_close.is_empty() {
            default_port
        } else if let Some(p) = after_close.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| StunTurnError::InvalidUri(format!("invalid port '{p}'")))?
        } else {
            return Err(StunTurnError::InvalidUri(format!(
                "unexpected suffix '{after_close}' after IPv6 address"
            )));
        };
        return Ok((host.to_string(), port));
    }

    if let Some((host, port_str)) = authority.rsplit_once(':')
        && !host.contains(':')
    {
        if host.is_empty() {
            return Err(StunTurnError::InvalidUri("missing host".to_string()));
        }
        let port = port_str
            .parse::<u16>()
            .map_err(|_| StunTurnError::InvalidUri(format!("invalid port '{port_str}'")))?;
        return Ok((host.to_string(), port));
    }

    Ok((authority.to_string(), default_port))
}

fn write_attr(out: &mut Vec<u8>, kind: u16, value: &[u8]) {
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

pub fn encode_mapped_addr(addr: SocketAddr) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.push(0);
    match addr.ip() {
        IpAddr::V4(v4) => {
            out.push(0x01);
            out.extend_from_slice(&addr.port().to_be_bytes());
            out.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            out.push(0x02);
            out.extend_from_slice(&addr.port().to_be_bytes());
            out.extend_from_slice(&v6.octets());
        }
    }
    out
}

pub fn decode_mapped_addr(bytes: &[u8]) -> Option<SocketAddr> {
    if bytes.len() < 4 {
        return None;
    }
    let family = bytes[1];
    let port = u16::from_be_bytes([bytes[2], bytes[3]]);
    match family {
        0x01 if bytes.len() >= 8 => {
            let ip = Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]);
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if bytes.len() >= 20 => {
            let octets: [u8; 16] = bytes[4..20].try_into().ok()?;
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

pub fn encode_xor_addr(addr: SocketAddr, tid: &[u8; 12]) -> Vec<u8> {
    let cookie_bytes = STUN_MAGIC_COOKIE.to_be_bytes();
    let xport = addr.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
    let mut out = Vec::with_capacity(20);
    out.push(0);
    match addr.ip() {
        IpAddr::V4(v4) => {
            out.push(0x01);
            out.extend_from_slice(&xport.to_be_bytes());
            for (i, b) in v4.octets().iter().enumerate() {
                out.push(b ^ cookie_bytes[i]);
            }
        }
        IpAddr::V6(v6) => {
            out.push(0x02);
            out.extend_from_slice(&xport.to_be_bytes());
            let octets = v6.octets();
            for i in 0..4 {
                out.push(octets[i] ^ cookie_bytes[i]);
            }
            for i in 0..12 {
                out.push(octets[4 + i] ^ tid[i]);
            }
        }
    }
    out
}

pub fn decode_xor_addr(bytes: &[u8], tid: &[u8; 12]) -> Option<SocketAddr> {
    if bytes.len() < 4 {
        return None;
    }
    let family = bytes[1];
    let xport = u16::from_be_bytes([bytes[2], bytes[3]]);
    let port = xport ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
    let cookie_bytes = STUN_MAGIC_COOKIE.to_be_bytes();
    match family {
        0x01 if bytes.len() >= 8 => {
            let ip = Ipv4Addr::new(
                bytes[4] ^ cookie_bytes[0],
                bytes[5] ^ cookie_bytes[1],
                bytes[6] ^ cookie_bytes[2],
                bytes[7] ^ cookie_bytes[3],
            );
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if bytes.len() >= 20 => {
            let mut octets = [0u8; 16];
            for i in 0..4 {
                octets[i] = bytes[4 + i] ^ cookie_bytes[i];
            }
            for i in 0..12 {
                octets[4 + i] = bytes[8 + i] ^ tid[i];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

/// Standard IEEE 802.3 CRC-32 (used for RFC 5389 `FINGERPRINT`).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}
