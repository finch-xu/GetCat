//! OAuth 2.0：令牌获取（客户端凭证 / 授权码 + PKCE）、刷新与缓存。
//!
//! 发送带 OAuth 2.0 鉴权的请求时（见 [`crate::http::execute`]），先用 [`ensure_token`]
//! 拿到可用的访问令牌：缓存里有效就直接用；过期且有 refresh_token 就刷新；客户端凭证模式
//! 直接重新获取；授权码模式没有令牌时报 [`OAuthError::NeedsAuthorization`]，由用户在
//! 鉴权面板里点「获取令牌」走浏览器授权（[`crate::auth::oauth2_flow`]）。
//!
//! 令牌缓存按配置指纹（grant + token URL + client id + scope）存，落盘为 `oauth_tokens.json`。
//! 这是数据目录里的普通文件（0600），历史记录不含令牌——历史存的是原始草稿。

use std::collections::BTreeMap;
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
        })
    }

    /// 缓存键：同一授权服务器、同一客户端、同一 scope 共用令牌。
    pub fn fingerprint(&self) -> String {
        let grant = match self.grant {
            OAuth2Grant::ClientCredentials => "client_credentials",
            OAuth2Grant::AuthorizationCode => "authorization_code",
        };
        let raw = format!(
            "{grant}\n{}\n{}\n{}",
            self.token_url.trim(),
            self.client_id.trim(),
            self.scope.trim()
        );
        Sha256::digest(raw.as_bytes())
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect()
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
    let cached = store.get(&fingerprint);
    if let Some(token) = &cached
        && token.is_valid_at(now_ms())
    {
        return Ok(token.clone());
    }
    let refreshed = match cached.as_ref().and_then(|t| t.refresh_token.clone()) {
        Some(refresh_token) => Some(refresh(client, config, &refresh_token).await),
        None => None,
    };
    let token = match (refreshed, config.grant) {
        (Some(Ok(token)), _) => token,
        // 客户端凭证随时可以重新获取，刷新失败也不必打扰用户
        (_, OAuth2Grant::ClientCredentials) => fetch_client_credentials(client, config).await?,
        (Some(Err(err)), OAuth2Grant::AuthorizationCode) => {
            store.remove(&fingerprint);
            return Err(match err {
                OAuthError::TokenRequest(detail) => OAuthError::RefreshFailed(detail),
                other => other,
            });
        }
        (None, OAuth2Grant::AuthorizationCode) => return Err(OAuthError::NeedsAuthorization),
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
    token_request(client, config, form, None).await
}

pub async fn refresh(
    client: &Client,
    config: &OAuth2Config,
    refresh_token: &str,
) -> Result<StoredToken, OAuthError> {
    let form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.to_string()),
    ];
    token_request(client, config, form, Some(refresh_token)).await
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
    token_request(client, config, form, None).await
}

/// 向令牌端点发表单请求。有 client secret 时用 HTTP Basic 认证客户端（RFC 6749 §2.3.1 推荐），
/// 没有（公共客户端）时把 client_id 放进表单。
async fn token_request(
    client: &Client,
    config: &OAuth2Config,
    mut form: Vec<(&'static str, String)>,
    previous_refresh: Option<&str>,
) -> Result<StoredToken, OAuthError> {
    validate(config)?;
    let secret = config.client_secret.trim();
    let mut builder = client
        .post(config.token_url.trim())
        .header(reqwest::header::ACCEPT, "application/json");
    if secret.is_empty() {
        form.push(("client_id", config.client_id.trim().to_string()));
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
        return Err(OAuthError::TokenRequest(detail));
    }
    let expires_at_ms = get("expires_in")
        .and_then(|v| v.parse::<i64>().ok())
        .map(|secs| now_ms() + secs.saturating_mul(1000));
    Ok(StoredToken {
        access_token: get("access_token").unwrap_or_default(),
        // 刷新响应可以不带新的 refresh_token，此时沿用旧的（RFC 6749 §6）
        refresh_token: get("refresh_token").or_else(|| previous_refresh.map(str::to_string)),
        expires_at_ms,
        token_type: get("token_type").unwrap_or_else(|| "Bearer".into()),
        scope: get("scope").unwrap_or_else(|| config.scope.trim().to_string()),
    })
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
    }
}
