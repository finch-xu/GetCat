//! HTTP Digest 鉴权（RFC 7616，兼容 RFC 2617 / 2069）。
//!
//! 流程在 [`crate::http::execute`]：第一次不带 Authorization 发出，收到 401 且带 Digest
//! challenge 时用这里算出的头重发**一次**。支持 MD5、MD5-sess、SHA-256、SHA-256-sess，
//! qop 只支持 `auth`（`auth-int` 需要对请求体求哈希，文件 / multipart 请求体做不到不重读）；
//! 服务端只给 `auth-int` 时不重试，用户看到的就是原始的 401。

use md5::Md5;
use sha2::{Digest as _, Sha256};

/// 一个 Digest challenge 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Challenge {
    pub realm: String,
    pub nonce: String,
    pub opaque: Option<String>,
    pub algorithm: Algorithm,
    /// 服务端提供的 qop 选项里有没有 `auth`；None 表示没有 qop 参数（RFC 2069 旧式）。
    pub qop: Option<Vec<String>>,
    pub userhash: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Algorithm {
    #[default]
    Md5,
    Md5Sess,
    Sha256,
    Sha256Sess,
}

impl Algorithm {
    fn parse(s: &str) -> Option<Algorithm> {
        match s.to_ascii_uppercase().as_str() {
            "MD5" => Some(Algorithm::Md5),
            "MD5-SESS" => Some(Algorithm::Md5Sess),
            "SHA-256" => Some(Algorithm::Sha256),
            "SHA-256-SESS" => Some(Algorithm::Sha256Sess),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Algorithm::Md5 => "MD5",
            Algorithm::Md5Sess => "MD5-sess",
            Algorithm::Sha256 => "SHA-256",
            Algorithm::Sha256Sess => "SHA-256-sess",
        }
    }

    fn is_sess(self) -> bool {
        matches!(self, Algorithm::Md5Sess | Algorithm::Sha256Sess)
    }

    fn strength(self) -> u8 {
        match self {
            Algorithm::Md5 | Algorithm::Md5Sess => 0,
            Algorithm::Sha256 | Algorithm::Sha256Sess => 1,
        }
    }

    fn hash(self, data: &str) -> String {
        match self {
            Algorithm::Md5 | Algorithm::Md5Sess => hex(&Md5::digest(data.as_bytes())),
            Algorithm::Sha256 | Algorithm::Sha256Sess => hex(&Sha256::digest(data.as_bytes())),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Challenge {
    /// 能否用 `qop=auth` 或旧式（无 qop）应答。
    fn usable_qop(&self) -> Option<Option<&'static str>> {
        match &self.qop {
            None => Some(None),
            Some(options) if options.iter().any(|q| q.eq_ignore_ascii_case("auth")) => {
                Some(Some("auth"))
            }
            Some(_) => None,
        }
    }
}

/// 从全部 `WWW-Authenticate` 头里挑出最合适的 Digest challenge：算法认识、qop 可用，
/// 多个时优先 SHA-256。一个头里可能逗号拼了多个 scheme，这里按 scheme 名切开。
pub fn pick_challenge<'a>(headers: impl IntoIterator<Item = &'a str>) -> Option<Challenge> {
    headers
        .into_iter()
        .flat_map(split_schemes)
        .filter_map(|(scheme, params)| {
            scheme
                .eq_ignore_ascii_case("digest")
                .then(|| parse_params(params))
                .flatten()
        })
        .filter(|c| c.usable_qop().is_some())
        .max_by_key(|c| c.algorithm.strength())
}

/// 把一个头值按 auth-scheme 切开：scheme 是一个后面跟空格、且不在引号里、不含 `=` 的 token。
fn split_schemes(value: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let bytes = value.as_bytes();
    let mut starts = Vec::new();
    let mut in_quotes = false;
    let mut token_start = Some(0usize);
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if in_quotes {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_quotes = false;
            }
        } else if c == b'"' {
            in_quotes = true;
            token_start = None;
        } else if c == b',' {
            token_start = Some(i + 1);
        } else if c == b' ' {
            if let Some(start) = token_start {
                let token = value[start..i].trim();
                if !token.is_empty() && !token.contains('=') {
                    starts.push((
                        start + (value[start..i].len() - value[start..i].trim_start().len()),
                        i,
                    ));
                }
                if !token.is_empty() {
                    token_start = None;
                }
            }
        } else if c == b'=' {
            token_start = None;
        }
        i += 1;
    }
    for (ix, &(start, end)) in starts.iter().enumerate() {
        let next = starts.get(ix + 1).map(|&(s, _)| s).unwrap_or(value.len());
        let params = value[end..next].trim().trim_end_matches(',').trim();
        out.push((value[start..end].trim(), params));
    }
    out
}

/// 解析 `k=v, k="v"` 参数表。缺 realm / nonce 的不算有效 challenge。
fn parse_params(params: &str) -> Option<Challenge> {
    let mut c = Challenge::default();
    let mut realm = None;
    let mut nonce = None;
    let mut rest = params;
    loop {
        rest = rest.trim_start_matches([' ', ',', '\t']);
        if rest.is_empty() {
            break;
        }
        let eq = rest.find('=')?;
        let key = rest[..eq].trim().to_ascii_lowercase();
        rest = &rest[eq + 1..];
        let value;
        if let Some(stripped) = rest.strip_prefix('"') {
            let mut v = String::new();
            let mut chars = stripped.char_indices();
            let mut end = None;
            while let Some((i, ch)) = chars.next() {
                match ch {
                    '\\' => {
                        if let Some((_, escaped)) = chars.next() {
                            v.push(escaped);
                        }
                    }
                    '"' => {
                        end = Some(i + 1);
                        break;
                    }
                    other => v.push(other),
                }
            }
            rest = &stripped[end?..];
            value = v;
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].trim().to_string();
            rest = &rest[end..];
        }
        match key.as_str() {
            "realm" => realm = Some(value),
            "nonce" => nonce = Some(value),
            "opaque" => c.opaque = Some(value),
            "algorithm" => c.algorithm = Algorithm::parse(&value)?,
            "qop" => {
                c.qop = Some(
                    value
                        .split(',')
                        .map(|q| q.trim().to_string())
                        .filter(|q| !q.is_empty())
                        .collect(),
                )
            }
            "userhash" => c.userhash = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    c.realm = realm?;
    c.nonce = nonce?;
    Some(c)
}

/// 算出 Authorization 头的值。`uri` 是请求目标（路径 + 查询），`cnonce` 由调用方给（测试要固定）。
pub fn authorization(
    challenge: &Challenge,
    username: &str,
    password: &str,
    method: &str,
    uri: &str,
    cnonce: &str,
) -> Option<String> {
    let qop = challenge.usable_qop()?;
    let alg = challenge.algorithm;
    let nc = "00000001";
    let mut ha1 = alg.hash(&format!("{username}:{}:{password}", challenge.realm));
    if alg.is_sess() {
        ha1 = alg.hash(&format!("{ha1}:{}:{cnonce}", challenge.nonce));
    }
    let ha2 = alg.hash(&format!("{method}:{uri}"));
    let response = match qop {
        Some(qop) => alg.hash(&format!(
            "{ha1}:{}:{nc}:{cnonce}:{qop}:{ha2}",
            challenge.nonce
        )),
        None => alg.hash(&format!("{ha1}:{}:{ha2}", challenge.nonce)),
    };
    let shown_user = if challenge.userhash {
        alg.hash(&format!("{username}:{}", challenge.realm))
    } else {
        username.to_string()
    };
    let mut header = format!(
        "Digest username=\"{}\", realm=\"{}\", uri=\"{}\", algorithm={}, nonce=\"{}\"",
        quote(&shown_user),
        quote(&challenge.realm),
        quote(uri),
        alg.name(),
        quote(&challenge.nonce),
    );
    if let Some(qop) = qop {
        header.push_str(&format!(
            ", nc={nc}, cnonce=\"{}\", qop={qop}",
            quote(cnonce)
        ));
    }
    header.push_str(&format!(", response=\"{response}\""));
    if let Some(opaque) = &challenge.opaque {
        header.push_str(&format!(", opaque=\"{}\"", quote(opaque)));
    }
    if challenge.userhash {
        header.push_str(", userhash=true");
    }
    Some(header)
}

fn quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 随机 cnonce：32 位十六进制。
pub fn new_cnonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response_of(header: &str) -> &str {
        let start = header.find("response=\"").unwrap() + "response=\"".len();
        &header[start..start + header[start..].find('"').unwrap()]
    }

    /// RFC 7616 §3.9.1 的示例（MD5 与 SHA-256 两个 challenge 同时给出）。
    const RFC7616: &str = r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=SHA-256, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#;
    const RFC7616_MD5: &str = r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=MD5, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#;
    const CNONCE: &str = "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ";

    #[test]
    fn rfc7616_sha256_vector() {
        let c = pick_challenge([RFC7616_MD5, RFC7616]).unwrap();
        assert_eq!(
            c.algorithm,
            Algorithm::Sha256,
            "多个 challenge 时优先 SHA-256"
        );
        let h = authorization(
            &c,
            "Mufasa",
            "Circle of Life",
            "GET",
            "/dir/index.html",
            CNONCE,
        )
        .unwrap();
        assert_eq!(
            response_of(&h),
            "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1"
        );
        assert!(h.contains("opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\""));
        assert!(h.contains("qop=auth,") && h.contains("nc=00000001"));
    }

    #[test]
    fn rfc7616_md5_vector() {
        let c = pick_challenge([RFC7616_MD5]).unwrap();
        let h = authorization(
            &c,
            "Mufasa",
            "Circle of Life",
            "GET",
            "/dir/index.html",
            CNONCE,
        )
        .unwrap();
        assert_eq!(response_of(&h), "8ca523f5e9506fed4657c9700eebdbec");
    }

    /// RFC 2617 §3.5 的经典示例。
    #[test]
    fn rfc2617_vector() {
        let c = pick_challenge([
            r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#,
        ])
        .unwrap();
        let h = authorization(
            &c,
            "Mufasa",
            "Circle Of Life",
            "GET",
            "/dir/index.html",
            "0a4f113b",
        )
        .unwrap();
        assert_eq!(response_of(&h), "6629fae49393a05397450978507c4ef1");
    }

    #[test]
    fn multiple_schemes_in_one_header_and_unsupported_qop() {
        let c = pick_challenge([r#"Basic realm="x", Digest realm="r", nonce="n", qop="auth""#])
            .unwrap();
        assert_eq!((c.realm.as_str(), c.nonce.as_str()), ("r", "n"));
        assert!(pick_challenge([r#"Digest realm="r", nonce="n", qop="auth-int""#]).is_none());
        assert!(pick_challenge([r#"Basic realm="r""#]).is_none());
        assert!(
            pick_challenge([r#"Digest realm="r""#]).is_none(),
            "缺 nonce"
        );
        assert!(
            pick_challenge([r#"Digest realm="r", nonce="n", algorithm=SHA-512-256"#]).is_none()
        );
    }

    #[test]
    fn legacy_challenge_without_qop() {
        let c = pick_challenge([r#"Digest realm="r", nonce="n""#]).unwrap();
        let h = authorization(&c, "u", "p", "GET", "/", "c").unwrap();
        assert!(!h.contains("qop="), "{h}");
        let ha1 = Algorithm::Md5.hash("u:r:p");
        let ha2 = Algorithm::Md5.hash("GET:/");
        assert_eq!(
            response_of(&h),
            Algorithm::Md5.hash(&format!("{ha1}:n:{ha2}"))
        );
    }
}
