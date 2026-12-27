//! `{{name}}` 变量替换。
//!
//! 替换在 [`crate::http::prepare`] **之前**对 `RequestDraft` 的副本做：先展开 `{{var}}`，
//! 再由 `build_url` 单遍替换 Path 参数 `{id}`——两种语法互不干扰
//! （`extract_path_params` 会跳过名字里含 `{` 的片段）。已保存请求里始终存原文。
//!
//! 优先级（高 → 低）：内置动态变量（`$` 开头）> 环境 > 分类 > 全局；同层重名取第一条启用的。
//! 值里可再引用变量，最多 [`MAX_DEPTH`] 层；循环或未定义的都原样保留并记入 `unresolved`。

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use bytes::Bytes;
use md5::Md5;
use memchr::memmem;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use sha2::{Digest as _, Sha256};

use crate::body::jsonc::{comment_spans, strip_json_comments};
use crate::body::pretty::is_valid_json;
use crate::model::{
    AssertOp, AuthConfig, BodyKind, FormValue, KeyValue, PostOpKind, PreOpKind, RawFormat,
    RequestDraft, RequestKind, SavedRequest, Ulid, Variable,
};

/// 值里再引用变量时的最大展开层数。
pub const MAX_DEPTH: usize = 8;
/// 变量名长度上限（按 UTF-8 字节计）。
pub const MAX_NAME_LEN: usize = 128;
/// Maximum UTF-8 byte length of a full `{{ ... }}` token expression (including pipes, `$op.*`, or `$response.*`).
pub const MAX_EXPR_LEN: usize = 512;
/// Default timeout when invoking the 1Password CLI (`op read op://<ref>`).
pub const DEFAULT_OP_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum cached response body bytes parsed for JSONPath extraction in `$response.*` tokens.
const RESPONSE_JSON_MAX_BYTES: usize = 16 * 1024 * 1024;

/// RFC 3986 unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `_`, `.`, `~`) stay unescaped in `urlencode`.
const URLENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Documentation entry for a built-in dynamic variable (`{{$...}}`), used by UI autocomplete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DynamicVarDoc {
    pub name: &'static str,
    pub summary: &'static str,
}

const BUILTIN_DYNAMIC_VARS: &[DynamicVarDoc] = &[
    DynamicVarDoc {
        name: "$timestamp",
        summary: "Current Unix timestamp in seconds",
    },
    DynamicVarDoc {
        name: "$timestampMs",
        summary: "Current Unix timestamp in milliseconds",
    },
    DynamicVarDoc {
        name: "$isoTimestamp",
        summary: "Current UTC timestamp in ISO-8601 format",
    },
    DynamicVarDoc {
        name: "$randomUUID",
        summary: "Random UUID v4 string",
    },
    DynamicVarDoc {
        name: "$uuidv7",
        summary: "Time-ordered RFC 9562 UUID v7 string",
    },
    DynamicVarDoc {
        name: "$guid",
        summary: "Random GUID (UUID v4 alias)",
    },
    DynamicVarDoc {
        name: "$randomInt",
        summary: "Random integer between 0 and 1000",
    },
    DynamicVarDoc {
        name: "$randomEmail",
        summary: "Random RFC-safe email address",
    },
    DynamicVarDoc {
        name: "$randomFullName",
        summary: "Random first and last name",
    },
    DynamicVarDoc {
        name: "$randomFirstName",
        summary: "Random first name",
    },
    DynamicVarDoc {
        name: "$randomLastName",
        summary: "Random last name",
    },
    DynamicVarDoc {
        name: "$randomPhone",
        summary: "Random formatted phone number",
    },
    DynamicVarDoc {
        name: "$randomIP",
        summary: "Random IPv4 address",
    },
    DynamicVarDoc {
        name: "$randomIPv6",
        summary: "Random IPv6 address",
    },
    DynamicVarDoc {
        name: "$randomAlphaNumeric",
        summary: "Random ASCII alphanumeric character",
    },
    DynamicVarDoc {
        name: "$randomHexColor",
        summary: "Random 6-digit hex color code (#rrggbb)",
    },
    DynamicVarDoc {
        name: "$randomDomainName",
        summary: "Random lowercase domain name",
    },
    DynamicVarDoc {
        name: "$randomLoremSentence",
        summary: "Random Latin lorem ipsum sentence",
    },
    DynamicVarDoc {
        name: "$randomBoolean",
        summary: "Random boolean (true or false)",
    },
];

const BUILTIN_PIPES: &[(&str, &str)] = &[
    ("base64", "Encode as standard Base64"),
    ("base64url", "Encode as URL-safe Base64 without padding"),
    ("urlencode", "Percent-encode for URL query or path segments"),
    ("urldecode", "Decode percent-encoded URL text"),
    ("sha256", "Lowercase hexadecimal SHA-256 digest"),
    ("md5", "Lowercase hexadecimal MD5 digest"),
    ("upper", "Convert text to uppercase"),
    ("lower", "Convert text to lowercase"),
    ("trim", "Trim leading and trailing whitespace"),
];

/// Returns metadata for all built-in dynamic variables (`{{$...}}`) for UI autocomplete.
pub fn builtin_dynamic_vars() -> &'static [DynamicVarDoc] {
    BUILTIN_DYNAMIC_VARS
}

/// Returns metadata `(name, summary)` for all built-in inline pipe transforms (`{{expr | pipe}}`).
pub fn builtin_pipes() -> &'static [(&'static str, &'static str)] {
    BUILTIN_PIPES
}

const FIRST_NAMES: &[&str] = &[
    "Alice", "Bob", "Clara", "David", "Elena", "Felix", "Grace", "Henry", "Iris", "Julian", "Maya",
    "Noah", "Olivia", "Peter", "Quinn", "Sofia", "Theo", "Uma", "Victor", "Wendy", "Liam", "Emma",
    "Lucas", "Chloe", "Mateo", "Hana", "Kenji", "Nora", "Samir", "Zara", "Owen", "Lina",
];

const LAST_NAMES: &[&str] = &[
    "Anderson", "Brooks", "Chen", "Diaz", "Evans", "Foster", "Garcia", "Hayes", "Ito", "Jensen",
    "Kim", "Lopez", "Miller", "Nakamura", "Okafor", "Patel", "Reed", "Silva", "Taylor", "Vargas",
    "Walker", "Xu", "Young", "Zhang", "Bennett", "Carter", "Fischer", "Gomez", "Howard",
    "Kowalski", "Moreau", "Rossi",
];

const EMAIL_DOMAINS: &[&str] = &[
    "example.com",
    "example.org",
    "example.net",
    "mail.example",
    "acme.example",
];

const DOMAIN_ADJECTIVES: &[&str] = &[
    "amber", "brisk", "calm", "cobalt", "crisp", "ember", "frost", "hazel", "ivory", "jade",
    "lunar", "maple", "misty", "noble", "olive", "polar", "rapid", "solar", "swift", "velvet",
];

const DOMAIN_NOUNS: &[&str] = &[
    "atlas", "beacon", "cedar", "comet", "delta", "falcon", "harbor", "horizon", "lynx", "meadow",
    "nebula", "otter", "pebble", "quartz", "ridge", "river", "sparrow", "summit", "timber",
    "zephyr",
];

const DOMAIN_TLDS: &[&str] = &["com", "org", "net", "io", "dev", "app", "example"];

const LOREM_WORDS: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipiscing",
    "elit",
    "sed",
    "do",
    "eiusmod",
    "tempor",
    "incididunt",
    "ut",
    "labore",
    "et",
    "dolore",
    "magna",
    "aliqua",
    "enim",
    "ad",
    "minim",
    "veniam",
    "quis",
    "nostrud",
    "exercitation",
    "ullamco",
    "laboris",
    "nisi",
    "aliquip",
    "commodo",
    "consequat",
];

const ALPHANUMERIC_CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// Applies a single built-in pipe transform to `value`. Returns `None` for unknown pipe names.
pub fn apply_pipe(value: &str, pipe: &str) -> Option<String> {
    match pipe.trim().to_ascii_lowercase().as_str() {
        "base64" => Some(base64::engine::general_purpose::STANDARD.encode(value.as_bytes())),
        "base64url" => {
            Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.as_bytes()))
        }
        "urlencode" => Some(utf8_percent_encode(value, URLENCODE_SET).to_string()),
        "urldecode" => Some(percent_decode_str(value).decode_utf8_lossy().into_owned()),
        "sha256" => Some(crate::encode_hex(&Sha256::digest(value.as_bytes()))),
        "md5" => Some(crate::encode_hex(&Md5::digest(value.as_bytes()))),
        "upper" => Some(value.to_uppercase()),
        "lower" => Some(value.to_lowercase()),
        "trim" => Some(value.trim().to_string()),
        _ => None,
    }
}

/// Thread-safe in-memory session cache for resolved 1Password CLI references (`op://<ref>` -> secret).
/// Never persisted to disk.
#[derive(Debug, Clone, Default)]
pub struct OpSecretCache {
    inner: Arc<Mutex<HashMap<String, String>>>,
}

impl OpSecretCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.inner.lock().ok()?.get(key).cloned()
    }

    pub fn insert(&self, key: String, value: String) {
        if let Ok(mut map) = self.inner.lock() {
            map.insert(key, value);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.inner.lock() {
            map.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn default_op_cache() -> &'static OpSecretCache {
    static CACHE: OnceLock<OpSecretCache> = OnceLock::new();
    CACHE.get_or_init(OpSecretCache::new)
}

/// Clears the default process-wide in-memory 1Password secret cache.
pub fn clear_op_session_cache() {
    default_op_cache().clear();
}

/// Cached HTTP response payload for declarative cross-request response chaining (`{{$response.*}}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl CachedResponse {
    /// Looks up the first matching header value case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Extracts a string value according to `selector` (`status`, `header`, or JSONPath `body`).
    pub fn extract(&self, selector: &ResponseSelector<'_>) -> Option<String> {
        match selector {
            ResponseSelector::Status => Some(self.status.to_string()),
            ResponseSelector::Header(name) => self.header(name).map(str::to_string),
            ResponseSelector::Body(path) => {
                let path = path.trim();
                if path.is_empty() || self.body.len() > RESPONSE_JSON_MAX_BYTES {
                    return None;
                }
                let root: serde_json::Value = serde_json::from_slice(&self.body).ok()?;
                let normalized: Cow<'_, str> = if path.starts_with('$') {
                    Cow::Borrowed(path)
                } else if path.starts_with('[') {
                    Cow::Owned(format!("${path}"))
                } else {
                    Cow::Owned(format!("$.{path}"))
                };
                let matches = crate::jsonpath::query(&root, &normalized).ok()?;
                let first = matches.first()?;
                Some(match first {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
            }
        }
    }
}

type ResponseCacheKey = (Ulid, Option<Ulid>);
type ResponseCacheMap = HashMap<ResponseCacheKey, CachedResponse>;

/// In-memory response cache keyed by `(saved_request_id, env_id)` for declarative `$response.*` chaining.
#[derive(Debug, Clone, Default)]
pub struct ResponseCache {
    inner: Arc<Mutex<ResponseCacheMap>>,
}

impl ResponseCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, request_id: Ulid, env_id: Option<Ulid>) -> Option<CachedResponse> {
        self.inner.lock().ok()?.get(&(request_id, env_id)).cloned()
    }

    pub fn insert(&self, request_id: Ulid, env_id: Option<Ulid>, response: CachedResponse) {
        if let Ok(mut map) = self.inner.lock() {
            map.insert((request_id, env_id), response);
        }
    }

    pub fn remove(&self, request_id: Ulid, env_id: Option<Ulid>) -> Option<CachedResponse> {
        self.inner.lock().ok()?.remove(&(request_id, env_id))
    }

    pub fn invalidate_request(&self, request_id: Ulid) {
        if let Ok(mut map) = self.inner.lock() {
            map.retain(|(id, _), _| *id != request_id);
        }
    }

    pub fn invalidate_env(&self, env_id: Option<Ulid>) {
        if let Ok(mut map) = self.inner.lock() {
            map.retain(|(_, env), _| *env != env_id);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.inner.lock() {
            map.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Selector component of a `$response.<req>.<selector>` token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseSelector<'a> {
    Body(&'a str),
    Header(&'a str),
    Status,
}

/// Parsed `$response.<req_id_or_name>.(body.<jsonpath>|header.<name>|status)` reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResponseRef<'a> {
    pub raw_expr: &'a str,
    pub target: &'a str,
    pub selector: ResponseSelector<'a>,
}

/// Parses a trimmed `$response.*` expression (without outer `{{ }}` or trailing `| pipes`).
pub fn parse_response_ref(expr: &str) -> Option<ResponseRef<'_>> {
    let raw_expr = expr.trim();
    let rest = raw_expr.strip_prefix("$response.")?;
    if let Some(target) = rest.strip_suffix(".status") {
        let target = target.trim();
        if target.is_empty() {
            return None;
        }
        return Some(ResponseRef {
            raw_expr,
            target,
            selector: ResponseSelector::Status,
        });
    }
    if let Some(ix) = rest.find(".body.") {
        let target = rest[..ix].trim();
        let path = rest[ix + ".body.".len()..].trim();
        if target.is_empty() || path.is_empty() {
            return None;
        }
        return Some(ResponseRef {
            raw_expr,
            target,
            selector: ResponseSelector::Body(path),
        });
    }
    if let Some(ix) = rest.find(".header.") {
        let target = rest[..ix].trim();
        let header = rest[ix + ".header.".len()..].trim();
        if target.is_empty() || header.is_empty() {
            return None;
        }
        return Some(ResponseRef {
            raw_expr,
            target,
            selector: ResponseSelector::Header(header),
        });
    }
    None
}

/// Finds a saved request matching `target` by ULID string, exact name, or case-insensitive name.
pub fn find_saved_request<'a>(
    requests: &'a [SavedRequest],
    target: &str,
) -> Option<&'a SavedRequest> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    if let Ok(id) = target.parse::<Ulid>()
        && let Some(req) = requests.iter().find(|r| r.id == id)
    {
        return Some(req);
    }
    if let Some(req) = requests.iter().find(|r| r.name == target) {
        return Some(req);
    }
    requests
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(target))
}

/// Configuration controlling optional external resolution features in [`Resolver`].
#[derive(Debug, Clone, Default)]
pub struct ResolverConfig {
    /// When `true`, `{{$op.<vault/item/field>}}` invokes `op read op://<ref>` with a 5s timeout.
    /// Disabled by default so zero subprocesses ever spawn in normal runs or tests.
    pub allow_external_secret_providers: bool,
    /// Optional override for the 1Password CLI binary path (defaults to `"op"`).
    pub op_cli_binary: Option<PathBuf>,
    /// Optional timeout override for 1Password CLI invocations (defaults to [`DEFAULT_OP_TIMEOUT`]).
    pub op_timeout: Option<Duration>,
    /// Optional isolated in-memory cache for 1Password CLI lookups; falls back to the process-wide
    /// session cache when `None`.
    pub op_cache: Option<OpSecretCache>,
    /// Pre-resolved `$response.*` values keyed by trimmed expression head (e.g.
    /// `"$response.Login.body.$.token"` -> `"jwt-123"`).
    pub response_values: HashMap<String, String>,
}

impl ResolverConfig {
    pub fn with_external_secrets(mut self, allow: bool) -> Self {
        self.allow_external_secret_providers = allow;
        self
    }

    pub fn with_response_values(mut self, values: HashMap<String, String>) -> Self {
        self.response_values = values;
        self
    }
}

/// 分层变量，低 → 高：`[全局, 文件夹（根 → 叶）…, 环境（根父环境 → 子环境）…]`。
pub struct VarContext<'a> {
    layers: Vec<&'a [Variable]>,
}

impl<'a> VarContext<'a> {
    pub const EMPTY: VarContext<'static> = VarContext { layers: Vec::new() };

    /// `folders` 按根 → 叶排列：越靠近请求的文件夹优先级越高。
    pub fn new(globals: &'a [Variable], folders: &[&'a [Variable]], env: &'a [Variable]) -> Self {
        Self::new_with_envs(globals, folders, &[env])
    }

    /// Layers variables from lowest to highest precedence:
    /// `globals` -> `folders` (root -> leaf) -> `envs` (root parent -> child).
    pub fn new_with_envs(
        globals: &'a [Variable],
        folders: &[&'a [Variable]],
        envs: &[&'a [Variable]],
    ) -> Self {
        let mut layers = Vec::with_capacity(1 + folders.len() + envs.len());
        layers.push(globals);
        layers.extend_from_slice(folders);
        layers.extend_from_slice(envs);
        Self { layers }
    }

    /// 在最高优先级再叠一层（运行器的数据行：盖过环境）。空切片等于不叠。
    pub fn with_overlay(mut self, overlay: &'a [Variable]) -> Self {
        if !overlay.is_empty() {
            self.layers.push(overlay);
        }
        self
    }

    /// 高层优先；同层取第一条启用的。
    pub fn lookup(&self, name: &str) -> Option<&'a str> {
        self.layers.iter().rev().find_map(|layer| {
            layer
                .iter()
                .find(|v| v.enabled && v.key == name)
                .map(|v| v.value.as_str())
        })
    }
}

/// 变量名是否合法：非空、不超过 [`MAX_NAME_LEN`]（按 UTF-8 字节计）、不含花括号与换行。
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME_LEN && !name.contains(['{', '}', '\n', '\r'])
}

/// 内置动态变量的名字都以 `$` 开头，用户变量盖不住它们。
pub fn is_dynamic(name: &str) -> bool {
    name.starts_with('$')
}

fn unix_duration() -> Duration {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
}

fn rand_u128() -> u128 {
    uuid::Uuid::new_v4().as_u128()
}

fn rand_u64() -> u64 {
    rand_u128() as u64
}

fn pick<'a>(items: &'a [&'a str], r: u64) -> &'a str {
    items[(r as usize) % items.len()]
}

/// Generates an RFC 9562 UUID v7 from `unix_ms` (48-bit big-endian timestamp) and random bits.
fn generate_uuidv7(unix_ms: u128) -> String {
    let mut bytes = uuid::Uuid::new_v4().into_bytes();
    let ts = unix_ms as u64;
    bytes[0] = ((ts >> 40) & 0xff) as u8;
    bytes[1] = ((ts >> 32) & 0xff) as u8;
    bytes[2] = ((ts >> 24) & 0xff) as u8;
    bytes[3] = ((ts >> 16) & 0xff) as u8;
    bytes[4] = ((ts >> 8) & 0xff) as u8;
    bytes[5] = (ts & 0xff) as u8;
    // Version 7 (0111)
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    // RFC 9562 / 4122 variant (10xx)
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

fn random_lorem_sentence() -> String {
    let mut r = rand_u128();
    let word_count = 6 + ((r as usize) % 7); // 6..=12 words
    r >>= 8;
    let mut words = Vec::with_capacity(word_count);
    for i in 0..word_count {
        if i > 0 && i % 4 == 0 {
            r = rand_u128();
        }
        let w = LOREM_WORDS[(r as usize) % LOREM_WORDS.len()];
        r >>= 16;
        if i == 0 {
            let mut chars = w.chars();
            let cap = match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            };
            words.push(cap);
        } else {
            words.push(w.to_string());
        }
    }
    format!("{}.", words.join(" "))
}

/// Validates a trimmed `{{ ... }}` token body and splits optional pipe transforms (`expr | p1 | p2`).
fn parse_token(raw: &str) -> Option<(&str, Option<&str>)> {
    if raw.is_empty() || raw.len() > MAX_EXPR_LEN || raw.contains(['{', '}', '\n', '\r']) {
        return None;
    }
    if let Some((expr, pipes)) = raw.split_once('|') {
        let expr = expr.trim();
        if !valid_expr_head(expr) {
            return None;
        }
        if pipes.split('|').any(|p| p.trim().is_empty()) {
            return None;
        }
        Some((expr, Some(pipes)))
    } else {
        if !valid_expr_head(raw) {
            return None;
        }
        Some((raw, None))
    }
}

fn valid_expr_head(expr: &str) -> bool {
    if expr.starts_with("$op.") || expr.starts_with("$response.") {
        !expr.is_empty() && expr.len() <= MAX_EXPR_LEN && !expr.contains(['{', '}', '\n', '\r'])
    } else {
        valid_name(expr)
    }
}

fn invoke_op_cli(binary: &PathBuf, secret_ref: &str, timeout: Duration) -> Option<String> {
    if secret_ref.is_empty() || secret_ref.contains(['\0', '\n', '\r']) {
        return None;
    }
    let op_uri = format!("op://{secret_ref}");
    let mut child = Command::new(binary)
        .arg("read")
        .arg(&op_uri)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                let bytes = rx
                    .recv_timeout(remaining.max(Duration::from_millis(200)))
                    .ok()?;
                let text = String::from_utf8(bytes).ok()?;
                return Some(text.trim_end_matches(['\r', '\n']).to_string());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Unix 秒 → `YYYY-MM-DDTHH:MM:SSZ`。日历换算用 Howard Hinnant 的 civil_from_days，
/// 二十行就够，不值得为此引入 chrono。
pub fn iso_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hh, mm, ss) = (rem / 3600, rem % 3600 / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

/// 一次替换会话：动态变量在会话内只取值一次，未解析的名字累计到 `unresolved`。
pub struct Resolver<'a> {
    ctx: &'a VarContext<'a>,
    config: ResolverConfig,
    dynamic: HashMap<String, String>,
    unresolved: BTreeSet<String>,
    /// 会话内第一次需要时读一次时钟（Unix 秒），`$timestamp`、`$timestampMs` 与 `$isoTimestamp` 共用。
    now: Option<u64>,
    now_ms: Option<u128>,
}

impl<'a> Resolver<'a> {
    pub fn new(ctx: &'a VarContext<'a>) -> Self {
        Self::with_config(ctx, ResolverConfig::default())
    }

    pub fn with_config(ctx: &'a VarContext<'a>, config: ResolverConfig) -> Self {
        Self {
            ctx,
            config,
            dynamic: HashMap::new(),
            unresolved: BTreeSet::new(),
            now: None,
            now_ms: None,
        }
    }

    /// 没有 `{{` 时零分配原样返回。
    pub fn resolve<'s>(&mut self, input: &'s str) -> Cow<'s, str> {
        if memmem::find(input.as_bytes(), b"{{").is_none() {
            return Cow::Borrowed(input);
        }
        let mut stack = Vec::new();
        Cow::Owned(self.expand(input, &mut stack))
    }

    /// 原地替换；没变化时不重新分配。
    pub fn resolve_in(&mut self, s: &mut String) {
        let replaced = match self.resolve(s.as_str()) {
            Cow::Owned(o) => Some(o),
            Cow::Borrowed(_) => None,
        };
        if let Some(o) = replaced {
            *s = o;
        }
    }

    pub fn finish(self) -> BTreeSet<String> {
        self.unresolved
    }

    /// 原地替换草稿中的 JSON / JSONC 文本，仅替换注释外部的 `{{...}}`；若剥离注释后
    /// 是合法 JSON 则保留注释原文并返回，否则退回整串替换。
    pub fn resolve_json_with_comments(&mut self, text: &mut String) {
        if memmem::find(text.as_bytes(), b"{{").is_none() {
            return;
        }
        let spans = comment_spans(text);
        if spans.is_empty() {
            self.resolve_in(text);
            return;
        }
        let saved_unresolved = std::mem::take(&mut self.unresolved);
        let mut candidate = String::with_capacity(text.len());
        let mut cursor = 0;
        let mut stack = Vec::new();
        for span in spans {
            let slice = &text[cursor..span.start];
            if memmem::find(slice.as_bytes(), b"{{").is_some() {
                candidate.push_str(&self.expand(slice, &mut stack));
            } else {
                candidate.push_str(slice);
            }
            candidate.push_str(&text[span.clone()]);
            cursor = span.end;
        }
        let tail = &text[cursor..];
        if memmem::find(tail.as_bytes(), b"{{").is_some() {
            candidate.push_str(&self.expand(tail, &mut stack));
        } else {
            candidate.push_str(tail);
        }
        let local_unresolved = std::mem::replace(&mut self.unresolved, saved_unresolved);
        if is_valid_json(strip_json_comments(&candidate).as_bytes()) {
            *text = candidate;
            self.unresolved.extend(local_unresolved);
        } else {
            self.resolve_in(text);
        }
    }
    /// `stack` 是正在展开的名字链，用来判断循环与深度。
    fn expand(&mut self, input: &str, stack: &mut Vec<String>) -> String {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(start) = memmem::find(rest.as_bytes(), b"{{") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(len) = memmem::find(after.as_bytes(), b"}}") else {
                // 没有闭合：剩下的全是原文
                out.push_str(&rest[start..]);
                return out;
            };
            let raw = after[..len].trim();
            let Some((expr, pipes)) = parse_token(raw) else {
                // 不是变量（比如 `{{a{{b}}` 的外层）：吐出这两个字符，从后面继续找。
                // 段内还有 `{{` 时直接跳到其中最后一个（逐 2 字节前进会对每个 `{{` 重找一遍
                // `}}`，`"{{ x " * n + "}}"` 这类输入就成了 O(n²)）。
                out.push_str("{{");
                match last_open_in(&after.as_bytes()[..len]) {
                    Some(ix) => {
                        out.push_str(&after[..ix]);
                        rest = &after[ix..];
                    }
                    None => rest = after,
                }
                continue;
            };
            let token = &rest[start..start + 2 + len + 2];
            let expanded = if is_dynamic(expr) {
                // Dynamic values (secrets, response bodies, random values) are leaf values and
                // must never be re-expanded as templates.
                self.value_of(expr)
            } else {
                match self.value_of(expr) {
                    Some(value) if stack.len() < MAX_DEPTH && !stack.iter().any(|n| n == expr) => {
                        stack.push(expr.to_string());
                        let inner = self.expand(&value, stack);
                        stack.pop();
                        Some(inner)
                    }
                    _ => None,
                }
            };
            match expanded {
                Some(mut value) => {
                    if let Some(pipe_chain) = pipes {
                        let mut pipe_ok = true;
                        for pipe in pipe_chain.split('|') {
                            match apply_pipe(&value, pipe) {
                                Some(next) => value = next,
                                None => {
                                    pipe_ok = false;
                                    break;
                                }
                            }
                        }
                        if pipe_ok {
                            out.push_str(&value);
                        } else {
                            self.unresolved.insert(raw.to_string());
                            out.push_str(token);
                        }
                    } else {
                        out.push_str(&value);
                    }
                }
                None => {
                    self.unresolved.insert(expr.to_string());
                    out.push_str(token);
                }
            }
            rest = &after[len + 2..];
        }
        out.push_str(rest);
        out
    }

    fn value_of(&mut self, name: &str) -> Option<String> {
        if is_dynamic(name) {
            if let Some(v) = self.dynamic.get(name) {
                return Some(v.clone());
            }
            let v = self.dynamic_value(name)?;
            self.dynamic.insert(name.to_string(), v.clone());
            return Some(v);
        }
        self.ctx.lookup(name).map(str::to_string)
    }

    fn dynamic_value(&mut self, name: &str) -> Option<String> {
        if let Some(env_var) = name.strip_prefix("$env.") {
            if env_var.is_empty() {
                return None;
            }
            return std::env::var(env_var).ok();
        }
        if let Some(secret_ref) = name.strip_prefix("$op.") {
            return self.resolve_op_secret(secret_ref);
        }
        if name.starts_with("$response.") {
            return self.config.response_values.get(name).cloned();
        }
        Some(match name {
            "$timestamp" => self.now().to_string(),
            "$timestampMs" => self.now_ms().to_string(),
            "$isoTimestamp" => iso_utc(self.now()),
            "$randomUUID" | "$guid" => uuid::Uuid::new_v4().to_string(),
            "$uuidv7" => generate_uuidv7(self.now_ms()),
            // Postman 语义：0..=1000
            "$randomInt" => (rand_u128() % 1001).to_string(),
            "$randomFirstName" => pick(FIRST_NAMES, rand_u64()).to_string(),
            "$randomLastName" => pick(LAST_NAMES, rand_u64()).to_string(),
            "$randomFullName" => {
                let r = rand_u128();
                let first = pick(FIRST_NAMES, r as u64);
                let last = pick(LAST_NAMES, (r >> 64) as u64);
                format!("{first} {last}")
            }
            "$randomEmail" => {
                let r = rand_u128();
                let first = pick(FIRST_NAMES, r as u64).to_ascii_lowercase();
                let last = pick(LAST_NAMES, (r >> 32) as u64).to_ascii_lowercase();
                let num = ((r >> 64) as u64) % 1000;
                let domain = pick(EMAIL_DOMAINS, (r >> 96) as u64);
                format!("{first}.{last}{num}@{domain}")
            }
            "$randomPhone" => {
                let r = rand_u128();
                let area = 200 + ((r as u64) % 800);
                let prefix = 200 + (((r >> 32) as u64) % 800);
                let line = ((r >> 64) as u64) % 10_000;
                format!("+1-{area:03}-{prefix:03}-{line:04}")
            }
            "$randomIP" => {
                let r = rand_u64();
                let a = 1 + (r % 223);
                let b = (r >> 8) & 0xff;
                let c = (r >> 16) & 0xff;
                let d = (r >> 24) & 0xff;
                format!("{a}.{b}.{c}.{d}")
            }
            "$randomIPv6" => {
                let r = rand_u128();
                let seg = |shift: u32| ((r >> shift) & 0xffff) as u16;
                format!(
                    "{:04x}:{:04x}:{:04x}:{:04x}:{:04x}:{:04x}:{:04x}:{:04x}",
                    seg(112),
                    seg(96),
                    seg(80),
                    seg(64),
                    seg(48),
                    seg(32),
                    seg(16),
                    seg(0),
                )
            }
            "$randomAlphaNumeric" => {
                let ch = ALPHANUMERIC_CHARS[(rand_u64() as usize) % ALPHANUMERIC_CHARS.len()];
                (ch as char).to_string()
            }
            "$randomHexColor" => format!("#{:06x}", rand_u64() & 0x00ff_ffff),
            "$randomDomainName" => {
                let r = rand_u128();
                let adj = pick(DOMAIN_ADJECTIVES, r as u64);
                let noun = pick(DOMAIN_NOUNS, (r >> 32) as u64);
                let tld = pick(DOMAIN_TLDS, (r >> 64) as u64);
                format!("{adj}-{noun}.{tld}")
            }
            "$randomLoremSentence" => random_lorem_sentence(),
            "$randomBoolean" => {
                if rand_u64() & 1 == 0 {
                    "false".to_string()
                } else {
                    "true".to_string()
                }
            }
            _ => return None,
        })
    }

    fn resolve_op_secret(&self, secret_ref: &str) -> Option<String> {
        if !self.config.allow_external_secret_providers {
            return None;
        }
        let secret_ref = secret_ref.trim();
        if secret_ref.is_empty() || secret_ref.contains(['\0', '\n', '\r']) {
            return None;
        }
        let cache = self
            .config
            .op_cache
            .as_ref()
            .unwrap_or_else(|| default_op_cache());
        if let Some(cached) = cache.get(secret_ref) {
            return Some(cached);
        }
        let bin = self
            .config
            .op_cli_binary
            .clone()
            .unwrap_or_else(|| PathBuf::from("op"));
        let timeout = self.config.op_timeout.unwrap_or(DEFAULT_OP_TIMEOUT);
        let value = invoke_op_cli(&bin, secret_ref, timeout)?;
        cache.insert(secret_ref.to_string(), value.clone());
        Some(value)
    }

    fn now(&mut self) -> u64 {
        if let Some(s) = self.now {
            return s;
        }
        let d = unix_duration();
        let secs = d.as_secs();
        self.now = Some(secs);
        self.now_ms = Some(d.as_millis());
        secs
    }

    fn now_ms(&mut self) -> u128 {
        if let Some(ms) = self.now_ms {
            return ms;
        }
        if let Some(s) = self.now {
            let ms = u128::from(s) * 1000;
            self.now_ms = Some(ms);
            return ms;
        }
        let d = unix_duration();
        self.now = Some(d.as_secs());
        let ms = d.as_millis();
        self.now_ms = Some(ms);
        ms
    }
}

/// `seg`（`{{` 与其后第一个 `}}` 之间的内容）里还有 `{{` 时，返回逐个前进会停在的**最后一个**
/// `{{` 的起点；没有则 None。
///
/// 逐个前进是从左到右、不重叠地匹配：一串连续的 `{` 两两配对，奇数个时最后一个落单。
/// 所以不能直接用 `rfind` 的位置（它可能落在重叠处，比如 `{{{` 里的第 1 个字节），
/// 要按这串 `{` 的起点对齐到偶数偏移。`seg` 紧跟在一个已配对的 `{{` 之后，从它开头对齐即可。
fn last_open_in(seg: &[u8]) -> Option<usize> {
    let last = memmem::rfind(seg, b"{{")?;
    // `last + 1` 是最后一串 `{` 的最后一个字节（否则 rfind 会找到更靠后的位置）
    let run_start = seg[..last]
        .iter()
        .rposition(|&b| b != b'{')
        .map_or(0, |i| i + 1);
    let run_len = last + 2 - run_start;
    Some(run_start + (run_len / 2 - 1) * 2)
}

/// `resolve_draft` 的结果：替换后的草稿 + 未解析的名字（按名字排序去重）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub draft: RequestDraft,
    pub unresolved: BTreeSet<String>,
}

fn resolve_kvs(r: &mut Resolver, kvs: &mut [KeyValue], keys: bool) {
    for kv in kvs.iter_mut().filter(|kv| kv.enabled) {
        if keys {
            r.resolve_in(&mut kv.key);
        }
        r.resolve_in(&mut kv.value);
    }
}

fn resolve_path(r: &mut Resolver, path: &mut PathBuf) {
    if let Some(s) = path.to_str()
        && s.contains("{{")
    {
        let replaced = r.resolve(s).into_owned();
        *path = PathBuf::from(replaced);
    }
}

/// 原地替换草稿的所有可替换字段（只处理启用的行），放进 [`Resolved`]。
///
/// 按值接收：调用方手里都是刚取出、用完即丢的草稿，不必再为多 MB 的 body 克隆一次。
/// Path 参数只替换值——key 由 URL 里的 `{id}` 驱动。前置操作的值**不在这里**替换，
/// 它们在执行时（[`crate::ops::run_pre_ops`]）按当时的变量表替换。
pub fn resolve_draft(draft: RequestDraft, ctx: &VarContext) -> Resolved {
    resolve_draft_with_config(draft, ctx, ResolverConfig::default())
}

/// Same as [`resolve_draft`], accepting a [`ResolverConfig`] for opt-in external secret providers
/// (`{{$op.*}}`) and pre-resolved chained response values (`{{$response.*}}`).
pub fn resolve_draft_with_config(
    draft: RequestDraft,
    ctx: &VarContext,
    config: ResolverConfig,
) -> Resolved {
    let mut r = Resolver::with_config(ctx, config);
    let mut out = draft;
    r.resolve_in(&mut out.url);
    resolve_kvs(&mut r, &mut out.path_params, false);
    resolve_kvs(&mut r, &mut out.params, true);
    resolve_kvs(&mut r, &mut out.headers, true);
    match &mut out.auth {
        AuthConfig::Inherit | AuthConfig::None => {}
        AuthConfig::Bearer { token } => r.resolve_in(token),
        AuthConfig::Basic { username, password } | AuthConfig::Digest { username, password } => {
            r.resolve_in(username);
            r.resolve_in(password);
        }
        AuthConfig::ApiKey { key, value, .. } => {
            r.resolve_in(key);
            r.resolve_in(value);
        }
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            session_token,
            region,
            service,
        } => {
            for field in [access_key, secret_key, session_token, region, service] {
                r.resolve_in(field);
            }
        }
        AuthConfig::OAuth2 {
            token_url,
            auth_url,
            client_id,
            client_secret,
            scope,
            username,
            password,
            device_auth_url,
            audience,
            ..
        } => {
            for field in [
                token_url,
                auth_url,
                client_id,
                client_secret,
                scope,
                username,
                password,
                device_auth_url,
                audience,
            ] {
                r.resolve_in(field);
            }
        }
        AuthConfig::JwtBearer {
            secret,
            payload,
            header_prefix,
            ..
        } => {
            r.resolve_in(secret);
            r.resolve_json_with_comments(payload);
            r.resolve_in(header_prefix);
        }
    }
    r.resolve_in(&mut out.options.unix_socket);
    match &mut out.body {
        BodyKind::None => {}
        BodyKind::Raw {
            format: RawFormat::Json,
            text,
        } => r.resolve_json_with_comments(text),
        BodyKind::Raw { text, .. } => r.resolve_in(text),
        BodyKind::FormData { fields } => {
            for f in fields.iter_mut().filter(|f| f.enabled) {
                r.resolve_in(&mut f.key);
                match &mut f.value {
                    FormValue::Text { value } => r.resolve_in(value),
                    FormValue::File { path, .. } => resolve_path(&mut r, path),
                }
            }
        }
        BodyKind::FormUrlEncoded { fields } => resolve_kvs(&mut r, fields, true),
        BodyKind::Binary { path, .. } => resolve_path(&mut r, path),
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => {
            r.resolve_in(query);
            r.resolve_json_with_comments(variables);
            r.resolve_in(operation_name);
        }
    }
    match out.kind {
        RequestKind::Grpc => {
            r.resolve_in(&mut out.grpc.service);
            r.resolve_in(&mut out.grpc.method);
            r.resolve_json_with_comments(&mut out.grpc.message);
        }
        RequestKind::SocketIo => {
            r.resolve_in(&mut out.socketio.path);
            r.resolve_in(&mut out.socketio.namespace);
            r.resolve_json_with_comments(&mut out.socketio.auth_json);
        }
        RequestKind::Mqtt => {
            r.resolve_in(&mut out.mqtt.client_id);
            r.resolve_in(&mut out.mqtt.username);
            r.resolve_in(&mut out.mqtt.password);
            r.resolve_in(&mut out.mqtt.will_topic);
            r.resolve_in(&mut out.mqtt.will_payload);
        }
        RequestKind::Mcp => {
            r.resolve_in(&mut out.mcp.stdio.command);
            for arg in &mut out.mcp.stdio.args {
                r.resolve_in(arg);
            }
            r.resolve_in(&mut out.mcp.stdio.cwd);
            for kv in out.mcp.stdio.env.iter_mut().filter(|kv| kv.enabled) {
                r.resolve_in(&mut kv.key);
                r.resolve_in(&mut kv.value);
            }
        }
        RequestKind::StunTurn => {
            r.resolve_in(&mut out.stun_turn.username);
            r.resolve_in(&mut out.stun_turn.credential);
            for server in out.stun_turn.extra_servers.iter_mut().filter(|s| s.enabled) {
                r.resolve_in(&mut server.urls);
                r.resolve_in(&mut server.username);
                r.resolve_in(&mut server.credential);
            }
        }
        RequestKind::WebRtc => {
            r.resolve_in(&mut out.webrtc.bearer_token);
            r.resolve_in(&mut out.webrtc.data_channel_label);
            for server in out.webrtc.ice_servers.iter_mut().filter(|s| s.enabled) {
                r.resolve_in(&mut server.urls);
                r.resolve_in(&mut server.username);
                r.resolve_in(&mut server.credential);
            }
        }
        RequestKind::S3 => {
            r.resolve_in(&mut out.s3.endpoint);
            r.resolve_in(&mut out.s3.bucket);
            r.resolve_in(&mut out.s3.prefix);
            r.resolve_in(&mut out.s3.region);
            r.resolve_in(&mut out.s3.account_id);
            r.resolve_in(&mut out.s3.public_base_url);
            r.resolve_in(&mut out.s3.access_key);
            r.resolve_in(&mut out.s3.secret_key);
            r.resolve_in(&mut out.s3.session_token);
            r.resolve_in(&mut out.s3.object_key);
        }
        RequestKind::WebDav => {
            r.resolve_in(&mut out.webdav.username);
            r.resolve_in(&mut out.webdav.password);
            r.resolve_in(&mut out.webdav.target_path);
            r.resolve_in(&mut out.webdav.xml_body);
        }
        RequestKind::Http | RequestKind::WebSocket | RequestKind::Diagnostics => {}
    }
    for post in out.post_ops.iter_mut().filter(|o| o.enabled) {
        // Exists 不看期望值：不替换，也就不会因残留的 `{{x}}` 报未解析
        if let PostOpKind::Assert { op, expected, .. } = &mut post.kind
            && *op != AssertOp::Exists
        {
            r.resolve_in(expected);
        }
    }
    Resolved {
        draft: out,
        unresolved: r.finish(),
    }
}

/// Extracts all unique `$response.*` expression heads (stripping any `| pipe` suffix)
/// referenced in `text`.
pub fn extract_response_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    collect_response_tokens_in_str(text, None, &mut Vec::new(), &mut seen, &mut out);
    out
}

fn collect_response_tokens_in_str(
    input: &str,
    ctx: Option<&VarContext<'_>>,
    stack: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    if memmem::find(input.as_bytes(), b"{{").is_none() {
        return;
    }
    let mut rest = input;
    while let Some(start) = memmem::find(rest.as_bytes(), b"{{") {
        let after = &rest[start + 2..];
        let Some(len) = memmem::find(after.as_bytes(), b"}}") else {
            return;
        };
        let raw = after[..len].trim();
        let Some((expr, _)) = parse_token(raw) else {
            match last_open_in(&after.as_bytes()[..len]) {
                Some(ix) => rest = &after[ix..],
                None => rest = after,
            }
            continue;
        };
        if expr.starts_with("$response.") {
            if seen.insert(expr.to_string()) {
                out.push(expr.to_string());
            }
        } else if !is_dynamic(expr)
            && let Some(ctx) = ctx
            && stack.len() < MAX_DEPTH
            && !stack.iter().any(|n| n == expr)
            && let Some(val) = ctx.lookup(expr)
        {
            stack.push(expr.to_string());
            collect_response_tokens_in_str(val, Some(ctx), stack, seen, out);
            stack.pop();
        }
        rest = &after[len + 2..];
    }
}

fn collect_response_tokens_in_json(
    text: &str,
    ctx: Option<&VarContext<'_>>,
    stack: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    if memmem::find(text.as_bytes(), b"{{").is_none() {
        return;
    }
    let spans = comment_spans(text);
    if spans.is_empty() {
        collect_response_tokens_in_str(text, ctx, stack, seen, out);
        return;
    }
    let mut cursor = 0;
    for span in spans {
        collect_response_tokens_in_str(&text[cursor..span.start], ctx, stack, seen, out);
        cursor = span.end;
    }
    collect_response_tokens_in_str(&text[cursor..], ctx, stack, seen, out);
}

/// Scans all resolvable fields of `draft` (plus enabled pre-op values and, when `ctx` is provided,
/// transitively referenced variables) and returns unique `$response.*` expression heads in order.
pub fn collect_draft_response_tokens(
    draft: &RequestDraft,
    ctx: Option<&VarContext<'_>>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack = Vec::new();
    macro_rules! scan {
        ($s:expr) => {
            collect_response_tokens_in_str($s, ctx, &mut stack, &mut seen, &mut out)
        };
    }
    macro_rules! scan_json {
        ($s:expr) => {
            collect_response_tokens_in_json($s, ctx, &mut stack, &mut seen, &mut out)
        };
    }
    scan!(&draft.url);
    for kv in draft.path_params.iter().filter(|kv| kv.enabled) {
        scan!(&kv.value);
    }
    for kv in draft.params.iter().filter(|kv| kv.enabled) {
        scan!(&kv.key);
        scan!(&kv.value);
    }
    for kv in draft.headers.iter().filter(|kv| kv.enabled) {
        scan!(&kv.key);
        scan!(&kv.value);
    }
    match &draft.auth {
        AuthConfig::Inherit | AuthConfig::None => {}
        AuthConfig::Bearer { token } => scan!(token),
        AuthConfig::Basic { username, password } | AuthConfig::Digest { username, password } => {
            scan!(username);
            scan!(password);
        }
        AuthConfig::ApiKey { key, value, .. } => {
            scan!(key);
            scan!(value);
        }
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            session_token,
            region,
            service,
        } => {
            for field in [access_key, secret_key, session_token, region, service] {
                scan!(field);
            }
        }
        AuthConfig::OAuth2 {
            token_url,
            auth_url,
            client_id,
            client_secret,
            scope,
            username,
            password,
            device_auth_url,
            audience,
            ..
        } => {
            for field in [
                token_url,
                auth_url,
                client_id,
                client_secret,
                scope,
                username,
                password,
                device_auth_url,
                audience,
            ] {
                scan!(field);
            }
        }
        AuthConfig::JwtBearer {
            secret,
            payload,
            header_prefix,
            ..
        } => {
            scan!(secret);
            scan_json!(payload);
            scan!(header_prefix);
        }
    }
    scan!(&draft.options.unix_socket);
    match &draft.body {
        BodyKind::None => {}
        BodyKind::Raw {
            format: RawFormat::Json,
            text,
        } => scan_json!(text),
        BodyKind::Raw { text, .. } => scan!(text),
        BodyKind::FormData { fields } => {
            for f in fields.iter().filter(|f| f.enabled) {
                scan!(&f.key);
                match &f.value {
                    FormValue::Text { value } => scan!(value),
                    FormValue::File { path, .. } => {
                        if let Some(s) = path.to_str() {
                            scan!(s);
                        }
                    }
                }
            }
        }
        BodyKind::FormUrlEncoded { fields } => {
            for kv in fields.iter().filter(|kv| kv.enabled) {
                scan!(&kv.key);
                scan!(&kv.value);
            }
        }
        BodyKind::Binary { path, .. } => {
            if let Some(s) = path.to_str() {
                scan!(s);
            }
        }
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => {
            scan!(query);
            scan_json!(variables);
            scan!(operation_name);
        }
    }
    match draft.kind {
        RequestKind::Grpc => {
            scan!(&draft.grpc.service);
            scan!(&draft.grpc.method);
            scan_json!(&draft.grpc.message);
        }
        RequestKind::SocketIo => {
            scan!(&draft.socketio.path);
            scan!(&draft.socketio.namespace);
            scan_json!(&draft.socketio.auth_json);
        }
        RequestKind::Mqtt => {
            scan!(&draft.mqtt.client_id);
            scan!(&draft.mqtt.username);
            scan!(&draft.mqtt.password);
            scan!(&draft.mqtt.will_topic);
            scan!(&draft.mqtt.will_payload);
        }
        RequestKind::Mcp => {
            scan!(&draft.mcp.stdio.command);
            for arg in &draft.mcp.stdio.args {
                scan!(arg);
            }
            scan!(&draft.mcp.stdio.cwd);
            for kv in draft.mcp.stdio.env.iter().filter(|kv| kv.enabled) {
                scan!(&kv.key);
                scan!(&kv.value);
            }
        }
        RequestKind::StunTurn => {
            scan!(&draft.stun_turn.username);
            scan!(&draft.stun_turn.credential);
            for server in draft.stun_turn.extra_servers.iter().filter(|s| s.enabled) {
                scan!(&server.urls);
                scan!(&server.username);
                scan!(&server.credential);
            }
        }
        RequestKind::WebRtc => {
            scan!(&draft.webrtc.bearer_token);
            scan!(&draft.webrtc.data_channel_label);
            for server in draft.webrtc.ice_servers.iter().filter(|s| s.enabled) {
                scan!(&server.urls);
                scan!(&server.username);
                scan!(&server.credential);
            }
        }
        RequestKind::S3 => {
            for field in [
                &draft.s3.endpoint,
                &draft.s3.bucket,
                &draft.s3.prefix,
                &draft.s3.region,
                &draft.s3.account_id,
                &draft.s3.public_base_url,
                &draft.s3.access_key,
                &draft.s3.secret_key,
                &draft.s3.session_token,
                &draft.s3.object_key,
            ] {
                scan!(field);
            }
        }
        RequestKind::WebDav => {
            scan!(&draft.webdav.username);
            scan!(&draft.webdav.password);
            scan!(&draft.webdav.target_path);
            scan!(&draft.webdav.xml_body);
        }
        RequestKind::Http | RequestKind::WebSocket | RequestKind::Diagnostics => {}
    }
    for pre in draft.pre_ops.iter().filter(|o| o.enabled) {
        let PreOpKind::SetVariable { value, .. } = &pre.kind;
        scan!(value);
    }
    for post in draft.post_ops.iter().filter(|o| o.enabled) {
        if let PostOpKind::Assert { op, expected, .. } = &post.kind
            && *op != AssertOp::Exists
        {
            scan!(expected);
        }
    }
    out
}

/// Synchronously extracts values for any `$response.*` tokens in `draft` whose upstream request
/// is already present in `cache` for `env_id` (without performing network I/O).
pub fn resolve_cached_responses(
    draft: &RequestDraft,
    requests: &[SavedRequest],
    cache: &ResponseCache,
    env_id: Option<Ulid>,
    ctx: Option<&VarContext<'_>>,
) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for token in collect_draft_response_tokens(draft, ctx) {
        let Some(parsed) = parse_response_ref(&token) else {
            continue;
        };
        let Some(target_req) = find_saved_request(requests, parsed.target) else {
            continue;
        };
        let Some(cached) = cache.get(target_req.id, env_id) else {
            continue;
        };
        if let Some(val) = cached.extract(&parsed.selector) {
            values.insert(token, val);
        }
    }
    values
}

/// Parses a standard `.env` file (`KEY=VALUE`, optional `export ` prefix, single/double quotes,
/// `#` comments) into secret-flagged [`Variable`] rows ready for local vault import.
pub fn parse_dotenv(text: &str) -> Vec<Variable> {
    let mut vars = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if !valid_name(key) {
            continue;
        }
        let val = unquote_dotenv_value(v.trim());
        let mut var = Variable::new(key, val);
        var.secret = true;
        vars.push(var);
    }
    vars
}

fn unquote_dotenv_value(v: &str) -> String {
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        return inner
            .replace("\\n", "\n")
            .replace("\\r", "\r")
            .replace("\\t", "\t")
            .replace("\\\"", "\"")
            .replace("\\\\", "\\");
    }
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].to_string();
    }
    // Strip unquoted trailing comment ` # ...`
    match v.find(" #") {
        Some(ix) => v[..ix].trim_end().to_string(),
        None => v.to_string(),
    }
}

/// Result of overlaying three-state local overrides, local encrypted secrets, and team encrypted
/// secrets onto shared [`VariableSets`].
#[derive(Debug, Clone)]
pub struct EffectiveVariableSets {
    pub sets: crate::model::VariableSets,
    /// Secret keys declared (`secret: true`) with an empty value in all local/team vaults.
    pub missing_secrets: Vec<String>,
    /// Team secret keys blocked because the target URL did not match their `allowed_hosts`.
    pub blocked_team_secrets: Vec<String>,
}

/// Produces an effective [`VariableSets`] by layering:
/// Shared -> Team encrypted secrets (host-checked if `target_url` is provided, and always recorded
/// in `secret_host_rules` for per-request enforcement) -> Local secrets -> Machine-local overrides
/// (highest local precedence).
pub fn compose_effective_variables(
    shared: &crate::model::VariableSets,
    local_overrides: &crate::workspace::LocalVariableOverrides,
    local_secrets: &crate::crypto::vault::LocalSecrets,
    team_secrets: &crate::crypto::vault::TeamSecrets,
    target_url: Option<&str>,
) -> EffectiveVariableSets {
    let mut out = shared.clone();
    out.secret_host_rules = crate::model::SecretHostRules::default();
    let mut missing = BTreeSet::new();
    let mut blocked = BTreeSet::new();

    // If the caller passed a raw URL containing `{{var}}` placeholders (e.g. `{{base_url}}/v1`),
    // resolve it against unrestricted shared + local variables first so host allowlists don't
    // falsely reject legitimate templated URLs.
    let resolved_target_url: Option<String> = target_url.map(|raw| {
        if raw.contains("{{") {
            let mut prelim = shared.clone();
            apply_local_layers(&mut prelim, local_secrets, local_overrides);
            let ctx = prelim.context(&[]);
            let resolved = Resolver::new(&ctx).resolve(raw).into_owned();
            crate::model::normalize_url_for_host_check(&resolved).into_owned()
        } else {
            crate::model::normalize_url_for_host_check(raw).into_owned()
        }
    });

    // 1. Apply team encrypted secrets and record any non-empty `allowed_hosts` rules.
    let apply_team = |list: &mut Vec<Variable>,
                      rules: &mut std::collections::BTreeMap<String, Vec<String>>,
                      entries: &[crate::crypto::vault::TeamSecretEntry],
                      blocked: &mut BTreeSet<String>| {
        for entry in entries {
            if let Some(url) = resolved_target_url.as_deref()
                && !entry.is_allowed_for_url(url)
            {
                blocked.insert(entry.key.clone());
                continue;
            }
            upsert_effective_var(list, &entry.key, &entry.value, true);
            if !entry.allowed_hosts.is_empty() {
                rules.insert(entry.key.clone(), entry.allowed_hosts.clone());
            }
        }
    };
    apply_team(
        &mut out.globals,
        &mut out.secret_host_rules.globals,
        &team_secrets.globals,
        &mut blocked,
    );
    for (env_id, entries) in &team_secrets.environments {
        if let Some(env) = out.environments.iter_mut().find(|e| e.id == *env_id) {
            let rules = out
                .secret_host_rules
                .environments
                .entry(*env_id)
                .or_default();
            apply_team(&mut env.variables, rules, entries, &mut blocked);
            if rules.is_empty() {
                out.secret_host_rules.environments.remove(env_id);
            }
        }
    }
    for (folder_id, entries) in &team_secrets.folders {
        let list = out.folders.entry(*folder_id).or_default();
        let rules = out.secret_host_rules.folders.entry(*folder_id).or_default();
        apply_team(list, rules, entries, &mut blocked);
        if rules.is_empty() {
            out.secret_host_rules.folders.remove(folder_id);
        }
    }

    // 2 & 3. Apply machine-local encrypted secrets and overrides (personal overrides replace
    // team secrets and clear their team host restriction for that scope+key).
    apply_local_layers(&mut out, local_secrets, local_overrides);

    // 4. Identify secret variables that still have empty values (for UI "missing N secrets" banner).
    // Walk the active environment inheritance chain root -> child so a non-empty child override
    // satisfies an empty parent secret.
    for v in out
        .globals
        .iter()
        .filter(|v| v.enabled && v.secret && v.value.is_empty())
    {
        missing.insert(v.key.clone());
    }
    for env in out.env_chain(out.active_environment) {
        for v in env.variables.iter().filter(|v| v.enabled) {
            if v.secret && v.value.is_empty() {
                missing.insert(v.key.clone());
            } else if !v.value.is_empty() {
                missing.remove(&v.key);
            }
        }
    }

    EffectiveVariableSets {
        sets: out,
        missing_secrets: missing.into_iter().collect(),
        blocked_team_secrets: blocked.into_iter().collect(),
    }
}

fn apply_local_layers(
    out: &mut crate::model::VariableSets,
    local_secrets: &crate::crypto::vault::LocalSecrets,
    local_overrides: &crate::workspace::LocalVariableOverrides,
) {
    // 2. Machine-local encrypted secrets (override team secrets if user set a personal value).
    for (k, v) in &local_secrets.globals {
        upsert_effective_var(&mut out.globals, k, v, true);
        out.secret_host_rules.globals.remove(k);
    }
    for (env_id, map) in &local_secrets.environments {
        if let Some(env) = out.environments.iter_mut().find(|e| e.id == *env_id) {
            for (k, v) in map {
                upsert_effective_var(&mut env.variables, k, v, true);
                if let Some(rules) = out.secret_host_rules.environments.get_mut(env_id) {
                    rules.remove(k);
                }
            }
        }
    }
    for (folder_id, map) in &local_secrets.folders {
        let list = out.folders.entry(*folder_id).or_default();
        for (k, v) in map {
            upsert_effective_var(list, k, v, true);
            if let Some(rules) = out.secret_host_rules.folders.get_mut(folder_id) {
                rules.remove(k);
            }
        }
    }

    // 3. Machine-local overrides (highest local precedence; never dirties shared files).
    for (k, v) in &local_overrides.globals {
        upsert_effective_var(&mut out.globals, k, v, false);
        out.secret_host_rules.globals.remove(k);
    }
    for (env_id, map) in &local_overrides.environments {
        if let Some(env) = out.environments.iter_mut().find(|e| e.id == *env_id) {
            for (k, v) in map {
                upsert_effective_var(&mut env.variables, k, v, false);
                if let Some(rules) = out.secret_host_rules.environments.get_mut(env_id) {
                    rules.remove(k);
                }
            }
        }
    }
    for (folder_id, map) in &local_overrides.folders {
        let list = out.folders.entry(*folder_id).or_default();
        for (k, v) in map {
            upsert_effective_var(list, k, v, false);
            if let Some(rules) = out.secret_host_rules.folders.get_mut(folder_id) {
                rules.remove(k);
            }
        }
    }
    out.secret_host_rules
        .environments
        .retain(|_, m| !m.is_empty());
    out.secret_host_rules.folders.retain(|_, m| !m.is_empty());
}

fn upsert_effective_var(list: &mut Vec<Variable>, key: &str, value: &str, force_secret: bool) {
    if let Some(existing) = list.iter_mut().find(|v| v.enabled && v.key == key) {
        existing.value = value.to_string();
        if force_secret {
            existing.secret = true;
        }
    } else {
        let mut var = Variable::new(key, value);
        var.secret = force_secret;
        list.push(var);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AssertOp, BodyKind, FormField, FormValue, KeyValue, PostOp, PostOpKind, PreOpKind,
        RawFormat, RequestDraft, ResponseSource, VarScope,
    };
    use std::path::PathBuf;

    fn vars(pairs: &[(&str, &str)]) -> Vec<Variable> {
        pairs.iter().map(|(k, v)| Variable::new(*k, *v)).collect()
    }

    #[test]
    fn plain_text_is_borrowed_and_untouched() {
        let ctx = VarContext::EMPTY;
        let mut r = Resolver::new(&ctx);
        assert!(matches!(r.resolve("no vars {single}"), Cow::Borrowed(_)));
        assert!(r.finish().is_empty());
    }

    #[test]
    fn layers_override_low_to_high_and_first_enabled_wins() {
        let globals = vars(&[("a", "g"), ("b", "g"), ("c", "g")]);
        let group = vars(&[("b", "grp"), ("c", "grp")]);
        let env = vec![
            Variable {
                enabled: false,
                ..Variable::new("c", "disabled")
            },
            Variable::new("c", "env1"),
            Variable::new("c", "env2"),
        ];
        let ctx = VarContext::new(&globals, &[&group], &env);
        let mut r = Resolver::new(&ctx);
        assert_eq!(r.resolve("{{a}}/{{b}}/{{c}}"), "g/grp/env1");
        assert!(r.finish().is_empty());
    }

    #[test]
    fn nearer_folder_wins_and_env_beats_all() {
        let globals = vars(&[("x", "g")]);
        let a = vars(&[("x", "a")]);
        let mut b = vars(&[("x", "b")]);
        let resolve = |env: &[Variable], b: &[Variable]| {
            let ctx = VarContext::new(&globals, &[&a, b], env);
            Resolver::new(&ctx).resolve("{{x}}").into_owned()
        };
        assert_eq!(resolve(&[], &b), "b");
        assert_eq!(resolve(&vars(&[("x", "e")]), &b), "e");
        b[0].enabled = false;
        assert_eq!(resolve(&[], &b), "a");
    }

    #[test]
    fn names_are_trimmed_and_unknown_kept_verbatim() {
        let globals = vars(&[("tok", "T")]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let mut r = Resolver::new(&ctx);
        assert_eq!(r.resolve("x={{ tok }}&y={{nope}}"), "x=T&y={{nope}}");
        let unresolved = r.finish();
        assert_eq!(
            unresolved.into_iter().collect::<Vec<_>>(),
            vec!["nope".to_string()]
        );
    }

    #[test]
    fn invalid_names_and_unclosed_braces_are_left_alone() {
        let globals = vars(&[("b", "B"), ("c", "C"), ("x", "X")]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let mut r = Resolver::new(&ctx);
        for (input, want) in [
            // 外层名字含 `{`：不是变量；内层 {{b}} 照常替换
            ("{{a{{b}}", "{{aB"),
            ("{{{c}}", "{{{c}}"),
            ("{{{{c}}", "{{C"),
            ("{{a{{{}}", "{{a{{{}}"),
            ("{{unclosed", "{{unclosed"),
            ("{{}}", "{{}}"),
            // 连续的 `{` 从左到右不重叠地两两配对：奇数个时落单的 `{` 让里面的名字不成立
            ("{{{{{x}}", "{{{{{x}}"),
            ("{{{{{{x}}", "{{{{X"),
            ("{{{ {{x}}", "{{{ X"),
            ("{{ {{{x}} }}", "{{ {{{x}} }}"),
            ("{{a}b}}{{x}}", "{{a}b}}X"),
        ] {
            assert_eq!(r.resolve(input), want, "{input:?}");
        }
        assert!(r.finish().is_empty());
    }

    /// 名字非法时若只前进 2 字节再重找 `}}`，`"{{ x " * n + "}}"` 是 O(n²)；
    /// 替换会在 UI 主线程上对多 MB 的 body 执行，必须线性。
    #[test]
    fn malformed_braces_resolve_in_linear_time() {
        let input = "{{ x ".repeat(200_000) + "}}";
        assert!(input.len() >= 1_000_000);
        let ctx = VarContext::EMPTY;
        let mut r = Resolver::new(&ctx);
        let started = std::time::Instant::now();
        let out = r.resolve(&input);
        let elapsed = started.elapsed();
        assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");
        assert_eq!(out, input.as_str());
        assert_eq!(r.finish(), BTreeSet::from(["x".to_string()]));
    }

    #[test]
    fn nested_values_expand_up_to_max_depth_and_cycles_stop() {
        let globals = vars(&[
            ("base", "https://{{host}}/v1"),
            ("host", "{{env}}.example.com"),
            ("env", "dev"),
            ("loop_a", "{{loop_b}}"),
            ("loop_b", "{{loop_a}}"),
        ]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let mut r = Resolver::new(&ctx);
        assert_eq!(
            r.resolve("{{base}}/users"),
            "https://dev.example.com/v1/users"
        );
        assert_eq!(r.resolve("{{loop_a}}"), "{{loop_a}}");
        assert!(r.finish().contains("loop_a"));

        // 深度链：d0 → d1 → … → d9，超过 MAX_DEPTH 的那一段原样保留
        let chain: Vec<Variable> = (0..10)
            .map(|i| Variable::new(format!("d{i}"), format!("{{{{d{}}}}}", i + 1)))
            .chain(std::iter::once(Variable::new("d10", "end")))
            .collect();
        let ctx = VarContext::new(&chain, &[], &[]);
        let mut r = Resolver::new(&ctx);
        // d0…d7 共 MAX_DEPTH 层展开，第 9 层的 {{d8}} 原样保留
        assert_eq!(r.resolve("{{d0}}"), "{{d8}}");
        assert_eq!(r.finish(), BTreeSet::from(["d8".to_string()]));
    }

    #[test]
    fn timestamp_and_iso_timestamp_share_one_clock_reading() {
        let ctx = VarContext::EMPTY;
        let mut r = Resolver::new(&ctx);
        let ts: u64 = r.resolve("{{$timestamp}}").parse().unwrap();
        assert_eq!(r.resolve("{{$isoTimestamp}}"), iso_utc(ts));
        // 同一个 Resolver 只读一次时钟：先取 iso 再取秒数，也基于同一个读数
        let mut r = Resolver::new(&ctx);
        r.now = Some(951_782_400);
        assert_eq!(
            r.resolve("{{$isoTimestamp}} {{$timestamp}}"),
            "2000-02-29T00:00:00Z 951782400"
        );
    }

    #[test]
    fn dynamic_variables_are_generated_once_per_resolver() {
        let ctx = VarContext::EMPTY;
        let mut r = Resolver::new(&ctx);
        let a = r.resolve("{{$randomUUID}}").into_owned();
        let b = r.resolve("{{$guid}}").into_owned();
        assert_eq!(a.len(), 36);
        assert_eq!(a, a.to_lowercase());
        assert_ne!(a, b, "$guid 与 $randomUUID 是两个名字，各自取值");
        let t1 = r.resolve("{{$timestamp}}").into_owned();
        let t2 = r.resolve("{{$timestamp}}").into_owned();
        assert_eq!(t1, t2);
        assert!(t1.parse::<u64>().unwrap() > 1_767_225_600);
        let n: u32 = r.resolve("{{$randomInt}}").parse().unwrap();
        assert!(n <= 1000);
        let iso = r.resolve("{{$isoTimestamp}}").into_owned();
        assert!(iso.ends_with('Z') && iso.len() == 20, "{iso}");
        // 用户变量盖不住动态变量；未知的 $ 名字算未解析
        let globals = vars(&[("$timestamp", "user")]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let mut r = Resolver::new(&ctx);
        assert_ne!(r.resolve("{{$timestamp}}"), "user");
        assert_eq!(r.resolve("{{$nope}}"), "{{$nope}}");
        assert!(r.finish().contains("$nope"));
        assert!(is_dynamic("$timestamp") && !is_dynamic("timestamp"));
    }

    #[test]
    fn iso_utc_handles_epoch_leap_day_and_2026() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso_utc(1_767_225_600), "2026-01-01T00:00:00Z");
        assert_eq!(iso_utc(1_767_225_600 + 3_723), "2026-01-01T01:02:03Z");
    }

    #[test]
    fn resolve_draft_touches_every_field_and_reports_unresolved() {
        let globals = vars(&[
            ("h", "example.com"),
            ("k", "K"),
            ("v", "V"),
            ("p", "/tmp/f"),
        ]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let draft = RequestDraft {
            url: "https://{{h}}/users/{id}?x={{missing}}".into(),
            path_params: vec![KeyValue::new("id", "{{v}}")],
            params: vec![
                KeyValue::new("{{k}}", "{{v}}"),
                KeyValue {
                    enabled: false,
                    ..KeyValue::new("{{k}}", "off")
                },
            ],
            headers: vec![KeyValue::new("X-{{k}}", "{{v}}")],
            body: BodyKind::FormData {
                fields: vec![
                    FormField::text("{{k}}", "{{v}}"),
                    FormField::file("f", PathBuf::from("{{p}}")),
                ],
            },
            post_ops: vec![PostOp {
                enabled: true,
                kind: PostOpKind::Assert {
                    subject: ResponseSource::Status,
                    op: AssertOp::Equals,
                    expected: "{{v}}".into(),
                },
            }],
            ..Default::default()
        };
        let input = draft.clone();
        let out = resolve_draft(draft, &ctx);
        assert_eq!(
            out.draft.url,
            "https://example.com/users/{id}?x={{missing}}"
        );
        assert_eq!(out.draft.path_params[0].value, "V");
        assert_eq!(
            (
                out.draft.params[0].key.as_str(),
                out.draft.params[0].value.as_str()
            ),
            ("K", "V")
        );
        // 禁用行不替换
        assert_eq!(out.draft.params[1], input.params[1]);
        assert_eq!(out.draft.headers[0].key, "X-K");
        match &out.draft.body {
            BodyKind::FormData { fields } => {
                assert_eq!(fields[0].key, "K");
                assert_eq!(fields[0].value, FormValue::Text { value: "V".into() });
                assert_eq!(
                    fields[1].value,
                    FormValue::File {
                        path: PathBuf::from("/tmp/f"),
                        content_type: None
                    }
                );
            }
            other => panic!("{other:?}"),
        }
        match &out.draft.post_ops[0].kind {
            PostOpKind::Assert { expected, .. } => assert_eq!(expected, "V"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            out.unresolved.into_iter().collect::<Vec<_>>(),
            vec!["missing".to_string()]
        );
        // 按值接收、原地替换：与克隆的输入对比，确实改过
        assert_ne!(out.draft, input);

        let raw = RequestDraft {
            body: BodyKind::Raw {
                format: RawFormat::Json,
                text: r#"{"k":"{{v}}"}"#.into(),
            },
            ..Default::default()
        };
        let out = resolve_draft(raw, &ctx);
        assert_eq!(
            out.draft.body,
            BodyKind::Raw {
                format: RawFormat::Json,
                text: r#"{"k":"V"}"#.into()
            }
        );
        let bin = RequestDraft {
            body: BodyKind::Binary {
                path: PathBuf::from("{{p}}"),
                content_type: None,
            },
            ..Default::default()
        };
        assert_eq!(
            resolve_draft(bin, &ctx).draft.body,
            BodyKind::Binary {
                path: PathBuf::from("/tmp/f"),
                content_type: None
            }
        );
        // pre_ops 的值不在这里替换（由 ops::run_pre_ops 在执行时替换）
        let pre = RequestDraft {
            pre_ops: vec![crate::model::PreOp {
                enabled: true,
                kind: PreOpKind::SetVariable {
                    scope: VarScope::Global,
                    key: "a".into(),
                    value: "{{v}}".into(),
                },
            }],
            ..Default::default()
        };
        assert_eq!(resolve_draft(pre.clone(), &ctx).draft.pre_ops, pre.pre_ops);
        // urlencoded：启用行的 key / value 都替换，禁用行不动
        let form = RequestDraft {
            body: BodyKind::FormUrlEncoded {
                fields: vec![
                    KeyValue::new("{{k}}", "{{v}}"),
                    KeyValue {
                        enabled: false,
                        ..KeyValue::new("{{k}}", "{{v}}")
                    },
                ],
            },
            ..Default::default()
        };
        assert_eq!(
            resolve_draft(form, &ctx).draft.body,
            BodyKind::FormUrlEncoded {
                fields: vec![
                    KeyValue::new("K", "V"),
                    KeyValue {
                        enabled: false,
                        ..KeyValue::new("{{k}}", "{{v}}")
                    },
                ],
            }
        );
        // GraphQL：query 与 variables 文本都替换
        let gql = RequestDraft {
            body: BodyKind::GraphQl {
                query: "{ {{k}} }".into(),
                variables: "{\"id\": \"{{v}}\"}".into(),
                operation_name: "{{k}}Op".into(),
            },
            ..Default::default()
        };
        assert_eq!(
            resolve_draft(gql, &ctx).draft.body,
            BodyKind::GraphQl {
                query: "{ K }".into(),
                variables: "{\"id\": \"V\"}".into(),
                operation_name: "KOp".into(),
            }
        );
    }

    fn assertion(op: AssertOp, expected: &str) -> PostOp {
        PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::Status,
                op,
                expected: expected.into(),
            },
        }
    }

    /// Exists 不看期望值，所以不替换，也就不会因残留的 `{{x}}` 报未解析。
    #[test]
    fn exists_assertion_expected_is_not_resolved() {
        let globals = vars(&[("v", "V")]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let draft = RequestDraft {
            post_ops: vec![
                assertion(AssertOp::Exists, "{{nope}}"),
                assertion(AssertOp::Equals, "{{v}}"),
                assertion(AssertOp::Exists, "{{v}}"),
            ],
            ..Default::default()
        };
        let out = resolve_draft(draft, &ctx);
        let expected: Vec<&str> = out
            .draft
            .post_ops
            .iter()
            .map(|op| match &op.kind {
                PostOpKind::Assert { expected, .. } => expected.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(expected, ["{{nope}}", "V", "{{v}}"]);
        assert!(out.unresolved.is_empty(), "{:?}", out.unresolved);
    }

    /// 先展开 `{{}}` 再由 `build_url` 替换 `{id}`：两步合起来的最终 URL。
    #[test]
    fn variables_expand_before_path_params_are_substituted() {
        let globals = vars(&[("base", "https://api.example.com"), ("v", "42")]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let draft = RequestDraft {
            url: "{{base}}/users/{id}".into(),
            path_params: vec![KeyValue::new("id", "{{v}}")],
            ..Default::default()
        };
        let resolved = resolve_draft(draft, &ctx);
        assert!(resolved.unresolved.is_empty());
        let req = crate::http::prepare(&resolved.draft).unwrap();
        assert_eq!(req.url.path(), "/users/42");
        assert_eq!(req.url.as_str(), "https://api.example.com/users/42");
    }

    #[test]
    fn resolve_draft_expands_auth_fields_and_tracks_unresolved() {
        let globals = vars(&[("tok", "abc"), ("user", "cat"), ("k", "X-Key")]);
        let ctx = VarContext::new(&globals, &[], &[]);

        let bearer = resolve_draft(
            RequestDraft {
                auth: AuthConfig::Bearer {
                    token: "{{tok}}-{{missing}}".into(),
                },
                ..Default::default()
            },
            &ctx,
        );
        assert_eq!(
            bearer.draft.auth,
            AuthConfig::Bearer {
                token: "abc-{{missing}}".into(),
            }
        );
        assert_eq!(
            bearer.unresolved.into_iter().collect::<Vec<_>>(),
            vec!["missing"]
        );

        let basic = resolve_draft(
            RequestDraft {
                auth: AuthConfig::Basic {
                    username: "{{user}}".into(),
                    password: "{{tok}}".into(),
                },
                ..Default::default()
            },
            &ctx,
        );
        assert_eq!(
            basic.draft.auth,
            AuthConfig::Basic {
                username: "cat".into(),
                password: "abc".into(),
            }
        );
        assert!(basic.unresolved.is_empty());

        let apikey = resolve_draft(
            RequestDraft {
                auth: AuthConfig::ApiKey {
                    key: "{{k}}".into(),
                    value: "{{tok}}".into(),
                    location: crate::model::ApiKeyLocation::Header,
                },
                ..Default::default()
            },
            &ctx,
        );
        assert_eq!(
            apikey.draft.auth,
            AuthConfig::ApiKey {
                key: "X-Key".into(),
                value: "abc".into(),
                location: crate::model::ApiKeyLocation::Header,
            }
        );
        assert!(apikey.unresolved.is_empty());
    }

    #[test]
    fn valid_name_rules() {
        assert!(valid_name("a"));
        assert!(valid_name("$timestamp"));
        assert!(!valid_name(""));
        assert!(!valid_name("a{b"));
        assert!(!valid_name("a\nb"));
        assert!(!valid_name(&"x".repeat(MAX_NAME_LEN + 1)));
    }

    #[test]
    fn parse_dotenv_and_three_state_composition_enforce_allowed_hosts() {
        let parsed = parse_dotenv(
            "# comment\nexport API_KEY=\"sk-123\"\nPLAIN=hello # inline\nSINGLE='a=b'\n",
        );
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].key, "API_KEY");
        assert_eq!(parsed[0].value, "sk-123");
        assert!(parsed[0].secret);
        assert_eq!(parsed[1].value, "hello");
        assert_eq!(parsed[2].value, "a=b");

        let mut env = crate::model::Environment::new("prod");
        let env_id = env.id;
        let mut missing_var = Variable::new("NEEDS_LOCAL", "");
        missing_var.secret = true;
        env.variables
            .push(Variable::new("HOST", "https://prod.example.com"));
        env.variables.push(missing_var);
        let shared = crate::model::VariableSets {
            environments: vec![env],
            active_environment: Some(env_id),
            ..Default::default()
        };
        let mut overrides = crate::workspace::LocalVariableOverrides::default();
        overrides
            .environments
            .entry(env_id)
            .or_default()
            .insert("HOST".into(), "http://localhost:8080".into());
        let mut team = crate::crypto::vault::TeamSecrets::default();
        team.environments
            .entry(env_id)
            .or_default()
            .push(crate::crypto::vault::TeamSecretEntry {
                key: "TEAM_KEY".into(),
                value: "team-secret".into(),
                allowed_hosts: vec!["*.example.com".into()],
                conceal_in_ui: true,
                description: String::new(),
            });
        let local_secrets = crate::crypto::vault::LocalSecrets::default();

        let allowed = compose_effective_variables(
            &shared,
            &overrides,
            &local_secrets,
            &team,
            Some("https://api.example.com/v1"),
        );
        assert!(allowed.blocked_team_secrets.is_empty());
        assert_eq!(allowed.missing_secrets, vec!["NEEDS_LOCAL"]);
        let ctx = allowed.sets.context(&[]);
        assert_eq!(
            Resolver::new(&ctx).resolve("{{HOST}}"),
            "http://localhost:8080"
        );
        assert_eq!(Resolver::new(&ctx).resolve("{{TEAM_KEY}}"), "team-secret");

        let blocked = compose_effective_variables(
            &shared,
            &overrides,
            &local_secrets,
            &team,
            Some("https://httpbin.org/anything"),
        );
        assert_eq!(blocked.blocked_team_secrets, vec!["TEAM_KEY"]);

        // Templated URLs like `{{HOST}}/v1` resolve against unrestricted variables before host
        // checking (here HOST is overridden to localhost, which is not *.example.com).
        let blocked_templated = compose_effective_variables(
            &shared,
            &overrides,
            &local_secrets,
            &team,
            Some("{{HOST}}/v1"),
        );
        assert_eq!(blocked_templated.blocked_team_secrets, vec!["TEAM_KEY"]);

        // Without the localhost override, {{HOST}}/v1 resolves to https://prod.example.com/v1
        // which matches *.example.com and records secret_host_rules for downstream enforcement.
        let allowed_templated = compose_effective_variables(
            &shared,
            &crate::workspace::LocalVariableOverrides::default(),
            &local_secrets,
            &team,
            Some("{{HOST}}/v1"),
        );
        assert!(allowed_templated.blocked_team_secrets.is_empty());
        assert_eq!(
            allowed_templated
                .sets
                .secret_host_rules
                .environments
                .get(&env_id)
                .and_then(|m| m.get("TEAM_KEY"))
                .cloned(),
            Some(vec!["*.example.com".to_string()])
        );
    }

    #[test]
    fn jsonc_comments_do_not_report_unresolved_vars_and_still_expand_unquoted_vars() {
        let globals = vars(&[("count", "42"), ("name", "cat")]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let draft = RequestDraft {
            body: BodyKind::Raw {
                format: RawFormat::Json,
                text: "{\n  // \"old\": \"{{missing_in_comment}}\",\n  # hash {{another_missing}}\n  \"count\": {{count}},\n  \"name\": \"{{name}}\"\n}".into(),
            },
            ..Default::default()
        };
        let resolved = resolve_draft(draft, &ctx);
        assert!(resolved.unresolved.is_empty(), "{:?}", resolved.unresolved);
        let BodyKind::Raw { text, .. } = resolved.draft.body else {
            panic!("expected raw");
        };
        assert!(text.contains("\"count\": 42"));
        assert!(text.contains("\"name\": \"cat\""));
        assert!(text.contains("{{missing_in_comment}}"));

        // Non-JSON raw text still resolves everywhere and reports unresolved names.
        let plain = RequestDraft {
            body: BodyKind::Raw {
                format: RawFormat::Text,
                text: "// {{missing_in_text}}".into(),
            },
            ..Default::default()
        };
        let plain_resolved = resolve_draft(plain, &ctx);
        assert!(plain_resolved.unresolved.contains("missing_in_text"));
    }

    #[test]
    fn mcp_stdio_fields_resolve_variables() {
        let globals = vars(&[
            ("bin", "python3"),
            ("script", "/srv/mcp.py"),
            ("workdir", "/srv"),
            ("tok", "s3cr3t"),
        ]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let draft = RequestDraft {
            kind: RequestKind::Mcp,
            mcp: crate::model::McpSettings {
                transport: crate::mcp::McpTransport::Stdio,
                stdio: crate::model::McpStdioConfig {
                    command: "{{bin}}".into(),
                    args: vec!["{{script}}".into(), "--flag".into()],
                    cwd: "{{workdir}}".into(),
                    env: vec![
                        KeyValue::new("TOKEN", "{{tok}}"),
                        KeyValue {
                            key: "DISABLED".into(),
                            value: "{{missing_disabled}}".into(),
                            enabled: false,
                            description: String::new(),
                        },
                    ],
                    inherit_env: true,
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let resolved = resolve_draft(draft, &ctx);
        assert!(resolved.unresolved.is_empty(), "{:?}", resolved.unresolved);
        assert_eq!(resolved.draft.mcp.stdio.command, "python3");
        assert_eq!(resolved.draft.mcp.stdio.args, vec!["/srv/mcp.py", "--flag"]);
        assert_eq!(resolved.draft.mcp.stdio.cwd, "/srv");
        assert_eq!(resolved.draft.mcp.stdio.env[0].value, "s3cr3t");
        assert_eq!(
            resolved.draft.mcp.stdio.env[1].value,
            "{{missing_disabled}}"
        );
    }

    #[test]
    fn faker_dynamic_vars_and_autocomplete_metadata() {
        let ctx = VarContext::EMPTY;
        let mut r = Resolver::new(&ctx);

        // Verify every documented dynamic variable resolves cleanly without being unresolved.
        assert!(builtin_dynamic_vars().len() >= 19);
        assert_eq!(builtin_pipes().len(), 9);
        for doc in builtin_dynamic_vars() {
            assert!(doc.name.starts_with('$'));
            assert!(!doc.summary.is_empty());
            let token = format!("{{{{{}}}}}", doc.name);
            let val = r.resolve(&token).into_owned();
            assert_ne!(val, token, "dynamic var {} did not resolve", doc.name);
            assert!(!val.is_empty(), "dynamic var {} was empty", doc.name);
        }
        assert!(r.finish().is_empty());

        // Validate formats of all 14 new dynamic variables.
        let mut r = Resolver::new(&ctx);
        let ts_s: u64 = r.resolve("{{$timestamp}}").parse().unwrap();
        let ts_ms: u128 = r.resolve("{{$timestampMs}}").parse().unwrap();
        assert_eq!(ts_ms / 1000, u128::from(ts_s));

        let v7 = r.resolve("{{$uuidv7}}").into_owned();
        let parsed_v7 = uuid::Uuid::parse_str(&v7).unwrap();
        assert_eq!(parsed_v7.get_version_num(), 7);
        assert_eq!(parsed_v7.get_variant(), uuid::Variant::RFC4122);

        let email = r.resolve("{{$randomEmail}}").into_owned();
        let (local, domain) = email.split_once('@').expect("email must contain @");
        assert!(!local.is_empty() && domain.contains('.'));

        let full = r.resolve("{{$randomFullName}}").into_owned();
        assert_eq!(full.split_whitespace().count(), 2);

        let first = r.resolve("{{$randomFirstName}}").into_owned();
        assert!(FIRST_NAMES.contains(&first.as_str()));

        let last = r.resolve("{{$randomLastName}}").into_owned();
        assert!(LAST_NAMES.contains(&last.as_str()));

        let phone = r.resolve("{{$randomPhone}}").into_owned();
        assert!(phone.starts_with("+1-") && phone.len() == 15, "{phone}");

        let ipv4 = r.resolve("{{$randomIP}}").into_owned();
        assert!(ipv4.parse::<std::net::Ipv4Addr>().is_ok(), "{ipv4}");

        let ipv6 = r.resolve("{{$randomIPv6}}").into_owned();
        assert!(ipv6.parse::<std::net::Ipv6Addr>().is_ok(), "{ipv6}");

        let alnum = r.resolve("{{$randomAlphaNumeric}}").into_owned();
        assert_eq!(alnum.len(), 1);
        assert!(alnum.chars().all(|c| c.is_ascii_alphanumeric()));

        let color = r.resolve("{{$randomHexColor}}").into_owned();
        assert_eq!(color.len(), 7);
        assert!(color.starts_with('#'));
        assert!(color[1..].chars().all(|c| c.is_ascii_hexdigit()));

        let dom = r.resolve("{{$randomDomainName}}").into_owned();
        assert!(dom.contains('.') && dom == dom.to_lowercase(), "{dom}");

        let lorem = r.resolve("{{$randomLoremSentence}}").into_owned();
        assert!(lorem.ends_with('.') && lorem.split_whitespace().count() >= 6);
        assert!(lorem.chars().next().unwrap().is_ascii_uppercase());

        let boolean = r.resolve("{{$randomBoolean}}").into_owned();
        assert!(boolean == "true" || boolean == "false");
        assert!(r.finish().is_empty());
    }

    #[test]
    fn inline_pipe_transforms_and_chaining() {
        let globals = vars(&[
            ("creds", "{{user}}:{{pass}}"),
            ("user", "alice"),
            ("pass", "s3cr3t"),
            ("padded", "  Hello World/a+b  "),
            ("encoded", "hello%20world%2Fa%2Bb"),
            ("bin_text", "subjects?_d=1"),
        ]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let mut r = Resolver::new(&ctx);

        // Standard base64 on nested variable expansion
        assert_eq!(r.resolve("{{ creds | base64 }}"), "YWxpY2U6czNjcjN0");
        // URL-safe base64 without padding (contains `_` / `-` instead of `/` / `+`, no `=`)
        assert_eq!(
            r.resolve("{{ bin_text | base64url }}"),
            "c3ViamVjdHM_X2Q9MQ"
        );
        // Multi-pipe chaining: trim -> lower -> urlencode -> urldecode
        assert_eq!(
            r.resolve("{{ padded | trim | lower | urlencode }}"),
            "hello%20world%2Fa%2Bb"
        );
        assert_eq!(r.resolve("{{ encoded | urldecode }}"), "hello world/a+b");
        assert_eq!(r.resolve("{{ padded | trim | upper }}"), "HELLO WORLD/A+B");
        // Cryptographic hashes (SHA-256 and MD5 of "alice")
        assert_eq!(
            r.resolve("{{ user | sha256 }}"),
            "2bd806c97f0e00af1a1fc3328fa763a9269723c8db8fac4f93af71db186d6e90"
        );
        assert_eq!(
            r.resolve("{{ user | md5 }}"),
            "6384e2b2184bcbf58eccf10ca7a6563c"
        );
        // Pipes on dynamic variables
        let upper_uuid = r.resolve("{{$randomUUID | upper}}").into_owned();
        assert_eq!(upper_uuid, upper_uuid.to_uppercase());
        assert_eq!(upper_uuid.len(), 36);
        assert!(r.finish().is_empty());

        // Missing variable with pipe records the variable name as unresolved
        let mut r = Resolver::new(&ctx);
        assert_eq!(
            r.resolve("{{ missing | base64 }}"),
            "{{ missing | base64 }}"
        );
        assert!(r.finish().contains("missing"));

        // Unknown pipe leaves token verbatim and records full expression as unresolved
        let mut r = Resolver::new(&ctx);
        assert_eq!(r.resolve("{{ user | rot13 }}"), "{{ user | rot13 }}");
        assert!(r.finish().contains("user | rot13"));

        // Empty pipe segment is malformed syntax (left verbatim, not added to unresolved)
        let mut r = Resolver::new(&ctx);
        assert_eq!(r.resolve("{{ user | }}"), "{{ user | }}");
        assert!(r.finish().is_empty());
    }

    #[test]
    fn op_secret_reference_disabled_by_default_never_spawns() {
        let ctx = VarContext::EMPTY;
        let mut r = Resolver::new(&ctx);
        assert_eq!(
            r.resolve("{{$op.Engineering/API/token}}"),
            "{{$op.Engineering/API/token}}"
        );
        assert!(r.finish().contains("$op.Engineering/API/token"));
    }

    #[cfg(unix)]
    #[test]
    fn op_secret_reference_enabled_invokes_cli_caches_and_enforces_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let count_file = dir.path().join("invocations.txt");
        let mock_op = dir.path().join("mock-op");
        let script = format!(
            "#!/bin/sh\necho x >> \"{}\"\nif [ \"$1\" = \"read\" ] && [ \"$2\" = \"op://Vault/Item/secret\" ]; then\n  printf 's3cr3t-{{{{raw}}}}\\n'\n  exit 0\nfi\nif [ \"$1\" = \"read\" ] && [ \"$2\" = \"op://Vault/Slow/secret\" ]; then\n  sleep 5\n  printf 'too-late\\n'\n  exit 0\nfi\nexit 1\n",
            count_file.display()
        );
        std::fs::write(&mock_op, script).unwrap();
        let mut perms = std::fs::metadata(&mock_op).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_op, perms).unwrap();

        let cache = OpSecretCache::new();
        let config = ResolverConfig {
            allow_external_secret_providers: true,
            op_cli_binary: Some(mock_op.clone()),
            op_timeout: Some(Duration::from_secs(2)),
            op_cache: Some(cache.clone()),
            response_values: HashMap::new(),
        };
        let globals = vars(&[("raw", "MUST_NOT_EXPAND")]);
        let ctx = VarContext::new(&globals, &[], &[]);

        // First call invokes mock CLI; literal `{{raw}}` inside secret is NOT template-expanded!
        let mut r1 = Resolver::with_config(&ctx, config.clone());
        assert_eq!(r1.resolve("{{$op.Vault/Item/secret}}"), "s3cr3t-{{raw}}");
        assert!(r1.finish().is_empty());

        // Second resolver with same session cache hits cache (zero extra subprocesses) + supports pipe.
        let mut r2 = Resolver::with_config(&ctx, config.clone());
        assert_eq!(
            r2.resolve("{{$op.Vault/Item/secret | upper}}"),
            "S3CR3T-{{RAW}}"
        );
        assert!(r2.finish().is_empty());
        let invocations = std::fs::read_to_string(&count_file).unwrap();
        assert_eq!(invocations.lines().count(), 1, "expected session cache hit");

        // Non-zero exit leaves token unresolved.
        let mut r3 = Resolver::with_config(&ctx, config.clone());
        assert_eq!(
            r3.resolve("{{$op.Vault/Missing/field}}"),
            "{{$op.Vault/Missing/field}}"
        );
        assert!(r3.finish().contains("$op.Vault/Missing/field"));

        // Timeout kills slow CLI and marks token unresolved.
        let slow_config = ResolverConfig {
            op_timeout: Some(Duration::from_millis(400)),
            ..config
        };
        let mut r4 = Resolver::with_config(&ctx, slow_config);
        assert_eq!(
            r4.resolve("{{$op.Vault/Slow/secret}}"),
            "{{$op.Vault/Slow/secret}}"
        );
        assert!(r4.finish().contains("$op.Vault/Slow/secret"));
    }

    #[test]
    fn response_ref_parsing_extraction_and_pipes() {
        assert_eq!(
            parse_response_ref("$response.Login.body.$.data.token"),
            Some(ResponseRef {
                raw_expr: "$response.Login.body.$.data.token",
                target: "Login",
                selector: ResponseSelector::Body("$.data.token"),
            })
        );
        assert_eq!(
            parse_response_ref("$response.Auth v1.0.header.X-Session"),
            Some(ResponseRef {
                raw_expr: "$response.Auth v1.0.header.X-Session",
                target: "Auth v1.0",
                selector: ResponseSelector::Header("X-Session"),
            })
        );
        assert_eq!(
            parse_response_ref("$response.Create User.status"),
            Some(ResponseRef {
                raw_expr: "$response.Create User.status",
                target: "Create User",
                selector: ResponseSelector::Status,
            })
        );
        assert_eq!(parse_response_ref("$response..status"), None);
        assert_eq!(parse_response_ref("$response.Login.unknown"), None);

        let cached = CachedResponse {
            status: 201,
            headers: vec![("X-Request-Id".into(), "req-99".into())],
            body: Bytes::from_static(br#"{"data":{"token":"tok-{{raw}}","id":42}}"#),
        };
        assert_eq!(
            cached
                .extract(&ResponseSelector::Body("$.data.token"))
                .as_deref(),
            Some("tok-{{raw}}")
        );
        assert_eq!(
            cached
                .extract(&ResponseSelector::Body("data.id"))
                .as_deref(),
            Some("42")
        );
        assert_eq!(
            cached
                .extract(&ResponseSelector::Header("x-request-id"))
                .as_deref(),
            Some("req-99")
        );
        assert_eq!(
            cached.extract(&ResponseSelector::Status).as_deref(),
            Some("201")
        );

        let login_req = SavedRequest::new("Login", RequestDraft::default());
        let cache = ResponseCache::new();
        cache.insert(login_req.id, None, cached);

        let globals = vars(&[("raw", "SHOULD_NOT_EXPAND")]);
        let ctx = VarContext::new(&globals, &[], &[]);
        let draft = RequestDraft {
            url: "https://api.example/me?s={{$response.Login.status}}".into(),
            headers: vec![
                KeyValue::new(
                    "Authorization",
                    "Bearer {{$response.Login.body.$.data.token}}",
                ),
                KeyValue::new("X-B64", "{{$response.Login.header.x-request-id | base64}}"),
            ],
            ..Default::default()
        };
        let values = resolve_cached_responses(&draft, &[login_req], &cache, None, Some(&ctx));
        let resolved = resolve_draft_with_config(
            draft,
            &ctx,
            ResolverConfig::default().with_response_values(values),
        );
        assert!(resolved.unresolved.is_empty(), "{:?}", resolved.unresolved);
        assert_eq!(resolved.draft.url, "https://api.example/me?s=201");
        assert_eq!(resolved.draft.headers[0].value, "Bearer tok-{{raw}}");
        assert_eq!(resolved.draft.headers[1].value, "cmVxLTk5");
    }

    #[test]
    fn compose_effective_variables_respects_environment_inheritance_for_missing_secrets() {
        let mut parent = crate::model::Environment::new("Base");
        let mut parent_secret = Variable::new("PARENT_KEY", "");
        parent_secret.secret = true;
        let mut overridden_secret = Variable::new("SHARED_KEY", "");
        overridden_secret.secret = true;
        parent.variables = vec![parent_secret, overridden_secret];

        let mut child = crate::model::Environment::new("Dev");
        child.parent_id = Some(parent.id);
        let mut child_override = Variable::new("SHARED_KEY", "dev-value");
        child_override.secret = true;
        child.variables = vec![child_override];

        let shared = crate::model::VariableSets {
            environments: vec![parent, child.clone()],
            active_environment: Some(child.id),
            ..Default::default()
        };
        let eff = compose_effective_variables(
            &shared,
            &crate::workspace::LocalVariableOverrides::default(),
            &crate::crypto::vault::LocalSecrets::default(),
            &crate::crypto::vault::TeamSecrets::default(),
            None,
        );
        // PARENT_KEY is still missing (inherited from parent), while SHARED_KEY is satisfied by child.
        assert_eq!(eff.missing_secrets, vec!["PARENT_KEY"]);
    }

    #[test]
    fn jwt_oauth2_and_unix_socket_fields_resolve_variables() {
        let globals = vars(&[
            ("sec", "my-secret"),
            ("sub", "u-1"),
            ("pref", "JWT"),
            ("sock", "/tmp/api.sock"),
            ("user", "alice"),
            ("pass", "pw"),
            ("dev_url", "https://auth.test/device"),
            ("aud", "https://api.test"),
        ]);
        let ctx = VarContext::new(&globals, &[], &[]);

        let jwt_draft = RequestDraft {
            url: "https://api.test/v1".into(),
            auth: AuthConfig::JwtBearer {
                algorithm: crate::model::JwtAlgorithm::Hs256,
                secret: "{{sec}}".into(),
                secret_base64: false,
                payload: r#"{"sub":"{{sub}}"}"#.into(),
                header_prefix: "{{pref}}".into(),
            },
            options: crate::model::RequestOptions {
                unix_socket: "{{sock}}".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let resolved = resolve_draft(jwt_draft, &ctx);
        assert!(resolved.unresolved.is_empty());
        assert_eq!(resolved.draft.options.unix_socket, "/tmp/api.sock");
        assert_eq!(
            resolved.draft.auth,
            AuthConfig::JwtBearer {
                algorithm: crate::model::JwtAlgorithm::Hs256,
                secret: "my-secret".into(),
                secret_base64: false,
                payload: r#"{"sub":"u-1"}"#.into(),
                header_prefix: "JWT".into(),
            }
        );

        let oauth_draft = RequestDraft {
            url: "https://api.test/v1".into(),
            auth: AuthConfig::OAuth2 {
                grant: crate::model::OAuth2Grant::DeviceCode,
                token_url: "https://auth.test/token".into(),
                auth_url: String::new(),
                client_id: "cid".into(),
                client_secret: String::new(),
                scope: String::new(),
                redirect_port: 0,
                username: "{{user}}".into(),
                password: "{{pass}}".into(),
                device_auth_url: "{{dev_url}}".into(),
                audience: "{{aud}}".into(),
                client_auth_in_body: true,
                use_id_token: true,
            },
            ..Default::default()
        };
        let resolved_oauth = resolve_draft(oauth_draft, &ctx);
        assert!(resolved_oauth.unresolved.is_empty());
        let AuthConfig::OAuth2 {
            username,
            password,
            device_auth_url,
            audience,
            ..
        } = resolved_oauth.draft.auth
        else {
            panic!("expected AuthConfig::OAuth2 variant");
        };
        assert_eq!(username, "alice");
        assert_eq!(password, "pw");
        assert_eq!(device_auth_url, "https://auth.test/device");
        assert_eq!(audience, "https://api.test");
    }
}
