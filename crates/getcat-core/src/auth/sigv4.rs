//! AWS Signature Version 4。
//!
//! 签名在 [`crate::http::execute`] 里、请求即将发出前计算，覆盖：`host`、全部 `x-amz-*`、
//! `content-type` 以及用户在 Headers 里写的所有头。客户端级默认头（User-Agent、Accept、
//! Accept-Encoding、Connection）不签：它们由 reqwest 在发送时补，代理也可能改写，
//! AWS 只要求签 host 与 x-amz-*，少签不会导致校验失败，多签被改写反而会。
//!
//! 请求体哈希：内存 body 直接算；文件 body 读一遍算；multipart 的 boundary 要到 reqwest
//! 构建时才生成，只能用 `UNSIGNED-PAYLOAD`（S3 接受，其他服务会拒绝——界面上不会特意拦）。

use percent_encoding::percent_decode_str;
use sha2::{Digest as _, Sha256};
use url::Url;

/// 签名所需的配置（已展开变量）。
#[derive(Clone, PartialEq, Eq)]
pub struct SigV4Config {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: String,
    pub region: String,
    pub service: String,
}

impl std::fmt::Debug for SigV4Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigV4Config")
            .field("access_key", &self.access_key)
            .field("region", &self.region)
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

pub fn sha256_hex(data: &[u8]) -> String {
    crate::encode_hex(&Sha256::digest(data))
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(data);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner);
    outer.finalize().into()
}

/// RFC 3986 unreserved 之外的字节一律 `%XX`（大写）。
fn aws_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn canonical_uri(url: &Url, service: &str) -> String {
    let path = url.path();
    if path.is_empty() {
        return "/".to_string();
    }
    // S3 只编码一次；其他服务对已编码的路径再编码一次（AWS 文档的约定）
    let s3 = service.eq_ignore_ascii_case("s3");
    path.split('/')
        .map(|seg| {
            let decoded: Vec<u8> = percent_decode_str(seg).collect();
            let once = aws_encode(&decoded);
            if s3 {
                once
            } else {
                aws_encode(once.as_bytes())
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// 查询串拆成 AWS 编码后的键值对（保持原顺序）。原始 `+` 按表单编码视为空格——参数表
/// 经 form_urlencoded 构建 URL 时空格就写成 `+`，字面的 `+` 则是 `%2B`。
fn encoded_pairs(url: &Url) -> Vec<(String, String)> {
    let Some(query) = url.query() else {
        return Vec::new();
    };
    let encode = |s: &str| {
        let spaced = s.replace('+', " ");
        let raw: Vec<u8> = percent_decode_str(&spaced).collect();
        aws_encode(&raw)
    };
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (encode(k), encode(v))
        })
        .collect()
}

fn canonical_query(url: &Url) -> String {
    let mut pairs = encoded_pairs(url);
    pairs.sort();
    join_pairs(pairs)
}

fn join_pairs(pairs: Vec<(String, String)>) -> String {
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// 把要发出去的查询串改写成签名时用的编码形式：服务端按收到的字节重算规范请求，
/// `+` / `!` 之类各家解码习惯不一，发出去的和签的逐字一致才不会对不上。
pub fn normalize_query(url: &mut Url) {
    if url.query().is_none() {
        return;
    }
    let query = join_pairs(encoded_pairs(url));
    url.set_query(Some(&query));
}

/// URL 的 Host 头值（非默认端口带端口）。
pub fn host_header(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

/// Structured breakdown of a SigV4 signing computation for debugging UIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigV4Breakdown {
    pub canonical_request: String,
    pub string_to_sign: String,
    pub credential_scope: String,
    pub signed_headers: String,
    pub payload_hash: String,
    pub authorization: String,
    pub amz_date: String,
}

/// Computes the SigV4 `Authorization` header and returns the full breakdown.
/// `headers` contains every header to sign (including `host` and `x-amz-date`);
/// `amz_date` has the form `20150830T123600Z`.
pub fn authorization_with_breakdown(
    config: &SigV4Config,
    method: &str,
    url: &Url,
    headers: &[(String, String)],
    payload_hash: &str,
    amz_date: &str,
) -> SigV4Breakdown {
    let mut canon: Vec<(String, String)> = Vec::new();
    for (k, v) in headers {
        let name = k.trim().to_ascii_lowercase();
        let value = v.split_whitespace().collect::<Vec<_>>().join(" ");
        match canon.iter_mut().find(|(n, _)| *n == name) {
            Some((_, existing)) => {
                existing.push(',');
                existing.push_str(&value);
            }
            None => canon.push((name, value)),
        }
    }
    canon.sort_by(|a, b| a.0.cmp(&b.0));
    let canonical_headers: String = canon.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_headers = canon
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{method}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        canonical_uri(url, &config.service),
        canonical_query(url),
    );
    let date = &amz_date[..8.min(amz_date.len())];
    let scope = format!("{date}/{}/{}/aws4_request", config.region, config.service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let k_date = hmac(
        format!("AWS4{}", config.secret_key).as_bytes(),
        date.as_bytes(),
    );
    let k_region = hmac(&k_date, config.region.as_bytes());
    let k_service = hmac(&k_region, config.service.as_bytes());
    let k_signing = hmac(&k_service, b"aws4_request");
    let signature = crate::encode_hex(&hmac(&k_signing, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        config.access_key
    );
    SigV4Breakdown {
        canonical_request,
        string_to_sign,
        credential_scope: scope,
        signed_headers,
        payload_hash: payload_hash.to_string(),
        authorization,
        amz_date: amz_date.to_string(),
    }
}

/// 计算 Authorization 头。`headers` 是要签的全部头（含 host 与 x-amz-date）；
/// `amz_date` 形如 `20150830T123600Z`。
pub fn authorization(
    config: &SigV4Config,
    method: &str,
    url: &Url,
    headers: &[(String, String)],
    payload_hash: &str,
    amz_date: &str,
) -> String {
    authorization_with_breakdown(config, method, url, headers, payload_hash, amz_date).authorization
}

/// 当前 UTC 时间的 `x-amz-date`。
pub fn amz_date_now() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

/// Signs `headers` in place with SigV4 and returns the structured breakdown for debugging.
pub fn sign_headers_with_breakdown(
    config: &SigV4Config,
    method: &str,
    url: &Url,
    headers: &mut Vec<(String, String)>,
    payload_hash: &str,
    amz_date: &str,
) -> SigV4Breakdown {
    let has = |headers: &[(String, String)], name: &str| {
        headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    };
    if !has(headers, "x-amz-date") {
        headers.push(("x-amz-date".into(), amz_date.into()));
    }
    if !has(headers, "x-amz-content-sha256") {
        headers.push(("x-amz-content-sha256".into(), payload_hash.into()));
    }
    if !config.session_token.is_empty() && !has(headers, "x-amz-security-token") {
        headers.push(("x-amz-security-token".into(), config.session_token.clone()));
    }
    // 用户自己写了 x-amz-date / x-amz-content-sha256（如 UNSIGNED-PAYLOAD）时，签的必须是
    // 实际发出去的那个值
    let value_of = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_string())
    };
    let amz_date = value_of("x-amz-date").unwrap_or_else(|| amz_date.to_string());
    let payload_hash = value_of("x-amz-content-sha256").unwrap_or_else(|| payload_hash.to_string());
    // reqwest 自己写 Host；签名里的 host 必须和它一致
    let mut signed: Vec<(String, String)> = headers
        .iter()
        .filter(|(k, _)| !is_unsigned(k))
        .cloned()
        .collect();
    signed.push(("host".into(), host_header(url)));
    let breakdown =
        authorization_with_breakdown(config, method, url, &signed, &payload_hash, &amz_date);
    headers.push(("Authorization".into(), breakdown.authorization.clone()));
    breakdown
}

/// 给请求补上签名相关的头（就地追加）：x-amz-date、x-amz-content-sha256、
/// x-amz-security-token（有会话令牌时）、Authorization。用户手写了同名的 x-amz 头时以手写为准。
pub fn sign_headers(
    config: &SigV4Config,
    method: &str,
    url: &Url,
    headers: &mut Vec<(String, String)>,
    payload_hash: &str,
    amz_date: &str,
) {
    let _ = sign_headers_with_breakdown(config, method, url, headers, payload_hash, amz_date);
}

/// Builds a SigV4 query-string presigned URL using `UNSIGNED-PAYLOAD`.
/// Existing query parameters are preserved and merged into the canonical query string.
pub fn presign_url(
    config: &SigV4Config,
    method: &str,
    url: &Url,
    expires_secs: u64,
    amz_date: &str,
) -> Url {
    let mut out = url.clone();
    let date = &amz_date[..8.min(amz_date.len())];
    let scope = format!("{date}/{}/{}/aws4_request", config.region, config.service);
    let credential = format!("{}/{scope}", config.access_key);

    let mut pairs = encoded_pairs(&out);
    pairs.retain(|(k, _)| {
        !matches!(
            k.as_str(),
            "X-Amz-Algorithm"
                | "X-Amz-Credential"
                | "X-Amz-Date"
                | "X-Amz-Expires"
                | "X-Amz-SignedHeaders"
                | "X-Amz-Security-Token"
                | "X-Amz-Signature"
        )
    });
    pairs.push(("X-Amz-Algorithm".into(), "AWS4-HMAC-SHA256".into()));
    pairs.push(("X-Amz-Credential".into(), aws_encode(credential.as_bytes())));
    pairs.push(("X-Amz-Date".into(), aws_encode(amz_date.as_bytes())));
    pairs.push(("X-Amz-Expires".into(), expires_secs.to_string()));
    pairs.push(("X-Amz-SignedHeaders".into(), "host".into()));
    if !config.session_token.is_empty() {
        pairs.push((
            "X-Amz-Security-Token".into(),
            aws_encode(config.session_token.as_bytes()),
        ));
    }
    pairs.sort();
    let canonical_query = join_pairs(pairs.clone());

    let host = host_header(&out);
    let canonical_request = format!(
        "{method}\n{}\n{canonical_query}\nhost:{host}\n\nhost\n{UNSIGNED_PAYLOAD}",
        canonical_uri(&out, &config.service),
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let k_date = hmac(
        format!("AWS4{}", config.secret_key).as_bytes(),
        date.as_bytes(),
    );
    let k_region = hmac(&k_date, config.region.as_bytes());
    let k_service = hmac(&k_region, config.service.as_bytes());
    let k_signing = hmac(&k_service, b"aws4_request");
    let signature = crate::encode_hex(&hmac(&k_signing, string_to_sign.as_bytes()));

    pairs.push(("X-Amz-Signature".into(), signature));
    out.set_query(Some(&join_pairs(pairs)));
    out
}

/// 不进签名的头：长度 / 连接类由传输层决定，Host 单独按 URL 算。
fn is_unsigned(name: &str) -> bool {
    [
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "authorization",
    ]
    .iter()
    .any(|n| name.eq_ignore_ascii_case(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AWS sig-v4 测试套件的公共参数。
    fn suite() -> SigV4Config {
        SigV4Config {
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            session_token: String::new(),
            region: "us-east-1".into(),
            service: "service".into(),
        }
    }

    const DATE: &str = "20150830T123600Z";

    fn suite_headers() -> Vec<(String, String)> {
        vec![
            ("Host".into(), "example.amazonaws.com".into()),
            ("X-Amz-Date".into(), DATE.into()),
        ]
    }

    #[test]
    fn get_vanilla() {
        let url = Url::parse("https://example.amazonaws.com/").unwrap();
        let auth = authorization(
            &suite(),
            "GET",
            &url,
            &suite_headers(),
            &sha256_hex(b""),
            DATE,
        );
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-date, \
             Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    #[test]
    fn post_vanilla() {
        let url = Url::parse("https://example.amazonaws.com/").unwrap();
        let auth = authorization(
            &suite(),
            "POST",
            &url,
            &suite_headers(),
            &sha256_hex(b""),
            DATE,
        );
        assert!(
            auth.ends_with(
                "Signature=5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b"
            ),
            "{auth}"
        );
    }

    #[test]
    fn get_vanilla_query_order_key_case() {
        let url = Url::parse("https://example.amazonaws.com/?Param2=value2&Param1=value1").unwrap();
        let auth = authorization(
            &suite(),
            "GET",
            &url,
            &suite_headers(),
            &sha256_hex(b""),
            DATE,
        );
        assert!(
            auth.ends_with(
                "Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
            ),
            "{auth}"
        );
    }

    /// AWS 文档里 IAM ListUsers 的示例。
    #[test]
    fn iam_list_users_doc_example() {
        let config = SigV4Config {
            region: "us-east-1".into(),
            service: "iam".into(),
            ..suite()
        };
        let url =
            Url::parse("https://iam.amazonaws.com/?Action=ListUsers&Version=2010-05-08").unwrap();
        let headers = vec![
            (
                "Content-Type".into(),
                "application/x-www-form-urlencoded; charset=utf-8".into(),
            ),
            ("Host".into(), "iam.amazonaws.com".into()),
            ("X-Amz-Date".into(), DATE.into()),
        ];
        let auth = authorization(&config, "GET", &url, &headers, &sha256_hex(b""), DATE);
        assert!(
            auth.ends_with(
                "SignedHeaders=content-type;host;x-amz-date, \
                 Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
            ),
            "{auth}"
        );
    }

    #[test]
    fn hmac_matches_rfc4231_case_2() {
        assert_eq!(
            crate::encode_hex(&hmac(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn sign_headers_adds_amz_headers_and_signs_user_headers() {
        let mut config = suite();
        config.session_token = "TOKEN".into();
        let url = Url::parse("http://localhost:9000/bucket/a%20b").unwrap();
        let mut headers = vec![
            ("X-Custom".to_string(), "  a   b ".to_string()),
            ("Content-Length".to_string(), "3".to_string()),
        ];
        sign_headers(&config, "PUT", &url, &mut headers, "HASH", DATE);
        let get = |n: &str| {
            headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(n))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("x-amz-date"), Some(DATE));
        assert_eq!(get("x-amz-content-sha256"), Some("HASH"));
        assert_eq!(get("x-amz-security-token"), Some("TOKEN"));
        let auth = get("authorization").unwrap();
        assert!(
            auth.contains(
                "SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token;x-custom,"
            ),
            "{auth}"
        );
        assert_eq!(host_header(&url), "localhost:9000");
    }

    #[test]
    fn plus_in_query_is_a_space_like_the_url_builder_writes_it() {
        // 参数表里的空格经 form_urlencoded 写成 `+`；签名必须按空格（%20）算
        let url = Url::parse("https://h.example/?q=a+b&x=1%2B2").unwrap();
        assert_eq!(canonical_query(&url), "q=a%20b&x=1%2B2");
    }

    #[test]
    fn normalize_query_sends_exactly_what_was_signed() {
        let mut url = Url::parse("https://h.example/p?z=a+b&x=1%2B2&e&t=~!").unwrap();
        normalize_query(&mut url);
        // 顺序保留，编码统一成 AWS 规范形式
        assert_eq!(url.query(), Some("z=a%20b&x=1%2B2&e=&t=~%21"));
        assert_eq!(canonical_query(&url), "e=&t=~%21&x=1%2B2&z=a%20b");
        let mut bare = Url::parse("https://h.example/p").unwrap();
        normalize_query(&mut bare);
        assert_eq!(bare.as_str(), "https://h.example/p");
    }

    #[test]
    fn user_written_amz_headers_are_the_values_signed() {
        let url = Url::parse("https://example.amazonaws.com/").unwrap();
        let mut headers = vec![
            (
                "X-Amz-Content-Sha256".to_string(),
                UNSIGNED_PAYLOAD.to_string(),
            ),
            ("X-Amz-Date".to_string(), DATE.to_string()),
        ];
        sign_headers(
            &suite(),
            "PUT",
            &url,
            &mut headers,
            &sha256_hex(b"body"),
            "20991231T000000Z",
        );
        let signed = vec![
            (
                "X-Amz-Content-Sha256".to_string(),
                UNSIGNED_PAYLOAD.to_string(),
            ),
            ("X-Amz-Date".to_string(), DATE.to_string()),
            ("host".to_string(), "example.amazonaws.com".to_string()),
        ];
        let expected = authorization(&suite(), "PUT", &url, &signed, UNSIGNED_PAYLOAD, DATE);
        let auth = headers
            .iter()
            .find(|(k, _)| k == "Authorization")
            .map(|(_, v)| v.clone())
            .unwrap();
        assert_eq!(auth, expected);
    }

    #[test]
    fn canonical_uri_double_encodes_except_s3() {
        let url = Url::parse("https://h/a%20b/c").unwrap();
        assert_eq!(canonical_uri(&url, "execute-api"), "/a%2520b/c");
        assert_eq!(canonical_uri(&url, "s3"), "/a%20b/c");
    }

    #[test]
    fn sign_headers_with_breakdown_exposes_scope_and_canonical_request() {
        let config = SigV4Config {
            region: "auto".into(),
            service: "s3".into(),
            ..suite()
        };
        let url =
            Url::parse("https://acct.r2.cloudflarestorage.com/bucket/uploads/a.json?list-type=2")
                .unwrap();
        let mut headers = Vec::new();
        let bd = sign_headers_with_breakdown(&config, "GET", &url, &mut headers, "HASH", DATE);
        assert_eq!(bd.credential_scope, "20150830/auto/s3/aws4_request");
        assert_eq!(bd.amz_date, DATE);
        assert_eq!(bd.payload_hash, "HASH");
        assert!(
            bd.canonical_request
                .starts_with("GET\n/bucket/uploads/a.json\nlist-type=2\n")
        );
        assert!(bd.string_to_sign.starts_with("AWS4-HMAC-SHA256\n"));
        assert!(bd.authorization.starts_with("AWS4-HMAC-SHA256 "));
        assert_eq!(bd.signed_headers, "host;x-amz-content-sha256;x-amz-date");
        let header_auth = headers
            .iter()
            .find(|(k, _)| k == "Authorization")
            .map(|(_, v)| v.as_str());
        assert_eq!(header_auth, Some(bd.authorization.as_str()));
    }

    #[test]
    fn presign_url_includes_expected_query_params_and_session_token() {
        let config = SigV4Config {
            region: "us-east-1".into(),
            service: "s3".into(),
            session_token: "STS/TOKEN+1".into(),
            ..suite()
        };
        let url = Url::parse(
            "https://examplebucket.s3.amazonaws.com/test.txt?response-content-type=text%2Fplain",
        )
        .unwrap();
        let signed = presign_url(&config, "GET", &url, 3600, DATE);
        let query = signed.query().unwrap();
        assert!(
            query.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"),
            "{query}"
        );
        assert!(
            query.contains(
                "X-Amz-Credential=AKIDEXAMPLE%2F20150830%2Fus-east-1%2Fs3%2Faws4_request"
            ),
            "{query}"
        );
        assert!(query.contains("X-Amz-Date=20150830T123600Z"), "{query}");
        assert!(query.contains("X-Amz-Expires=3600"), "{query}");
        assert!(query.contains("X-Amz-SignedHeaders=host"), "{query}");
        assert!(
            query.contains("X-Amz-Security-Token=STS%2FTOKEN%2B1"),
            "{query}"
        );
        assert!(
            query.contains("response-content-type=text%2Fplain"),
            "{query}"
        );
        assert!(query.contains("X-Amz-Signature="), "{query}");
        // Re-signing replaces previous signature params rather than duplicating them.
        let resigned = presign_url(&config, "GET", &signed, 900, DATE);
        assert_eq!(
            resigned
                .query()
                .unwrap()
                .matches("X-Amz-Signature=")
                .count(),
            1
        );
        assert!(resigned.query().unwrap().contains("X-Amz-Expires=900"));
    }

    #[test]
    fn presign_url_supports_r2_auto_region() {
        let config = SigV4Config {
            region: "auto".into(),
            service: "s3".into(),
            ..suite()
        };
        let url = Url::parse("https://acct.r2.cloudflarestorage.com/my-bucket/hello.png").unwrap();
        let signed = presign_url(&config, "GET", &url, 86400, "20261220T050000Z");
        let q = signed.query().unwrap();
        assert!(q.contains("20261220%2Fauto%2Fs3%2Faws4_request"), "{q}");
        assert!(!q.contains("X-Amz-Security-Token="), "{q}");
    }
}
