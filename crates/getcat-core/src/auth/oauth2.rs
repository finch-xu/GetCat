//! OAuth 2.0：令牌获取（客户端凭证 / 授权码 + PKCE）、刷新与缓存。
//!
//! 发送带 OAuth 2.0 鉴权的请求时（见 [`crate::http::execute`]），先用 [`ensure_token`]
//! 拿到可用的访问令牌：缓存里有效就直接用；过期且有 refresh_token 就刷新；客户端凭证模式
//! 直接重新获取；授权码模式没有令牌时报 [`OAuthError::NeedsAuthorization`]，由用户在
//! 鉴权面板里点「获取令牌」走浏览器授权（[`crate::auth::oauth2_flow`]）。
//!
//! 令牌缓存按配置指纹（grant + token URL + client id + scope）存，落盘为 `oauth_tokens.json`。
//! 这是数据目录里的普通文件（0600），历史记录不含令牌——历史存的是原始草稿。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::model::{OAuth2Grant, now_ms};

/// 令牌提前这么久视为过期，免得发出去的路上过期。
pub const EXPIRY_SKEW_MS: i64 = 30_000;

/// 已展开变量的 OAuth 2.0 配置。
#[derive(Clone, PartialEq, Eq)]
pub struct OAuth2Config {
    pub grant: OAuth2Grant,
    pub token_url: String,
    pub auth_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub scope: String,
    /// 授权码模式回调监听的端口；0 表示随机。
    pub redirect_port: u16,
    /// Username for Resource Owner Password Credentials (ROPC) grant.
    pub username: String,
    /// Password for Resource Owner Password Credentials (ROPC) grant.
    pub password: String,
    /// Device authorization endpoint URL for RFC 8628 Device Code grant.
    pub device_auth_url: String,
    /// Optional OAuth 2.0 `audience` parameter.
    pub audience: String,
    /// Send `client_id` & `client_secret` in the form body instead of HTTP Basic Auth.
    pub client_auth_in_body: bool,
    /// Prefer `id_token` over `access_token` in the `Authorization` header when present.
    pub use_id_token: bool,
}

impl std::fmt::Debug for OAuth2Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuth2Config")
            .field("grant", &self.grant)
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl OAuth2Config {
    /// 从（已展开变量的）鉴权配置取出 OAuth 2.0 配置；不是 OAuth 2.0 或令牌端点为空时为 None。
    pub fn from_auth(auth: &crate::model::AuthConfig) -> Option<OAuth2Config> {
        let crate::model::AuthConfig::OAuth2 {
            grant,
            token_url,
            auth_url,
            client_id,
            client_secret,
            scope,
            redirect_port,
            username,
            password,
            device_auth_url,
            audience,
            client_auth_in_body,
            use_id_token,
        } = auth
        else {
            return None;
        };
        if token_url.trim().is_empty() {
            return None;
        }
        Some(OAuth2Config {
            grant: *grant,
            token_url: token_url.trim().to_string(),
            auth_url: auth_url.trim().to_string(),
            client_id: client_id.trim().to_string(),
            client_secret: client_secret.trim().to_string(),
            scope: scope.trim().to_string(),
            redirect_port: *redirect_port,
            username: username.trim().to_string(),
            password: password.clone(),
            device_auth_url: device_auth_url.trim().to_string(),
            audience: audience.trim().to_string(),
            client_auth_in_body: *client_auth_in_body,
            use_id_token: *use_id_token,
        })
    }

    /// 缓存键：同一授权服务器、同一客户端、同一 scope（及 audience / ROPC 用户名）共用令牌。
    pub fn fingerprint(&self) -> String {
        let grant = match self.grant {
            OAuth2Grant::ClientCredentials => "client_credentials",
            OAuth2Grant::AuthorizationCode => "authorization_code",
            OAuth2Grant::Password => "password",
            OAuth2Grant::DeviceCode => "device_code",
        };
        let mut raw = format!(
            "{grant}\n{}\n{}\n{}",
            self.token_url.trim(),
            self.client_id.trim(),
            self.scope.trim()
        );
        if !self.audience.trim().is_empty() {
            raw.push('\n');
            raw.push_str(self.audience.trim());
        }
        if self.grant == OAuth2Grant::Password && !self.username.trim().is_empty() {
            raw.push('\n');
            raw.push_str(self.username.trim());
        }
        let digest = Sha256::digest(raw.as_bytes());
        crate::encode_hex(&digest[..16])
    }

    /// Environment-scoped cache key so `dev` and `prod` tokens stay isolated even when sharing
    /// an authorization server URL.
    pub fn scoped_fingerprint(&self, env_id: Option<crate::model::Ulid>) -> String {
        match env_id {
            Some(id) => format!("{id}:{}", self.fingerprint()),
            None => self.fingerprint(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OAuthError {
    #[error("No access token yet; use \"Get New Token\" in the OAuth 2.0 settings first")]
    NeedsAuthorization,
    #[error("Token refresh failed: {0}")]
    RefreshFailed(String),
    #[error("Token request failed: {0}")]
    TokenRequest(String),
    #[error("Invalid OAuth 2.0 configuration: {0}")]
    Config(String),
    #[error("Authorization failed: {0}")]
    Authorization(String),
}

/// 一个缓存的令牌。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredToken {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Optional OIDC `id_token` returned alongside `access_token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    /// 过期时间（Unix 毫秒）；None 表示服务端没说（视为一直有效，直到被拒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub token_type: String,
    #[serde(default)]
    pub scope: String,
}

impl std::fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredToken")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("has_refresh", &self.refresh_token.is_some())
            .finish_non_exhaustive()
    }
}

impl StoredToken {
    pub fn is_valid_at(&self, now_ms: i64) -> bool {
        self.expires_at_ms
            .is_none_or(|at| at - EXPIRY_SKEW_MS > now_ms)
    }
}

/// `oauth_tokens.json` 的内容。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenFile {
    #[serde(default)]
    pub tokens: BTreeMap<String, StoredToken>,
}

struct State {
    file: TokenFile,
    revision: u64,
}

/// 共享令牌缓存（tokio 线程取用 / 刷新，主线程落盘与展示）。可 Clone。
#[derive(Clone)]
pub struct TokenStore {
    state: Arc<Mutex<State>>,
    /// 每个指纹一把异步锁：并发请求同时遇到过期令牌时只刷新一次。很多服务端会轮换
    /// refresh_token，两个请求各拿旧 RT 去刷新，后到的那个必然被拒。
    refresh_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl std::fmt::Debug for TokenStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenStore").finish_non_exhaustive()
    }
}

impl Default for TokenStore {
    fn default() -> Self {
        TokenStore::new(TokenFile::default())
    }
}

impl TokenStore {
    pub fn new(file: TokenFile) -> TokenStore {
        TokenStore {
            state: Arc::new(Mutex::new(State { file, revision: 0 })),
            refresh_locks: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load(&self, file: TokenFile) {
        let mut state = self.lock();
        state.file = file;
        state.revision += 1;
    }

    pub fn get(&self, fingerprint: &str) -> Option<StoredToken> {
        self.lock().file.tokens.get(fingerprint).cloned()
    }

    pub fn put(&self, fingerprint: &str, token: StoredToken) {
        let mut state = self.lock();
        state.file.tokens.insert(fingerprint.to_string(), token);
        state.revision += 1;
    }

    pub fn remove(&self, fingerprint: &str) {
        let mut state = self.lock();
        if state.file.tokens.remove(fingerprint).is_some() {
            state.revision += 1;
        }
    }

    /// 只有缓存里还是用过的那个 refresh_token 时才删——期间别处（「获取新令牌」、
    /// 另一次刷新）换上的新令牌不受这次失败牵连。
    pub fn remove_if_refresh_token(&self, fingerprint: &str, refresh_token: &str) {
        let mut state = self.lock();
        let same = state
            .file
            .tokens
            .get(fingerprint)
            .is_some_and(|t| t.refresh_token.as_deref() == Some(refresh_token));
        if same {
            state.file.tokens.remove(fingerprint);
            state.revision += 1;
        }
    }

    fn refresh_lock(&self, fingerprint: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.refresh_locks.lock().unwrap_or_else(|e| e.into_inner());
        locks.entry(fingerprint.to_string()).or_default().clone()
    }

    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    pub fn snapshot(&self) -> TokenFile {
        self.lock().file.clone()
    }
}

/// 取一个可用的访问令牌，必要时刷新或重新获取，并写回缓存。
pub async fn ensure_token(
    client: &Client,
    config: &OAuth2Config,
    store: &TokenStore,
) -> Result<StoredToken, OAuthError> {
    validate(config)?;
    let fingerprint = config.fingerprint();
    let valid = |t: &StoredToken| t.is_valid_at(now_ms());
    if let Some(token) = store.get(&fingerprint).filter(valid) {
        return Ok(token);
    }
    let lock = store.refresh_lock(&fingerprint);
    let _guard = lock.lock().await;
    // 拿到锁后再看一眼：可能刚有人刷新完
    let cached = store.get(&fingerprint);
    if let Some(token) = cached.clone().filter(valid) {
        return Ok(token);
    }
    let used_refresh = cached.and_then(|t| t.refresh_token);
    let refreshed = match &used_refresh {
        Some(rt) => Some(token_request(client, config, refresh_form(rt), Some(rt)).await),
        None => None,
    };
    let token = match (refreshed, config.grant) {
        (Some(Ok(token)), _) => token,
        // 客户端凭证与密码模式随时可以重新获取，刷新失败也不必打扰用户
        (_, OAuth2Grant::ClientCredentials) => fetch_client_credentials(client, config).await?,
        (_, OAuth2Grant::Password) => fetch_password(client, config).await?,
        (Some(Err(failure)), OAuth2Grant::AuthorizationCode | OAuth2Grant::DeviceCode) => {
            // 只有服务端明确拒绝（invalid_grant）才丢掉 refresh_token；网络错误、5xx 等
            // 暂时性失败保留它，下次发送再试
            if failure.rejected
                && let Some(rt) = &used_refresh
            {
                store.remove_if_refresh_token(&fingerprint, rt);
            }
            return Err(match failure.error {
                OAuthError::TokenRequest(detail) => OAuthError::RefreshFailed(detail),
                other => other,
            });
        }
        (None, OAuth2Grant::AuthorizationCode | OAuth2Grant::DeviceCode) => {
            return Err(OAuthError::NeedsAuthorization);
        }
    };
    store.put(&fingerprint, token.clone());
    Ok(token)
}

fn validate(config: &OAuth2Config) -> Result<(), OAuthError> {
    let url = config.token_url.trim();
    if url.is_empty() {
        return Err(OAuthError::Config("token URL is empty".into()));
    }
    url::Url::parse(url).map_err(|e| OAuthError::Config(format!("token URL: {e}")))?;
    if config.client_id.trim().is_empty() {
        return Err(OAuthError::Config("client ID is empty".into()));
    }
    Ok(())
}

pub async fn fetch_client_credentials(
    client: &Client,
    config: &OAuth2Config,
) -> Result<StoredToken, OAuthError> {
    let mut form = vec![("grant_type", "client_credentials".to_string())];
    if !config.scope.trim().is_empty() {
        form.push(("scope", config.scope.trim().to_string()));
    }
    if !config.audience.trim().is_empty() {
        form.push(("audience", config.audience.trim().to_string()));
    }
    token_request(client, config, form, None)
        .await
        .map_err(|f| f.error)
}

/// Resource Owner Password Credentials grant (RFC 6749 §4.3).
pub async fn fetch_password(
    client: &Client,
    config: &OAuth2Config,
) -> Result<StoredToken, OAuthError> {
    if config.username.trim().is_empty() {
        return Err(OAuthError::Config("username is empty".into()));
    }
    let mut form = vec![
        ("grant_type", "password".to_string()),
        ("username", config.username.trim().to_string()),
        ("password", config.password.clone()),
    ];
    if !config.scope.trim().is_empty() {
        form.push(("scope", config.scope.trim().to_string()));
    }
    if !config.audience.trim().is_empty() {
        form.push(("audience", config.audience.trim().to_string()));
    }
    token_request(client, config, form, None)
        .await
        .map_err(|f| f.error)
}

pub async fn refresh(
    client: &Client,
    config: &OAuth2Config,
    refresh_token: &str,
) -> Result<StoredToken, OAuthError> {
    token_request(
        client,
        config,
        refresh_form(refresh_token),
        Some(refresh_token),
    )
    .await
    .map_err(|f| f.error)
}

fn refresh_form(refresh_token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.to_string()),
    ]
}

/// 授权码换令牌（PKCE）。
pub async fn exchange_code(
    client: &Client,
    config: &OAuth2Config,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<StoredToken, OAuthError> {
    let form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
        ("code_verifier", verifier.to_string()),
    ];
    token_request(client, config, form, None)
        .await
        .map_err(|f| f.error)
}

/// 令牌请求失败：错误本身 + 服务端是否明确拒绝了凭据（RFC 6749 §5.2 的 invalid_grant）。
struct TokenFailure {
    error: OAuthError,
    rejected: bool,
}

impl From<OAuthError> for TokenFailure {
    fn from(error: OAuthError) -> Self {
        TokenFailure {
            error,
            rejected: false,
        }
    }
}

/// 向令牌端点发表单请求。有 client secret 时默认用 HTTP Basic 认证客户端（RFC 6749 §2.3.1），
/// 若勾选 `client_auth_in_body` 或无 secret（公共客户端）则将凭据放入表单体。
async fn token_request(
    client: &Client,
    config: &OAuth2Config,
    mut form: Vec<(&'static str, String)>,
    previous_refresh: Option<&str>,
) -> Result<StoredToken, TokenFailure> {
    validate(config)?;
    let secret = config.client_secret.trim();
    let mut builder = client
        .post(config.token_url.trim())
        .header(reqwest::header::ACCEPT, "application/json");
    if secret.is_empty() {
        form.push(("client_id", config.client_id.trim().to_string()));
    } else if config.client_auth_in_body {
        form.push(("client_id", config.client_id.trim().to_string()));
        form.push(("client_secret", secret.to_string()));
    } else {
        builder = builder.basic_auth(
            form_encode(config.client_id.trim()),
            Some(form_encode(secret)),
        );
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
        .finish();
    let resp = builder
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
        .send()
        .await
        .map_err(|e| OAuthError::TokenRequest(e.to_string()))?;
    let status = resp.status();
    let is_form = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("x-www-form-urlencoded"));
    let text = resp
        .text()
        .await
        .map_err(|e| OAuthError::TokenRequest(e.to_string()))?;
    let fields = parse_fields(&text, is_form);
    let get = |k: &str| fields.get(k).cloned().filter(|v| !v.is_empty());
    if !status.is_success() || get("access_token").is_none() {
        let detail = match (get("error"), get("error_description")) {
            (Some(code), Some(desc)) => format!("{code}: {desc}"),
            (Some(code), None) => code,
            _ => format!("HTTP {} {}", status.as_u16(), truncate(&text, 200)),
        };
        let rejected = status.is_client_error() && get("error").as_deref() == Some("invalid_grant");
        return Err(TokenFailure {
            error: OAuthError::TokenRequest(detail),
            rejected,
        });
    }
    let expires_at_ms = get("expires_in")
        .and_then(|v| v.parse::<i64>().ok())
        .map(|secs| now_ms() + secs.saturating_mul(1000));
    Ok(StoredToken {
        access_token: get("access_token").unwrap_or_default(),
        // 刷新响应可以不带新的 refresh_token，此时沿用旧的（RFC 6749 §6）
        refresh_token: get("refresh_token").or_else(|| previous_refresh.map(str::to_string)),
        id_token: get("id_token"),
        expires_at_ms,
        token_type: get("token_type").unwrap_or_else(|| "Bearer".into()),
        scope: get("scope").unwrap_or_else(|| config.scope.trim().to_string()),
    })
}

/// Helper shared with `oauth2_flow` for posting a form with configured client authentication
/// (Basic Auth or body credentials) and parsing response fields.
pub(crate) async fn post_oauth_form(
    client: &Client,
    url: &str,
    config: &OAuth2Config,
    mut form: Vec<(&'static str, String)>,
) -> Result<(reqwest::StatusCode, BTreeMap<String, String>, String), OAuthError> {
    let secret = config.client_secret.trim();
    let mut builder = client
        .post(url)
        .header(reqwest::header::ACCEPT, "application/json");
    if secret.is_empty() {
        form.push(("client_id", config.client_id.trim().to_string()));
    } else if config.client_auth_in_body {
        form.push(("client_id", config.client_id.trim().to_string()));
        form.push(("client_secret", secret.to_string()));
    } else {
        builder = builder.basic_auth(
            form_encode(config.client_id.trim()),
            Some(form_encode(secret)),
        );
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
        .finish();
    let resp = builder
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
        .send()
        .await
        .map_err(|e| OAuthError::TokenRequest(e.to_string()))?;
    let status = resp.status();
    let is_form = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("x-www-form-urlencoded"));
    let text = resp
        .text()
        .await
        .map_err(|e| OAuthError::TokenRequest(e.to_string()))?;
    let fields = parse_fields(&text, is_form);
    Ok((status, fields, text))
}

pub(crate) fn truncate_err(s: &str, max: usize) -> String {
    truncate(s, max)
}

/// RFC 6749 §2.3.1：Basic 认证里的 client id / secret 先做表单编码。
fn form_encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn truncate(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

/// 令牌响应：JSON（标准）或表单编码（GitHub 等老实现）。数字字段统一转成字符串。
fn parse_fields(text: &str, is_form: bool) -> BTreeMap<String, String> {
    if !is_form && let Ok(serde_json::Value::Object(map)) = serde_json::from_str(text) {
        return map
            .into_iter()
            .filter_map(|(k, v)| match v {
                serde_json::Value::String(s) => Some((k, s)),
                serde_json::Value::Number(n) => Some((k, n.to_string())),
                _ => None,
            })
            .collect();
    }
    url::form_urlencoded::parse(text.as_bytes())
        .into_owned()
        .collect()
}

/// 请求头里用的值：`Bearer <token>`（token_type 大小写各家不一，统一写 Bearer）。
pub fn authorization_value(token: &StoredToken) -> String {
    authorization_value_for(token, false)
}

/// Formats `Bearer <token>`, preferring `id_token` when `use_id_token` is true and present.
pub fn authorization_value_for(token: &StoredToken, use_id_token: bool) -> String {
    if use_id_token
        && let Some(id_token) = token.id_token.as_deref()
        && !id_token.is_empty()
    {
        return format!("Bearer {id_token}");
    }
    format!("Bearer {}", token.access_token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn config(server: &MockServer, grant: OAuth2Grant) -> OAuth2Config {
        OAuth2Config {
            grant,
            token_url: format!("{}/token", server.uri()),
            auth_url: String::new(),
            client_id: "cid".into(),
            client_secret: "sec".into(),
            scope: "read".into(),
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

    #[tokio::test]
    async fn client_credentials_fetches_and_caches() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=client_credentials"))
            .and(body_string_contains("scope=read"))
            // cid:sec 的 Basic
            .and(header("authorization", "Basic Y2lkOnNlYw=="))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "AT1", "token_type": "bearer", "expires_in": 3600
            })))
            .expect(1)
            .mount(&server)
            .await;
        let store = TokenStore::default();
        let cfg = config(&server, OAuth2Grant::ClientCredentials);
        let t1 = ensure_token(&client(), &cfg, &store).await.unwrap();
        assert_eq!(t1.access_token, "AT1");
        assert!(t1.expires_at_ms.unwrap() > now_ms() + 3_000_000);
        // 第二次直接走缓存（expect(1) 在 server drop 时校验）
        let t2 = ensure_token(&client(), &cfg, &store).await.unwrap();
        assert_eq!(t2.access_token, "AT1");
        assert_eq!(authorization_value(&t2), "Bearer AT1");
    }

    #[tokio::test]
    async fn expired_token_is_refreshed_keeping_the_refresh_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains("refresh_token=RT"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "AT2", "expires_in": 60
            })))
            .expect(1)
            .mount(&server)
            .await;
        let store = TokenStore::default();
        let cfg = config(&server, OAuth2Grant::AuthorizationCode);
        store.put(
            &cfg.fingerprint(),
            StoredToken {
                access_token: "OLD".into(),
                refresh_token: Some("RT".into()),
                id_token: None,
                expires_at_ms: Some(now_ms() - 1),
                token_type: "Bearer".into(),
                scope: "read".into(),
            },
        );
        let token = ensure_token(&client(), &cfg, &store).await.unwrap();
        assert_eq!(token.access_token, "AT2");
        assert_eq!(token.refresh_token.as_deref(), Some("RT"));
        assert_eq!(store.get(&cfg.fingerprint()).unwrap().access_token, "AT2");
    }

    #[tokio::test]
    async fn refresh_failure_for_authorization_code_is_explicit_and_clears_cache() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_grant", "error_description": "refresh token expired"
            })))
            .mount(&server)
            .await;
        let store = TokenStore::default();
        let cfg = config(&server, OAuth2Grant::AuthorizationCode);
        store.put(
            &cfg.fingerprint(),
            StoredToken {
                access_token: "OLD".into(),
                refresh_token: Some("RT".into()),
                id_token: None,
                expires_at_ms: Some(now_ms() - 1),
                token_type: "Bearer".into(),
                scope: String::new(),
            },
        );
        let err = ensure_token(&client(), &cfg, &store).await.unwrap_err();
        assert_eq!(
            err,
            OAuthError::RefreshFailed("invalid_grant: refresh token expired".into())
        );
        assert!(store.get(&cfg.fingerprint()).is_none());
        // 再发：没有令牌了，提示去授权
        let err = ensure_token(&client(), &cfg, &store).await.unwrap_err();
        assert_eq!(err, OAuthError::NeedsAuthorization);
    }

    fn expired_with_refresh(rt: &str) -> StoredToken {
        StoredToken {
            access_token: "OLD".into(),
            refresh_token: Some(rt.into()),
            id_token: None,
            expires_at_ms: Some(now_ms() - 1),
            token_type: "Bearer".into(),
            scope: String::new(),
        }
    }

    #[tokio::test]
    async fn transient_refresh_failure_keeps_the_cached_refresh_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503).set_body_string("down"))
            .mount(&server)
            .await;
        let store = TokenStore::default();
        let cfg = config(&server, OAuth2Grant::AuthorizationCode);
        store.put(&cfg.fingerprint(), expired_with_refresh("RT"));
        let err = ensure_token(&client(), &cfg, &store).await.unwrap_err();
        assert!(matches!(err, OAuthError::RefreshFailed(_)), "{err:?}");
        // 服务端暂时不可用不代表 refresh_token 失效：留着下次再试
        assert_eq!(
            store
                .get(&cfg.fingerprint())
                .unwrap()
                .refresh_token
                .as_deref(),
            Some("RT")
        );
    }

    #[tokio::test]
    async fn concurrent_requests_refresh_only_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("refresh_token=RT"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({
                        "access_token": "AT2", "refresh_token": "RT2", "expires_in": 3600
                    }))
                    .set_delay(std::time::Duration::from_millis(200)),
            )
            .expect(1)
            .mount(&server)
            .await;
        let store = TokenStore::default();
        let cfg = config(&server, OAuth2Grant::AuthorizationCode);
        store.put(&cfg.fingerprint(), expired_with_refresh("RT"));
        let c = client();
        let (a, b) = tokio::join!(
            ensure_token(&c, &cfg, &store),
            ensure_token(&c, &cfg, &store)
        );
        assert_eq!(a.unwrap().access_token, "AT2");
        assert_eq!(b.unwrap().access_token, "AT2");
    }

    #[test]
    fn rejected_refresh_only_removes_the_token_it_used() {
        let store = TokenStore::default();
        store.put("fp", expired_with_refresh("NEW"));
        // 别处已经换上了新令牌：用旧 RT 的失败不能把它删掉
        store.remove_if_refresh_token("fp", "RT");
        assert!(store.get("fp").is_some());
        store.remove_if_refresh_token("fp", "NEW");
        assert!(store.get("fp").is_none());
    }

    #[tokio::test]
    async fn client_credentials_refetches_when_refresh_fails() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("grant_type=client_credentials"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/x-www-form-urlencoded")
                    .set_body_string("access_token=AT3&token_type=bearer"),
            )
            .mount(&server)
            .await;
        let store = TokenStore::default();
        let cfg = config(&server, OAuth2Grant::ClientCredentials);
        store.put(
            &cfg.fingerprint(),
            StoredToken {
                access_token: "OLD".into(),
                refresh_token: Some("RT".into()),
                id_token: None,
                expires_at_ms: Some(now_ms() - 1),
                token_type: "Bearer".into(),
                scope: String::new(),
            },
        );
        let token = ensure_token(&client(), &cfg, &store).await.unwrap();
        assert_eq!(token.access_token, "AT3");
        assert_eq!(token.expires_at_ms, None);
    }

    #[tokio::test]
    async fn token_endpoint_errors_are_reported() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("nope"))
            .mount(&server)
            .await;
        let cfg = config(&server, OAuth2Grant::ClientCredentials);
        let err = ensure_token(&client(), &cfg, &TokenStore::default())
            .await
            .unwrap_err();
        assert_eq!(err, OAuthError::TokenRequest("HTTP 401 nope".into()));
        let mut bad = cfg.clone();
        bad.token_url = String::new();
        assert!(matches!(
            ensure_token(&client(), &bad, &TokenStore::default()).await,
            Err(OAuthError::Config(_))
        ));
    }

    #[test]
    fn fingerprint_depends_on_grant_url_client_and_scope_only() {
        let base = OAuth2Config {
            grant: OAuth2Grant::ClientCredentials,
            token_url: "https://a/token".into(),
            auth_url: String::new(),
            client_id: "c".into(),
            client_secret: "s".into(),
            scope: "x".into(),
            redirect_port: 0,
            username: String::new(),
            password: String::new(),
            device_auth_url: String::new(),
            audience: String::new(),
            client_auth_in_body: false,
            use_id_token: false,
        };
        let mut other_secret = base.clone();
        other_secret.client_secret = "t".into();
        assert_eq!(base.fingerprint(), other_secret.fingerprint());
        let mut other_scope = base.clone();
        other_scope.scope = "y".into();
        assert_ne!(base.fingerprint(), other_scope.fingerprint());
        let mut other_grant = base.clone();
        other_grant.grant = OAuth2Grant::AuthorizationCode;
        assert_ne!(base.fingerprint(), other_grant.fingerprint());
        let mut other_audience = base.clone();
        other_audience.audience = "https://api.example.com".into();
        assert_ne!(base.fingerprint(), other_audience.fingerprint());
    }

    #[tokio::test]
    async fn password_grant_sends_credentials_audience_body_auth_and_id_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=password"))
            .and(body_string_contains("username=alice"))
            .and(body_string_contains("password=s3cr3t"))
            .and(body_string_contains("audience=https%3A%2F%2Fapi.example"))
            .and(body_string_contains("client_id=cid"))
            .and(body_string_contains("client_secret=sec"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "AT-PW",
                "id_token": "ID-JWT-123",
                "token_type": "Bearer",
                "expires_in": 3600
            })))
            .expect(1)
            .mount(&server)
            .await;

        let mut cfg = config(&server, OAuth2Grant::Password);
        cfg.username = "alice".into();
        cfg.password = "s3cr3t".into();
        cfg.audience = "https://api.example".into();
        cfg.client_auth_in_body = true;
        cfg.use_id_token = true;

        let store = TokenStore::default();
        let token = ensure_token(&client(), &cfg, &store).await.unwrap();
        assert_eq!(token.access_token, "AT-PW");
        assert_eq!(token.id_token.as_deref(), Some("ID-JWT-123"));
        assert_eq!(authorization_value(&token), "Bearer AT-PW");
        assert_eq!(authorization_value_for(&token, true), "Bearer ID-JWT-123");
        assert_eq!(authorization_value_for(&token, false), "Bearer AT-PW");
    }
}
