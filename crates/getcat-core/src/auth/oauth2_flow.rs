//! OAuth 2.0 授权码 + PKCE（RFC 7636，S256）的浏览器流程。
//!
//! 1. 在 **127.0.0.1** 上监听（指定端口或随机端口），回调地址 `http://127.0.0.1:<port>/callback`；
//! 2. 生成 verifier / S256 challenge 与随机 state，拼出授权 URL，交给调用方用系统浏览器打开；
//! 3. 等浏览器带着 code 回调：state 不符的回调回 400 并**继续等待**（不让随便一个请求打断流程，
//!    也绝不拿它换令牌）；授权服务器回 `error=` 时结束并报错；
//! 4. 用 code + verifier 换令牌，写进缓存。整个等待最多 [`AUTHORIZE_TIMEOUT`]。

use std::time::Duration;

use reqwest::Client;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use url::Url;

use crate::auth::oauth2::{self, OAuth2Config, OAuthError, StoredToken, TokenStore};

pub const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CALLBACK_PATH: &str = "/callback";

/// base64url（无填充）。
fn base64url(bytes: &[u8]) -> String {
    crate::import::curl::base64(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

/// S256 challenge。
pub fn pkce_challenge(verifier: &str) -> String {
    base64url(&Sha256::digest(verifier.as_bytes()))
}

/// 64 个字符的随机串（verifier 要求 43–128 个 unreserved 字符）。
fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// 拼授权 URL。
pub fn authorization_url(
    config: &OAuth2Config,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
) -> Result<Url, OAuthError> {
    let mut url = Url::parse(config.auth_url.trim())
        .map_err(|e| OAuthError::Config(format!("authorization URL: {e}")))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", config.client_id.trim())
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256");
        if !config.scope.trim().is_empty() {
            q.append_pair("scope", config.scope.trim());
        }
    }
    if !config.audience.trim().is_empty() && !url.query_pairs().any(|(k, _)| k == "audience") {
        url.query_pairs_mut()
            .append_pair("audience", config.audience.trim());
    }
    Ok(url)
}

/// 走完整个授权码流程并把令牌写进缓存。`open_url` 收到授权 URL 后由调用方打开浏览器。
pub async fn authorize(
    client: &Client,
    config: &OAuth2Config,
    store: &TokenStore,
    open_url: oneshot::Sender<String>,
    timeout: Duration,
) -> Result<StoredToken, OAuthError> {
    if config.auth_url.trim().is_empty() {
        return Err(OAuthError::Config("authorization URL is empty".into()));
    }
    let listener = TcpListener::bind(("127.0.0.1", config.redirect_port))
        .await
        .map_err(|e| {
            OAuthError::Authorization(format!(
                "couldn't listen on 127.0.0.1:{}: {e}",
                config.redirect_port
            ))
        })?;
    let port = listener
        .local_addr()
        .map_err(|e| OAuthError::Authorization(e.to_string()))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let state = random_token();
    let verifier = random_token();
    let url = authorization_url(config, &redirect_uri, &state, &pkce_challenge(&verifier))?;
    // 调用方已经不等了（界面关掉）就没必要继续
    open_url
        .send(url.to_string())
        .map_err(|_| OAuthError::Authorization("cancelled".into()))?;
    let code = tokio::time::timeout(timeout, wait_for_code(&listener, &state))
        .await
        .map_err(|_| OAuthError::Authorization("timed out waiting for the browser".into()))??;
    drop(listener);
    let token = oauth2::exchange_code(client, config, &code, &verifier, &redirect_uri).await?;
    store.put(&config.fingerprint(), token.clone());
    Ok(token)
}

/// 客户端凭证 / 密码模式的「获取新令牌」：直接取一次并覆盖缓存。
pub async fn fetch_now(
    client: &Client,
    config: &OAuth2Config,
    store: &TokenStore,
) -> Result<StoredToken, OAuthError> {
    let token = match config.grant {
        crate::model::OAuth2Grant::Password => oauth2::fetch_password(client, config).await?,
        _ => oauth2::fetch_client_credentials(client, config).await?,
    };
    store.put(&config.fingerprint(), token.clone());
    Ok(token)
}

/// Response from an RFC 8628 device authorization endpoint.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceAuthorization {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
}

/// Initiates an RFC 8628 Device Authorization flow by posting to `config.device_auth_url`.
pub async fn request_device_code(
    client: &Client,
    config: &OAuth2Config,
) -> Result<DeviceAuthorization, OAuthError> {
    let device_url = config.device_auth_url.trim();
    if device_url.is_empty() {
        return Err(OAuthError::Config(
            "device authorization URL is empty".into(),
        ));
    }
    Url::parse(device_url)
        .map_err(|e| OAuthError::Config(format!("device authorization URL: {e}")))?;
    if config.client_id.trim().is_empty() {
        return Err(OAuthError::Config("client ID is empty".into()));
    }
    let mut form: Vec<(&'static str, String)> = Vec::new();
    if !config.scope.trim().is_empty() {
        form.push(("scope", config.scope.trim().to_string()));
    }
    if !config.audience.trim().is_empty() {
        form.push(("audience", config.audience.trim().to_string()));
    }
    let (status, fields, text) = oauth2::post_oauth_form(client, device_url, config, form).await?;
    let get = |k: &str| fields.get(k).cloned().filter(|v| !v.is_empty());
    if !status.is_success() {
        let detail = match (get("error"), get("error_description")) {
            (Some(code), Some(desc)) => format!("{code}: {desc}"),
            (Some(code), None) => code,
            _ => format!(
                "HTTP {} {}",
                status.as_u16(),
                oauth2::truncate_err(&text, 200)
            ),
        };
        return Err(OAuthError::TokenRequest(detail));
    }
    let device_code = get("device_code")
        .ok_or_else(|| OAuthError::TokenRequest("missing device_code in response".into()))?;
    let user_code = get("user_code")
        .ok_or_else(|| OAuthError::TokenRequest("missing user_code in response".into()))?;
    let verification_uri = get("verification_uri")
        .or_else(|| get("verification_url"))
        .ok_or_else(|| OAuthError::TokenRequest("missing verification_uri in response".into()))?;
    let expires_in = get("expires_in")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(600);
    let interval = get("interval")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(5);
    Ok(DeviceAuthorization {
        device_code,
        user_code,
        verification_uri,
        verification_uri_complete: get("verification_uri_complete"),
        expires_in,
        interval,
    })
}

/// Polls the token endpoint per RFC 8628 §3.5 until the user authorizes, denies, or the device
/// code expires. Pass `poll_interval_override` in tests to avoid waiting full RFC 5-second delays.
pub async fn poll_device_token(
    client: &Client,
    config: &OAuth2Config,
    device: &DeviceAuthorization,
    store: &TokenStore,
    poll_interval_override: Option<Duration>,
) -> Result<StoredToken, OAuthError> {
    let token_url = config.token_url.trim();
    if token_url.is_empty() {
        return Err(OAuthError::Config("token URL is empty".into()));
    }
    Url::parse(token_url).map_err(|e| OAuthError::Config(format!("token URL: {e}")))?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(device.expires_in.max(1));
    let mut interval =
        poll_interval_override.unwrap_or_else(|| Duration::from_secs(device.interval.max(1)));
    let slow_down_step = poll_interval_override.unwrap_or(Duration::from_secs(5));

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(OAuthError::Authorization(
                "expired_token: device code expired".into(),
            ));
        }
        let sleep_for = interval.min(deadline.saturating_duration_since(now));
        tokio::time::sleep(sleep_for).await;

        let form = vec![
            (
                "grant_type",
                "urn:ietf:params:oauth:grant-type:device_code".to_string(),
            ),
            ("device_code", device.device_code.clone()),
        ];
        let (status, fields, text) =
            oauth2::post_oauth_form(client, token_url, config, form).await?;
        let get = |k: &str| fields.get(k).cloned().filter(|v| !v.is_empty());
        if status.is_success()
            && let Some(access_token) = get("access_token")
        {
            let expires_at_ms = get("expires_in")
                .and_then(|v| v.parse::<i64>().ok())
                .map(|secs| crate::model::now_ms() + secs.saturating_mul(1000));
            let token = StoredToken {
                access_token,
                refresh_token: get("refresh_token"),
                id_token: get("id_token"),
                expires_at_ms,
                token_type: get("token_type").unwrap_or_else(|| "Bearer".into()),
                scope: get("scope").unwrap_or_else(|| config.scope.trim().to_string()),
            };
            store.put(&config.fingerprint(), token.clone());
            return Ok(token);
        }
        match get("error").as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval = interval.saturating_add(slow_down_step);
                continue;
            }
            Some("access_denied") => {
                let desc = get("error_description");
                return Err(OAuthError::Authorization(match desc {
                    Some(d) => format!("access_denied: {d}"),
                    None => "access_denied".into(),
                }));
            }
            Some("expired_token") => {
                let desc = get("error_description");
                return Err(OAuthError::Authorization(match desc {
                    Some(d) => format!("expired_token: {d}"),
                    None => "expired_token".into(),
                }));
            }
            Some(code) => {
                let detail = match get("error_description") {
                    Some(d) => format!("{code}: {d}"),
                    None => code.to_string(),
                };
                return Err(OAuthError::TokenRequest(detail));
            }
            None => {
                return Err(OAuthError::TokenRequest(format!(
                    "HTTP {} {}",
                    status.as_u16(),
                    oauth2::truncate_err(&text, 200)
                )));
            }
        }
    }
}

/// Runs the full RFC 8628 Device Authorization flow, emitting the [`DeviceAuthorization`]
/// prompt details over `on_prompt` and polling until a token is granted.
pub async fn authorize_device(
    client: &Client,
    config: &OAuth2Config,
    store: &TokenStore,
    on_prompt: oneshot::Sender<DeviceAuthorization>,
) -> Result<StoredToken, OAuthError> {
    let device = request_device_code(client, config).await?;
    on_prompt
        .send(device.clone())
        .map_err(|_| OAuthError::Authorization("cancelled".into()))?;
    poll_device_token(client, config, &device, store, None).await
}

enum Callback {
    Code(String),
    Denied(String),
    /// 不是我们的回调（路径不对、state 不符、缺 code）：回个错误页，继续等。
    Ignore,
}

async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String, OAuthError> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|e| OAuthError::Authorization(e.to_string()))?;
        let target = match read_request_target(&mut stream).await {
            Some(target) => target,
            None => continue,
        };
        let outcome = classify(&target, state);
        let (status, page) = match &outcome {
            Callback::Code(_) => ("200 OK", SUCCESS_PAGE),
            Callback::Denied(_) => ("200 OK", DENIED_PAGE),
            Callback::Ignore => ("400 Bad Request", INVALID_PAGE),
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
        match outcome {
            Callback::Code(code) => return Ok(code),
            Callback::Denied(reason) => return Err(OAuthError::Authorization(reason)),
            Callback::Ignore => continue,
        }
    }
}

/// 读请求行，取出请求目标（路径 + 查询）。最多读 16 KiB。
async fn read_request_target(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while !buf.windows(2).any(|w| w == b"\r\n") && buf.len() < 16 * 1024 {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let line = String::from_utf8_lossy(&buf);
    let line = line.lines().next()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    if method != "GET" {
        return None;
    }
    parts.next().map(str::to_string)
}

fn classify(target: &str, state: &str) -> Callback {
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Callback::Ignore;
    };
    if url.path() != CALLBACK_PATH {
        return Callback::Ignore;
    }
    let param = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    if param("state").as_deref() != Some(state) {
        return Callback::Ignore;
    }
    if let Some(error) = param("error") {
        return Callback::Denied(match param("error_description") {
            Some(desc) => format!("{error}: {desc}"),
            None => error,
        });
    }
    match param("code") {
        Some(code) if !code.is_empty() => Callback::Code(code),
        _ => Callback::Ignore,
    }
}

const SUCCESS_PAGE: &str = "<!doctype html><meta charset=utf-8><title>GetCat</title>\
<p style=\"font-family:sans-serif\">Authorization complete. You can close this tab and return to GetCat.</p>";
const DENIED_PAGE: &str = "<!doctype html><meta charset=utf-8><title>GetCat</title>\
<p style=\"font-family:sans-serif\">Authorization was denied. Return to GetCat for details.</p>";
const INVALID_PAGE: &str = "<!doctype html><meta charset=utf-8><title>GetCat</title>\
<p style=\"font-family:sans-serif\">Invalid authorization callback.</p>";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::OAuth2Grant;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// RFC 7636 附录 B 的示例。
    #[test]
    fn pkce_s256_matches_rfc7636_example() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let v = random_token();
        assert_eq!(v.len(), 64);
    }

    fn config(server: &MockServer) -> OAuth2Config {
        OAuth2Config {
            grant: OAuth2Grant::AuthorizationCode,
            token_url: format!("{}/token", server.uri()),
            auth_url: format!("{}/authorize?audience=api", server.uri()),
            client_id: "cid".into(),
            client_secret: String::new(),
            scope: "openid profile".into(),
            redirect_port: 0,
            username: String::new(),
            password: String::new(),
            device_auth_url: String::new(),
            audience: String::new(),
            client_auth_in_body: false,
            use_id_token: false,
        }
    }

    fn client() -> Client {
        Client::builder().no_proxy().build().unwrap()
    }

    async fn token_server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("code=THE-CODE"))
            .and(body_string_contains("code_verifier="))
            .and(body_string_contains("client_id=cid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "AT", "refresh_token": "RT", "expires_in": 60
            })))
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    /// 模拟浏览器：先打一个 state 不对的回调（被拒、流程继续），再打正确的。
    #[tokio::test]
    async fn full_flow_checks_state_and_exchanges_code_with_verifier() {
        let server = token_server().await;
        let cfg = config(&server);
        let store = TokenStore::default();
        let (tx, rx) = oneshot::channel::<String>();
        let browser = tokio::spawn(async move {
            let auth_url = Url::parse(&rx.await.unwrap()).unwrap();
            let q = |k: &str| {
                auth_url
                    .query_pairs()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.into_owned())
                    .unwrap()
            };
            assert_eq!(q("response_type"), "code");
            assert_eq!(q("code_challenge_method"), "S256");
            assert_eq!(q("client_id"), "cid");
            assert_eq!(q("scope"), "openid profile");
            assert_eq!(q("audience"), "api", "授权 URL 原有的查询参数保留");
            let redirect = Url::parse(&q("redirect_uri")).unwrap();
            assert_eq!(redirect.host_str(), Some("127.0.0.1"));
            let http = client();
            let forged = http
                .get(format!("{redirect}?code=EVIL&state=wrong"))
                .send()
                .await
                .unwrap();
            assert_eq!(forged.status(), 400);
            let ok = http
                .get(format!("{redirect}?code=THE-CODE&state={}", q("state")))
                .send()
                .await
                .unwrap();
            assert_eq!(ok.status(), 200);
            q("code_challenge")
        });
        let token = authorize(&client(), &cfg, &store, tx, Duration::from_secs(10))
            .await
            .unwrap();
        let challenge = browser.await.unwrap();
        assert_eq!(token.access_token, "AT");
        assert_eq!(
            store
                .get(&cfg.fingerprint())
                .unwrap()
                .refresh_token
                .as_deref(),
            Some("RT")
        );
        // 换令牌时带的 verifier 与授权 URL 里的 challenge 对得上
        let received = server.received_requests().await.unwrap();
        let body = String::from_utf8(received[0].body.clone()).unwrap();
        let verifier = url::form_urlencoded::parse(body.as_bytes())
            .find(|(k, _)| k == "code_verifier")
            .map(|(_, v)| v.into_owned())
            .unwrap();
        assert_eq!(pkce_challenge(&verifier), challenge);
    }

    #[tokio::test]
    async fn denied_authorization_is_reported() {
        let server = MockServer::start().await;
        let cfg = config(&server);
        let (tx, rx) = oneshot::channel::<String>();
        tokio::spawn(async move {
            let auth_url = Url::parse(&rx.await.unwrap()).unwrap();
            let get = |k: &str| {
                auth_url
                    .query_pairs()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.into_owned())
                    .unwrap()
            };
            client()
                .get(format!(
                    "{}?error=access_denied&error_description=nope&state={}",
                    get("redirect_uri"),
                    get("state")
                ))
                .send()
                .await
                .unwrap();
        });
        let err = authorize(
            &client(),
            &cfg,
            &TokenStore::default(),
            tx,
            Duration::from_secs(10),
        )
        .await
        .unwrap_err();
        assert_eq!(err, OAuthError::Authorization("access_denied: nope".into()));
    }

    #[tokio::test]
    async fn waiting_times_out() {
        let server = MockServer::start().await;
        let (tx, _rx) = oneshot::channel::<String>();
        let err = authorize(
            &client(),
            &config(&server),
            &TokenStore::default(),
            tx,
            Duration::from_millis(50),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, OAuthError::Authorization(m) if m.contains("timed out")));
    }

    #[test]
    fn classify_rejects_wrong_path_state_and_missing_code() {
        assert!(matches!(classify("/callback?code=c&state=s", "s"), Callback::Code(c) if c == "c"));
        assert!(matches!(
            classify("/other?code=c&state=s", "s"),
            Callback::Ignore
        ));
        assert!(matches!(
            classify("/callback?code=c&state=x", "s"),
            Callback::Ignore
        ));
        assert!(matches!(
            classify("/callback?code=c", "s"),
            Callback::Ignore
        ));
        assert!(matches!(
            classify("/callback?state=s", "s"),
            Callback::Ignore
        ));
        assert!(matches!(classify("/favicon.ico", "s"), Callback::Ignore));
    }

    #[tokio::test]
    async fn device_code_flow_requests_code_polls_pending_and_caches_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/device/code"))
            .and(body_string_contains("client_id=cid"))
            .and(body_string_contains("scope=openid"))
            .and(body_string_contains("audience=https%3A%2F%2Fapi.dev"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "device_code": "DEV-CODE-1",
                "user_code": "ABCD-1234",
                "verification_uri": "https://example.com/device",
                "verification_uri_complete": "https://example.com/device?user_code=ABCD-1234",
                "expires_in": 300,
                "interval": 5
            })))
            .expect(1)
            .mount(&server)
            .await;

        let poll_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let poll_count_clone = poll_count.clone();
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("device_code=DEV-CODE-1"))
            .respond_with(move |_req: &wiremock::Request| {
                let n = poll_count_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                match n {
                    0 => ResponseTemplate::new(400).set_body_json(serde_json::json!({
                        "error": "authorization_pending"
                    })),
                    1 => ResponseTemplate::new(400).set_body_json(serde_json::json!({
                        "error": "slow_down"
                    })),
                    _ => ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "access_token": "DEV-AT",
                        "id_token": "DEV-ID",
                        "refresh_token": "DEV-RT",
                        "expires_in": 3600
                    })),
                }
            })
            .mount(&server)
            .await;

        let mut cfg = config(&server);
        cfg.grant = OAuth2Grant::DeviceCode;
        cfg.device_auth_url = format!("{}/device/code", server.uri());
        cfg.scope = "openid".into();
        cfg.audience = "https://api.dev".into();

        let device = request_device_code(&client(), &cfg).await.unwrap();
        assert_eq!(device.device_code, "DEV-CODE-1");
        assert_eq!(device.user_code, "ABCD-1234");
        assert_eq!(device.verification_uri, "https://example.com/device");

        let store = TokenStore::default();
        let token = poll_device_token(
            &client(),
            &cfg,
            &device,
            &store,
            Some(Duration::from_millis(10)),
        )
        .await
        .unwrap();
        assert_eq!(token.access_token, "DEV-AT");
        assert_eq!(token.id_token.as_deref(), Some("DEV-ID"));
        assert_eq!(
            store.get(&cfg.fingerprint()).unwrap().access_token,
            "DEV-AT"
        );
        assert_eq!(poll_count.load(std::sync::atomic::Ordering::SeqCst), 3);
    }
}
