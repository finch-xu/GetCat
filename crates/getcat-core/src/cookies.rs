//! Cookie 罐：按「作用域」（当前环境的 id，没有环境时为 [`GLOBAL_SCOPE`]）各存一份。
//!
//! reqwest 的 cookie provider 是 client 级别的，切换环境不该重建 client，所以这里用一个
//! 共享的 [`SharedJar`] 挂到 client 上，由它按**当前激活**的作用域路由读写。请求发出与
//! 响应返回之间如果切换了环境，响应的 Set-Cookie 会落到新环境——这与「按当前环境」的
//! 心智一致，代价是极少数情况下 cookie 归错环境，用户可在 Cookie 抽屉里删掉。
//!
//! 落盘格式是自己定义的 [`CookieRecord`] 而不是 cookie_store 的 serde 格式：字段平直、
//! 便于界面编辑，也不受上游格式变化影响。会话 cookie（没有过期时间）同样保存——调试工具里
//! 重启后还要重新登录很烦；过期的在快照时丢掉。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use cookie_store::{CookieDomain, CookieExpiration, CookieStore, RawCookie};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use url::Url;

/// 没有激活环境时使用的作用域键。环境 id 是 ULID，不会与它冲突。
pub const GLOBAL_SCOPE: &str = "global";

/// 一条 cookie 的持久化 / 展示形式。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieRecord {
    pub name: String,
    #[serde(default)]
    pub value: String,
    /// 不带前导点的域名。
    pub domain: String,
    #[serde(default = "default_path")]
    pub path: String,
    /// true：只发给完全相同的主机（Set-Cookie 没有 Domain 属性）；false：也发给子域名。
    #[serde(default)]
    pub host_only: bool,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    /// 过期时间（Unix 毫秒）；None 表示会话 cookie。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<i64>,
}

fn default_path() -> String {
    "/".to_string()
}

impl CookieRecord {
    /// 界面上用来定位一条 cookie 的键（域名、路径、名称三者唯一确定一条）。
    pub fn key(&self) -> CookieKey {
        CookieKey {
            domain: self.domain.clone(),
            path: self.path.clone(),
            name: self.name.clone(),
        }
    }
}

impl CookieRecord {
    /// 过期时间的展示文本（UTC，精确到分钟）；会话 cookie 为 None。
    pub fn expires_label(&self) -> Option<String> {
        crate::model::utc_minute_label(self.expires_ms?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CookieKey {
    pub domain: String,
    pub path: String,
    pub name: String,
}

/// `cookies.json` 的内容：作用域 → cookie 列表。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieFile {
    #[serde(default)]
    pub jars: BTreeMap<String, Vec<CookieRecord>>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CookieError {
    #[error("Cookie name is empty")]
    EmptyName,
    #[error("Cookie domain is empty")]
    EmptyDomain,
    #[error("Invalid cookie: {0}")]
    Invalid(String),
}

struct State {
    jars: BTreeMap<String, CookieStore>,
    active: String,
    enabled: bool,
    /// 每次内容变化 +1；宿主据此判断要不要写盘。
    revision: u64,
}

impl State {
    fn jar_mut(&mut self, scope: &str) -> &mut CookieStore {
        self.jars.entry(scope.to_string()).or_default()
    }
}

/// 挂在 reqwest client 上的共享 cookie 罐。可 Clone（共享同一份状态）。
#[derive(Clone)]
pub struct SharedJar {
    state: Arc<Mutex<State>>,
    /// When set, this handle always reads and writes this scope instead of the shared active one.
    /// Lets a tab pinned to its own environment keep cookies apart from the global environment.
    pinned_scope: Option<String>,
    /// Optional per-client override of `State::enabled` (e.g. a request forcing cookies on even
    /// when workspace/global settings disabled cookies).
    enabled_override: Option<bool>,
}

impl Default for SharedJar {
    fn default() -> Self {
        SharedJar::new(CookieFile::default())
    }
}

impl SharedJar {
    /// 从落盘内容恢复；坏条目（例如域名不合法）跳过而不是让整个罐加载失败。
    pub fn new(file: CookieFile) -> SharedJar {
        SharedJar {
            state: Arc::new(Mutex::new(State {
                jars: build_jars(file),
                active: GLOBAL_SCOPE.to_string(),
                enabled: true,
                revision: 0,
            })),
            pinned_scope: None,
            enabled_override: None,
        }
    }

    /// A handle onto the same jar that is fixed to `scope` regardless of the active scope.
    /// Contents, revision and snapshots are shared with the original.
    pub fn pinned(&self, scope: &str) -> SharedJar {
        SharedJar {
            state: self.state.clone(),
            pinned_scope: Some(scope.to_string()),
            enabled_override: self.enabled_override,
        }
    }

    /// A handle onto the same jar with an explicit enabled/disabled override independent of the
    /// shared `set_enabled` toggle.
    pub fn with_enabled_override(&self, enabled: bool) -> SharedJar {
        SharedJar {
            state: self.state.clone(),
            pinned_scope: self.pinned_scope.clone(),
            enabled_override: Some(enabled),
        }
    }

    fn effective_scope<'a>(&'a self, state: &'a State) -> &'a str {
        self.pinned_scope.as_deref().unwrap_or(&state.active)
    }

    /// 用落盘内容整体替换（启动读取完成后调用；罐早已挂在 client 上，不能换实例）。
    /// 不改变修订号的「已保存」含义：调用方应把替换后的修订号当作已落盘。
    pub fn load(&self, file: CookieFile) {
        let jars = build_jars(file);
        let mut state = self.lock();
        state.jars = jars;
        state.revision += 1;
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // 锁里只做内存操作，不会 panic；真中毒了也照常用里面的数据
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 切换当前作用域（环境 id 或 [`GLOBAL_SCOPE`]）。
    pub fn set_scope(&self, scope: &str) {
        self.lock().active = scope.to_string();
    }

    pub fn scope(&self) -> String {
        let state = self.lock();
        self.effective_scope(&state).to_string()
    }

    /// 关闭后既不存也不发；已有内容保留。
    pub fn set_enabled(&self, enabled: bool) {
        self.lock().enabled = enabled;
    }

    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// 某个作用域里未过期的 cookie，按域名、路径、名称排序。
    pub fn list(&self, scope: &str) -> Vec<CookieRecord> {
        let state = self.lock();
        let mut out: Vec<CookieRecord> = state
            .jars
            .get(scope)
            .map(|jar| jar.iter_unexpired().map(to_record).collect())
            .unwrap_or_default();
        out.sort_by(|a, b| (&a.domain, &a.path, &a.name).cmp(&(&b.domain, &b.path, &b.name)));
        out
    }

    /// 新增或替换一条。`replacing` 是编辑前的键（改了名称 / 域名 / 路径时先删旧的）。
    pub fn upsert(
        &self,
        scope: &str,
        record: CookieRecord,
        replacing: Option<&CookieKey>,
    ) -> Result<(), CookieError> {
        let record = normalized(record)?;
        // 先在副本上试插，失败时不动原罐
        let mut state = self.lock();
        let jar = state.jar_mut(scope);
        let mut trial = CookieStore::new();
        insert_record(&mut trial, &record)?;
        if let Some(old) = replacing {
            jar.remove(&old.domain, &old.path, &old.name);
        }
        insert_record(jar, &record)?;
        state.revision += 1;
        Ok(())
    }

    pub fn remove(&self, scope: &str, key: &CookieKey) {
        let mut state = self.lock();
        let removed = state
            .jars
            .get_mut(scope)
            .and_then(|jar| jar.remove(&key.domain, &key.path, &key.name))
            .is_some();
        if removed {
            state.revision += 1;
        }
    }

    pub fn clear(&self, scope: &str) {
        let mut state = self.lock();
        if state.jars.remove(scope).is_some() {
            state.revision += 1;
        }
    }

    /// 删除不再存在的作用域（环境被删后它的 cookie 一并清掉）。
    pub fn retain_scopes(&self, keep: impl Fn(&str) -> bool) {
        let mut state = self.lock();
        let before = state.jars.len();
        state.jars.retain(|scope, _| keep(scope));
        if state.jars.len() != before {
            state.revision += 1;
        }
    }

    /// 落盘快照：丢掉过期的和空的作用域。
    pub fn snapshot(&self) -> CookieFile {
        let state = self.lock();
        let jars = state
            .jars
            .iter()
            .map(|(scope, jar)| {
                let mut records: Vec<CookieRecord> = jar.iter_unexpired().map(to_record).collect();
                records.sort_by(|a, b| {
                    (&a.domain, &a.path, &a.name).cmp(&(&b.domain, &b.path, &b.name))
                });
                (scope.clone(), records)
            })
            .filter(|(_, records)| !records.is_empty())
            .collect();
        CookieFile { jars }
    }
}

/// 把某个作用域里 `after` 相对 `base` 的变化（新增、改值、删除）应用到 `target`。
/// 集合运行器用：运行有自己的罐（作用域固定在开始时的环境），收到的 cookie 按条合并回应用的罐，
/// 运行期间用户在应用里对其它 cookie 的编辑不受影响。
pub fn apply_scope_changes(
    target: &SharedJar,
    scope: &str,
    base: &[CookieRecord],
    after: &[CookieRecord],
) {
    for record in after.iter().filter(|r| !base.contains(r)) {
        // 记录来自另一只罐，已经规范化过；插不进去（不该发生）就跳过这一条
        let _ = target.upsert(scope, record.clone(), None);
    }
    for gone in base
        .iter()
        .filter(|b| !after.iter().any(|a| a.key() == b.key()))
    {
        target.remove(scope, &gone.key());
    }
}

impl reqwest::cookie::CookieStore for SharedJar {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let mut state = self.lock();
        if !self.enabled_override.unwrap_or(state.enabled) {
            return;
        }
        let cookies: Vec<RawCookie<'static>> = cookie_headers
            .filter_map(|v| std::str::from_utf8(v.as_bytes()).ok())
            .filter_map(|s| RawCookie::parse(s.to_string()).ok())
            .collect();
        if cookies.is_empty() {
            return;
        }
        let scope = self.effective_scope(&state).to_string();
        state
            .jar_mut(&scope)
            .store_response_cookies(cookies.into_iter(), url);
        state.revision += 1;
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let state = self.lock();
        if !self.enabled_override.unwrap_or(state.enabled) {
            return None;
        }
        let jar = state.jars.get(self.effective_scope(&state))?;
        let mut value = String::new();
        for (name, val) in jar.get_request_values(url) {
            if !value.is_empty() {
                value.push_str("; ");
            }
            value.push_str(name);
            value.push('=');
            value.push_str(val);
        }
        if value.is_empty() {
            return None;
        }
        HeaderValue::from_str(&value).ok()
    }
}

fn build_jars(file: CookieFile) -> BTreeMap<String, CookieStore> {
    let mut jars = BTreeMap::new();
    for (scope, records) in file.jars {
        let mut store = CookieStore::new();
        for record in &records {
            if let Err(err) = insert_record(&mut store, record) {
                tracing::warn!(%err, name = %record.name, "skipping unreadable cookie");
            }
        }
        jars.insert(scope, store);
    }
    jars
}

fn normalized(mut record: CookieRecord) -> Result<CookieRecord, CookieError> {
    record.name = record.name.trim().to_string();
    record.domain = record
        .domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    record.path = record.path.trim().to_string();
    if record.path.is_empty() || !record.path.starts_with('/') {
        record.path = format!("/{}", record.path);
    }
    if record.name.is_empty() {
        return Err(CookieError::EmptyName);
    }
    if record.domain.is_empty() {
        return Err(CookieError::EmptyDomain);
    }
    Ok(record)
}

/// 把一条记录插进 cookie_store：伪造一个「来自该域名」的 https URL 当作来源。
fn insert_record(store: &mut CookieStore, record: &CookieRecord) -> Result<(), CookieError> {
    let url = Url::parse(&format!("https://{}{}", record.domain, record.path))
        .map_err(|e| CookieError::Invalid(e.to_string()))?;
    let mut builder = RawCookie::build((record.name.clone(), record.value.clone()))
        .path(record.path.clone())
        .secure(record.secure)
        .http_only(record.http_only);
    if !record.host_only {
        builder = builder.domain(record.domain.clone());
    }
    if let Some(ms) = record.expires_ms {
        let at = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
            .map_err(|e| CookieError::Invalid(e.to_string()))?;
        builder = builder.expires(at);
    }
    let raw = builder.build();
    store
        .insert_raw(&raw, &url)
        .map(|_| ())
        .map_err(|e| CookieError::Invalid(e.to_string()))
}

fn to_record(cookie: &cookie_store::Cookie<'static>) -> CookieRecord {
    let (domain, host_only) = match &cookie.domain {
        CookieDomain::HostOnly(d) => (d.clone(), true),
        CookieDomain::Suffix(d) => (d.clone(), false),
        CookieDomain::NotPresent | CookieDomain::Empty => (String::new(), true),
    };
    let expires_ms = match &cookie.expires {
        CookieExpiration::AtUtc(at) => {
            Some(i64::try_from(at.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX))
        }
        CookieExpiration::SessionEnd => None,
    };
    CookieRecord {
        name: cookie.name().to_string(),
        value: cookie.value().to_string(),
        domain,
        path: cookie.path.to_string(),
        host_only,
        secure: cookie.secure().unwrap_or(false),
        http_only: cookie.http_only().unwrap_or(false),
        expires_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::now_ms;
    use crate::store::codec::{decode, encode};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(jar: &SharedJar) -> reqwest::Client {
        reqwest::Client::builder()
            .cookie_provider(Arc::new(jar.clone()))
            .no_proxy()
            .build()
            .unwrap()
    }

    /// `/login` 下发 cookie；`/check` 只有带上 cookie 才 200，否则落到兜底的 404。
    async fn server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/login"))
            .respond_with(ResponseTemplate::new(200).insert_header("set-cookie", "sid=abc; Path=/"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/check"))
            .and(header("cookie", "sid=abc"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        server
    }

    fn record(name: &str, expires_ms: Option<i64>) -> CookieRecord {
        CookieRecord {
            name: name.into(),
            value: "v".into(),
            domain: "example.com".into(),
            path: "/".into(),
            host_only: true,
            secure: false,
            http_only: false,
            expires_ms,
        }
    }

    #[tokio::test]
    async fn pinned_handles_keep_their_own_scope() {
        let server = server().await;
        let jar = SharedJar::default();
        let pinned_a = jar.pinned("env-a");
        let pinned_b = jar.pinned("env-b");
        let client_a = client(&pinned_a);
        let client_b = client(&pinned_b);
        // The shared active scope is something else entirely and must not matter.
        jar.set_scope("global");

        let login = client_a
            .get(format!("{}/login", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), 200);
        let check = client_a
            .get(format!("{}/check", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(check.status(), 200, "the pinned scope sends its own cookie");
        let check = client_b
            .get(format!("{}/check", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(check.status(), 404, "another pinned scope sees nothing");

        assert_eq!(pinned_a.scope(), "env-a");
        assert_eq!(jar.scope(), "global");
        assert_eq!(jar.list("env-a").len(), 1);
        assert!(jar.list("global").is_empty());
        assert_eq!(
            jar.revision(),
            pinned_a.revision(),
            "pinned handles share the revision"
        );
        assert_eq!(jar.snapshot().jars.len(), 1);
    }

    #[tokio::test]
    async fn cookies_are_stored_and_sent_per_scope() {
        let server = server().await;
        let jar = SharedJar::default();
        let client = client(&jar);
        jar.set_scope("env-a");
        let login = client
            .get(format!("{}/login", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), 200);
        let check = client
            .get(format!("{}/check", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(check.status(), 200, "同一作用域应带上 cookie");

        jar.set_scope("env-b");
        let check = client
            .get(format!("{}/check", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(check.status(), 404, "另一作用域不能带上 env-a 的 cookie");
        assert_eq!(jar.list("env-a").len(), 1);
        assert!(jar.list("env-b").is_empty());

        jar.set_scope("env-a");
        let check = client
            .get(format!("{}/check", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(check.status(), 200);
    }

    #[tokio::test]
    async fn disabled_jar_neither_stores_nor_sends() {
        let server = server().await;
        let jar = SharedJar::default();
        let client = client(&jar);
        jar.set_enabled(false);
        client
            .get(format!("{}/login", server.uri()))
            .send()
            .await
            .unwrap();
        assert!(jar.list(GLOBAL_SCOPE).is_empty(), "关闭时不存");

        jar.set_enabled(true);
        client
            .get(format!("{}/login", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(jar.list(GLOBAL_SCOPE).len(), 1);
        jar.set_enabled(false);
        let check = client
            .get(format!("{}/check", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(check.status(), 404, "关闭时不发");
    }

    #[test]
    fn apply_scope_changes_merges_adds_updates_and_removals() {
        let record = |name: &str, value: &str| CookieRecord {
            name: name.into(),
            value: value.into(),
            domain: "example.com".into(),
            path: "/".into(),
            host_only: false,
            secure: false,
            http_only: false,
            expires_ms: None,
        };
        let target = SharedJar::default();
        target.upsert("s", record("keep", "1"), None).unwrap();
        target.upsert("s", record("old", "1"), None).unwrap();
        target.upsert("s", record("gone", "1"), None).unwrap();
        let base = vec![record("gone", "1"), record("old", "1")];
        let after = vec![record("new", "1"), record("old", "2")];
        apply_scope_changes(&target, "s", &base, &after);
        let names: Vec<_> = target
            .list("s")
            .into_iter()
            .map(|r| format!("{}={}", r.name, r.value))
            .collect();
        assert_eq!(names, ["keep=1", "new=1", "old=2"]);
    }

    #[test]
    fn jar_roundtrip_drops_expired() {
        let now = now_ms();
        let mut file = CookieFile::default();
        file.jars.insert(
            "env".into(),
            vec![
                record("live", Some(now + 3_600_000)),
                record("session", None),
                record("dead", Some(now - 1_000)),
            ],
        );
        file.jars
            .insert("empty".into(), vec![record("dead", Some(now - 1))]);
        let jar = SharedJar::new(file);
        let snapshot = jar.snapshot();
        let names: Vec<_> = snapshot.jars["env"]
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["live", "session"]);
        assert!(
            !snapshot.jars.contains_key("empty"),
            "只剩过期 cookie 的作用域不落盘"
        );

        let decoded: CookieFile = decode(&encode(&snapshot).unwrap()).unwrap();
        assert_eq!(decoded, snapshot);
        let live = &decoded.jars["env"][0];
        // 过期时间按秒精度保存（cookie 的 Expires 本来就是秒）
        assert_eq!(live.expires_ms.unwrap() / 1000, (now + 3_600_000) / 1000);
    }

    #[test]
    fn expires_label_is_utc_minutes() {
        assert_eq!(record("a", None).expires_label(), None);
        // 2024-01-02 03:04:05 UTC
        let r = record("a", Some(1_704_164_645_000));
        assert_eq!(r.expires_label().as_deref(), Some("2024-01-02 03:04 UTC"));
    }

    #[test]
    fn upsert_replace_and_remove_bump_revision() {
        let jar = SharedJar::default();
        let r0 = jar.revision();
        jar.upsert("s", record("a", None), None).unwrap();
        assert!(jar.revision() > r0);
        let old = jar.list("s")[0].key();
        let mut renamed = record("b", None);
        renamed.domain = ".Example.COM ".into();
        jar.upsert("s", renamed, Some(&old)).unwrap();
        let list = jar.list("s");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "b");
        assert_eq!(list[0].domain, "example.com");

        assert_eq!(
            jar.upsert("s", record(" ", None), None),
            Err(CookieError::EmptyName)
        );
        let r1 = jar.revision();
        jar.remove("s", &list[0].key());
        assert!(jar.list("s").is_empty());
        assert!(jar.revision() > r1);
    }

    #[test]
    fn suffix_cookie_matches_subdomains_only_when_not_host_only() {
        let jar = SharedJar::default();
        let mut wide = record("wide", None);
        wide.host_only = false;
        jar.upsert(GLOBAL_SCOPE, wide, None).unwrap();
        jar.upsert(GLOBAL_SCOPE, record("narrow", None), None)
            .unwrap();
        let sub = Url::parse("http://api.example.com/").unwrap();
        let header = reqwest::cookie::CookieStore::cookies(&jar, &sub).unwrap();
        assert_eq!(header.to_str().unwrap(), "wide=v");
    }
}
