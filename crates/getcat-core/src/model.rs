//! 领域模型：描述"一个具体的请求实例"与"一次响应的元数据"。

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};

use crate::tls::CertificateInfo;
use crate::vars::VarContext;

/// 已保存请求与 Tab 的标识；26 字符 Crockford Base32 字符串落盘。ulid 3.0 的构造函数是 `Ulid::generate()`。
pub use crate::dock_layout::SavedDockNode;
pub use ulid::Ulid;

/// Tab 的稳定标识：作为草稿文件名持久化，重启后不变。
pub type TabId = Ulid;

/// 当前 Unix 毫秒时间戳（系统时钟早于 1970 时返回 0）。
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Unix 毫秒 → `YYYY-MM-DD HH:MM UTC`（界面上展示过期时间用）；超出范围时为 None。
pub fn utc_minute_label(ms: i64) -> Option<String> {
    let at = time::OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute()
    ))
}

/// Unix 毫秒 → `YYYY-MM-DD HH:MM:SS UTC`（历史记录的精确时间提示）；超出范围时为 None。
pub fn utc_second_label(ms: i64) -> Option<String> {
    let at = time::OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    ))
}

/// Unix 毫秒 → UTC 的 `(年, 月, 日)`；超出范围时为 None。
pub fn utc_ymd(ms: i64) -> Option<(i32, u8, u8)> {
    let at = time::OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).ok()?;
    Some((at.year(), u8::from(at.month()), at.day()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    #[default]
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
}

impl Method {
    pub const ALL: [Method; 7] = [
        Method::Get,
        Method::Post,
        Method::Put,
        Method::Patch,
        Method::Delete,
        Method::Head,
        Method::Options,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
            Method::Head => "HEAD",
            Method::Options => "OPTIONS",
        }
    }

    /// 标签栏角标用的缩写：那里的空间比侧栏的 method 列还紧，
    /// 只有 DELETE / OPTIONS 需要收，其余原样返回。
    pub fn short(self) -> &'static str {
        match self {
            Method::Delete => "DEL",
            Method::Options => "OPT",
            other => other.as_str(),
        }
    }

    pub fn parse(s: &str) -> Option<Method> {
        Method::ALL
            .into_iter()
            .find(|m| m.as_str().eq_ignore_ascii_case(s.trim()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
    pub enabled: bool,
    /// 备注，不参与发送；空串不落盘。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl KeyValue {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            enabled: true,
            description: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RawFormat {
    Json,
    Text,
    Xml,
}

impl RawFormat {
    pub const ALL: [RawFormat; 3] = [RawFormat::Json, RawFormat::Text, RawFormat::Xml];

    /// `ALL` 里的下标，就是格式分段控件上的位置（与 `BodyMode::index` 对称）。
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|f| *f == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(RawFormat::Json)
    }

    pub fn content_type(self) -> &'static str {
        match self {
            RawFormat::Json => "application/json",
            RawFormat::Text => "text/plain",
            RawFormat::Xml => "application/xml",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RawFormat::Json => "JSON",
            RawFormat::Text => "Text",
            RawFormat::Xml => "XML",
        }
    }

    /// gpui-component 编辑器使用的语言 id（XML 复用 html 语法高亮）。
    pub fn editor_language(self) -> &'static str {
        match self {
            RawFormat::Json => "json",
            RawFormat::Text => "text",
            RawFormat::Xml => "html",
        }
    }
}

/// multipart/form-data 字段的值：文本或文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FormValue {
    Text {
        value: String,
    },
    /// 只存路径；`content_type` 为 None 表示发送时按扩展名猜（`http::guess_content_type`）。
    File {
        path: PathBuf,
        #[serde(default)]
        content_type: Option<String>,
    },
}

impl Default for FormValue {
    fn default() -> Self {
        FormValue::Text {
            value: String::new(),
        }
    }
}

/// multipart/form-data 的一个字段。文件只可能出现在这里，Header / Query / urlencoded 用 `KeyValue`。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FormField {
    pub key: String,
    pub enabled: bool,
    /// 备注，不参与发送；空串不落盘。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub value: FormValue,
}

impl FormField {
    pub fn text(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            enabled: true,
            description: String::new(),
            value: FormValue::Text {
                value: value.into(),
            },
        }
    }

    pub fn file(key: impl Into<String>, path: PathBuf) -> Self {
        Self {
            key: key.into(),
            enabled: true,
            description: String::new(),
            value: FormValue::File {
                path,
                content_type: None,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BodyKind {
    #[default]
    None,
    Raw {
        format: RawFormat,
        text: String,
    },
    /// multipart/form-data：字段可为文本或文件。
    FormData {
        fields: Vec<FormField>,
    },
    FormUrlEncoded {
        fields: Vec<KeyValue>,
    },
    /// 整个请求体就是一个文件（Postman 的 binary）。旧文件写的是 `"kind":"file"`，读入后再保存为 `binary`。
    #[serde(alias = "file")]
    Binary {
        path: PathBuf,
        content_type: Option<String>,
    },
    /// GraphQL：发送时编码成 `{"query": …, "variables": …, "operationName": …}` 的 JSON。`variables` 存原文
    /// （编辑器里的 JSON 文本，可空），发送前才解析，非法时报错而不是悄悄丢掉。
    #[serde(rename = "graphql")]
    GraphQl {
        #[serde(default)]
        query: String,
        #[serde(default)]
        variables: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        operation_name: String,
    },
}

/// 一个变量：全局 / 分类 / 环境三层共用这一个形状（spec「变量与替换」）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variable {
    /// 缺字段按空串读（空 key 不参与替换），免得一行坏数据让整个 variables.json 被隔离。
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 敏感值：界面掩码显示；仍明文落盘（数据目录文件固定 0600）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// 备注，不参与替换；空串不落盘。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl std::fmt::Debug for Variable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shown_value = if self.secret {
            redact_secret(&self.value)
        } else {
            self.value.as_str()
        };
        f.debug_struct("Variable")
            .field("key", &self.key)
            .field("value", &shown_value)
            .field("enabled", &self.enabled)
            .field("secret", &self.secret)
            .field("description", &self.description)
            .finish()
    }
}

impl Variable {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            enabled: true,
            secret: false,
            description: String::new(),
        }
    }
}

/// Maximum depth when walking environment inheritance chains (`parent_id` links).
pub const MAX_ENV_INHERIT_DEPTH: usize = 8;

/// 一个环境（开发 / 测试 / 生产 …）；同一时间只有一个激活。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    /// 缺字段时生成新 id（与 `name` 的默认值一样，是为了不让一个坏条目隔离整个 variables.json）。
    #[serde(default = "Ulid::generate")]
    pub id: Ulid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub variables: Vec<Variable>,
    /// Optional badge color (e.g. `#EF4444` for production).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Production guard: prompts before sending mutating HTTP methods when active.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    /// Optional parent environment whose variables are inherited (child overrides parent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<Ulid>,
}

impl Environment {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Ulid::generate(),
            name: name.into(),
            variables: Vec::new(),
            color: None,
            protected: false,
            parent_id: None,
        }
    }
}

/// 变量的作用域；`ALL` 的顺序就是界面上下拉框的顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VarScope {
    Global,
    Environment,
    /// 请求所在的（直接）文件夹。落盘名沿用旧版的 `"group"`：旧版本读到它不会报错隔离整个请求文件。
    #[serde(rename = "group")]
    Folder,
}

impl VarScope {
    pub const ALL: [VarScope; 3] = [VarScope::Global, VarScope::Environment, VarScope::Folder];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(VarScope::Global)
    }
}

/// Scope key identifying where a host-restricted team secret lives inside [`VariableSets`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretScope {
    Global,
    Environment(Ulid),
    Folder(Ulid),
}

/// A team secret temporarily omitted from a request-scoped [`VariableSets`] because the target
/// host did not match its `allowed_hosts`, preserved so it can be restored for subsequent requests
/// in a collection run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrippedSecret {
    pub scope: SecretScope,
    pub var: Variable,
}

/// Runtime-only host allowlists attached to decrypted team secrets by
/// [`crate::vars::compose_effective_variables`]. Never serialized to disk (`#[serde(skip)]`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretHostRules {
    pub globals: BTreeMap<String, Vec<String>>,
    pub environments: BTreeMap<Ulid, BTreeMap<String, Vec<String>>>,
    pub folders: BTreeMap<Ulid, BTreeMap<String, Vec<String>>>,
}

impl SecretHostRules {
    pub const fn new() -> Self {
        Self {
            globals: BTreeMap::new(),
            environments: BTreeMap::new(),
            folders: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.globals.is_empty() && self.environments.is_empty() && self.folders.is_empty()
    }
}

/// Result of [`VariableSets::filter_for_target_url`].
#[derive(Debug, Clone)]
pub struct ScopedVariableSets {
    /// Request-scoped [`VariableSets`] with disallowed host-restricted secrets removed.
    pub sets: VariableSets,
    /// `(key, allowed_hosts)` rules of host-restricted secrets that matched the target URL and are
    /// visible in the active scope, used for post-script redirect verification.
    pub exposed_rules: Vec<(String, Vec<String>)>,
    /// Omitted secret entries preserved so multi-request runners can restore them after mutations.
    pub stripped: Vec<StrippedSecret>,
}

/// Normalizes a raw target URL before host-allowlist checking.
///
/// Leaves URLs containing unresolved `{{...}}` templates or empty strings untouched so URL parsing
/// fails closed. Prepends `https://` for schemeless host URLs (e.g. `api.company.com/v1`),
/// matching `http::prepare`'s default scheme behavior.
pub fn normalize_url_for_host_check(raw: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("{{") || trimmed.contains("://") {
        return std::borrow::Cow::Borrowed(trimmed);
    }
    std::borrow::Cow::Owned(format!("https://{trimmed}"))
}

/// 全部变量（`variables.json`）：全局一层、若干环境、按文件夹 id 挂的文件夹变量。
///
/// 文件夹本身在 `collections.json`；删除文件夹时由 app 层调 [`Self::remove_folder`] 联动。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VariableSets {
    #[serde(default)]
    pub globals: Vec<Variable>,
    #[serde(default)]
    pub environments: Vec<Environment>,
    #[serde(default)]
    pub active_environment: Option<Ulid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folders: BTreeMap<Ulid, Vec<Variable>>,
    /// 旧版按分类名挂的变量：只读，启动迁移（[`crate::folders::migrate`]）后清空，不再写出。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, Vec<Variable>>,
    /// Runtime-only host allowlists for decrypted team secrets; never serialized to disk.
    #[serde(skip)]
    pub secret_host_rules: SecretHostRules,
}

impl VariableSets {
    pub fn active_env(&self) -> Option<&Environment> {
        let id = self.active_environment?;
        self.environments.iter().find(|e| e.id == id)
    }

    pub fn active_env_mut(&mut self) -> Option<&mut Environment> {
        let id = self.active_environment?;
        self.environments.iter_mut().find(|e| e.id == id)
    }

    /// Returns a clone with all variables subject to a non-empty `allowed_hosts` rule removed.
    /// Used to resolve URL templates (e.g. `{{base_url}}/v1`) before enforcing host allowlists.
    pub fn without_host_restricted_secrets(&self) -> Self {
        let mut out = self.clone();
        if out.secret_host_rules.is_empty() {
            return out;
        }
        let rules = std::mem::take(&mut out.secret_host_rules);
        if !rules.globals.is_empty() {
            out.globals.retain(|v| !rules.globals.contains_key(&v.key));
        }
        for env in &mut out.environments {
            if let Some(env_rules) = rules.environments.get(&env.id) {
                env.variables.retain(|v| !env_rules.contains_key(&v.key));
            }
        }
        for (folder_id, vars) in &mut out.folders {
            if let Some(folder_rules) = rules.folders.get(folder_id) {
                vars.retain(|v| !folder_rules.contains_key(&v.key));
            }
        }
        out
    }

    /// Filters host-restricted team secrets for a single target URL.
    ///
    /// Returns:
    /// 1. A request-scoped [`VariableSets`] with disallowed host-restricted secrets removed.
    /// 2. The `(key, allowed_hosts)` rules of host-restricted secrets that matched `target_url`
    ///    and are visible in `(chain, env_id)`, for post-script redirect verification.
    /// 3. The stripped secret entries so callers can restore them after committing variable
    ///    mutations in multi-request runners.
    pub fn filter_for_target_url(
        &self,
        target_url: &str,
        chain: &[Ulid],
        env_id: Option<Ulid>,
    ) -> ScopedVariableSets {
        if self.secret_host_rules.is_empty() {
            return ScopedVariableSets {
                sets: self.clone(),
                exposed_rules: Vec::new(),
                stripped: Vec::new(),
            };
        }
        let normalized = normalize_url_for_host_check(target_url);
        let active_env_ids: Vec<Ulid> = self.env_chain(env_id).into_iter().map(|e| e.id).collect();
        let mut out = self.clone();
        let mut exposed = Vec::new();
        let mut stripped = Vec::new();

        let mut filter_vec = |vars: &mut Vec<Variable>,
                              rules: Option<&BTreeMap<String, Vec<String>>>,
                              scope: SecretScope,
                              scope_is_active: bool| {
            let Some(rules) = rules else {
                return;
            };
            let mut kept = Vec::with_capacity(vars.len());
            for var in vars.drain(..) {
                if let Some(allowed) = rules.get(&var.key)
                    && !allowed.is_empty()
                {
                    if crate::crypto::vault::host_allowed_for_url(allowed, &normalized) {
                        if scope_is_active && var.enabled {
                            exposed.push((var.key.clone(), allowed.clone()));
                        }
                        kept.push(var);
                    } else {
                        stripped.push(StrippedSecret {
                            scope: scope.clone(),
                            var,
                        });
                    }
                } else {
                    kept.push(var);
                }
            }
            *vars = kept;
        };

        filter_vec(
            &mut out.globals,
            (!self.secret_host_rules.globals.is_empty()).then_some(&self.secret_host_rules.globals),
            SecretScope::Global,
            true,
        );
        for env in &mut out.environments {
            let active = active_env_ids.contains(&env.id);
            filter_vec(
                &mut env.variables,
                self.secret_host_rules.environments.get(&env.id),
                SecretScope::Environment(env.id),
                active,
            );
        }
        for (folder_id, vars) in &mut out.folders {
            let active = chain.contains(folder_id);
            filter_vec(
                vars,
                self.secret_host_rules.folders.get(folder_id),
                SecretScope::Folder(*folder_id),
                active,
            );
        }

        ScopedVariableSets {
            sets: out,
            exposed_rules: exposed,
            stripped,
        }
    }

    /// Restores host-restricted team secrets previously omitted by [`Self::filter_for_target_url`],
    /// unless a pre-op or pre-script explicitly wrote a new enabled value for that scope and key.
    pub fn restore_stripped_secrets(&mut self, stripped: Vec<StrippedSecret>) {
        for item in stripped {
            let list = match item.scope {
                SecretScope::Global => Some(&mut self.globals),
                SecretScope::Environment(id) => self
                    .environments
                    .iter_mut()
                    .find(|e| e.id == id)
                    .map(|e| &mut e.variables),
                SecretScope::Folder(id) => Some(self.folders.entry(id).or_default()),
            };
            if let Some(list) = list
                && !list.iter().any(|v| v.enabled && v.key == item.var.key)
            {
                list.push(item.var);
            }
        }
    }

    /// Looks up an environment by id; `None` or a dangling id yields `None`.
    pub fn env(&self, id: Option<Ulid>) -> Option<&Environment> {
        let id = id?;
        self.environments.iter().find(|e| e.id == id)
    }

    pub fn env_mut(&mut self, id: Option<Ulid>) -> Option<&mut Environment> {
        let id = id?;
        self.environments.iter_mut().find(|e| e.id == id)
    }

    /// 某个文件夹自己的变量（不含祖先）；没有时是空切片。
    pub fn folder_vars(&self, id: Ulid) -> &[Variable] {
        self.folders.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Walks ancestor environments from root parent down to `env_id` (inclusive),
    /// guarding against cycles and capping the chain at [`MAX_ENV_INHERIT_DEPTH`].
    ///
    /// Dangling `parent_id` pointers terminate the walk cleanly. Returns an empty vector
    /// when `env_id` is `None` or not present in `self.environments`.
    pub fn env_chain(&self, env_id: Option<Ulid>) -> Vec<&Environment> {
        let mut chain = Vec::new();
        let mut visited = Vec::new();
        let mut cur = env_id;
        while let Some(id) = cur {
            if chain.len() >= MAX_ENV_INHERIT_DEPTH || visited.contains(&id) {
                break;
            }
            let Some(env) = self.env(Some(id)) else {
                break;
            };
            visited.push(id);
            chain.push(env);
            cur = env.parent_id;
        }
        chain.reverse();
        chain
    }

    /// Returns `true` if setting `child_id.parent_id = Some(parent_id)` would introduce a cycle.
    pub fn would_create_env_cycle(&self, child_id: Ulid, parent_id: Ulid) -> bool {
        if child_id == parent_id {
            return true;
        }
        let mut visited = Vec::new();
        let mut cur = Some(parent_id);
        while let Some(id) = cur {
            if id == child_id {
                return true;
            }
            if visited.contains(&id) {
                break;
            }
            visited.push(id);
            cur = self.env(Some(id)).and_then(|e| e.parent_id);
        }
        false
    }

    /// Returns the name of the first protected environment in `env_id`'s inheritance chain
    /// (checking child first, then ancestors), if any.
    pub fn protected_env_name(&self, env_id: Option<Ulid>) -> Option<&str> {
        self.env_chain(env_id)
            .into_iter()
            .rev()
            .find(|e| e.protected)
            .map(|e| e.name.as_str())
    }

    /// Returns `true` if `env_id` or any of its inherited parent environments is protected.
    pub fn is_env_protected(&self, env_id: Option<Ulid>) -> bool {
        self.protected_env_name(env_id).is_some()
    }

    /// 替换用的分层上下文：全局 + `chain`（根 → 叶）上每个文件夹 + 激活环境（根父环境 → 子环境）。
    pub fn context(&self, chain: &[Ulid]) -> VarContext<'_> {
        self.context_for_env(chain, self.active_environment)
    }

    /// Same as [`Self::context`], but the environment is chosen by the caller (each tab may pin
    /// its own environment). Ancestor environments are layered root-parent -> child so child
    /// environment variables override parent ones, and both override folders and globals.
    pub fn context_for_env(&self, chain: &[Ulid], env_id: Option<Ulid>) -> VarContext<'_> {
        let envs: Vec<&[Variable]> = self
            .env_chain(env_id)
            .into_iter()
            .map(|e| e.variables.as_slice())
            .collect();
        let folders: Vec<&[Variable]> = chain.iter().map(|id| self.folder_vars(*id)).collect();
        VarContext::new_with_envs(&self.globals, &folders, &envs)
    }

    /// 某个作用域的可写变量表；作用域不可用（没激活环境 / 请求未归类）时为 None。
    /// `folder` 是请求的直接文件夹。
    pub fn scope_vars_mut(
        &mut self,
        scope: VarScope,
        folder: Option<Ulid>,
    ) -> Option<&mut Vec<Variable>> {
        self.scope_vars_mut_for_env(scope, folder, self.active_environment)
    }

    /// Same as [`Self::scope_vars_mut`]; the environment scope targets `env_id`.
    pub fn scope_vars_mut_for_env(
        &mut self,
        scope: VarScope,
        folder: Option<Ulid>,
        env_id: Option<Ulid>,
    ) -> Option<&mut Vec<Variable>> {
        match scope {
            VarScope::Global => Some(&mut self.globals),
            VarScope::Environment => self.env_mut(env_id).map(|e| &mut e.variables),
            VarScope::Folder => folder.map(|id| self.folders.entry(id).or_default()),
        }
    }

    /// 写一个变量，写到替换真正会读的那一行（`VarContext` 读同层第一条**启用**的同名行）：
    /// - 有启用的同名行：改第一条启用行的值；
    /// - 只有禁用的同名行：改第一条的值并把它重新启用；
    /// - 都没有：追加。
    ///
    /// 改值时保留 secret / description。返回 false 表示作用域不可用，什么都没写。
    pub fn set_var(
        &mut self,
        scope: VarScope,
        folder: Option<Ulid>,
        key: &str,
        value: &str,
    ) -> bool {
        self.set_var_for_env(scope, folder, self.active_environment, key, value)
    }

    /// Same as [`Self::set_var`]; the environment scope writes into `env_id`.
    pub fn set_var_for_env(
        &mut self,
        scope: VarScope,
        folder: Option<Ulid>,
        env_id: Option<Ulid>,
        key: &str,
        value: &str,
    ) -> bool {
        let Some(vars) = self.scope_vars_mut_for_env(scope, folder, env_id) else {
            return false;
        };
        let target = vars
            .iter()
            .position(|v| v.enabled && v.key == key)
            .or_else(|| vars.iter().position(|v| v.key == key));
        match target {
            Some(ix) => {
                let v = &mut vars[ix];
                v.value = value.to_string();
                v.enabled = true;
            }
            None => vars.push(Variable::new(key, value)),
        }
        true
    }

    /// Removes all variables named `key` in the given scope; returns `false` if the scope is
    /// unavailable (e.g. no active environment or no folder).
    pub fn unset_var_for_env(
        &mut self,
        scope: VarScope,
        folder: Option<Ulid>,
        env_id: Option<Ulid>,
        key: &str,
    ) -> bool {
        let Some(vars) = self.scope_vars_mut_for_env(scope, folder, env_id) else {
            return false;
        };
        vars.retain(|v| v.key != key);
        true
    }

    /// 删除文件夹时一并删掉它的变量。
    pub fn remove_folder(&mut self, id: Ulid) {
        self.folders.remove(&id);
    }

    /// 不与现有环境重名的名字：`base`、`base 2`、`base 3` …
    pub fn unique_env_name(&self, base: &str) -> String {
        let taken = |n: &str| self.environments.iter().any(|e| e.name == n);
        if !taken(base) {
            return base.to_string();
        }
        (2..)
            .map(|i| format!("{base} {i}"))
            .find(|n| !taken(n))
            .expect("unbounded counter")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreOpKind {
    /// 把一个值写进变量；值本身先做 `{{}}` 替换，所以能写 `{{$timestamp}}`。
    SetVariable {
        scope: VarScope,
        key: String,
        #[serde(default)]
        value: String,
    },
}

/// 前置操作：发送前依次执行。与 [`PostOp`] 同形（`enabled` + 平铺的 `kind` tag），
/// 落盘形如 `{"enabled":true,"kind":"set_variable","scope":"global","key":"a","value":"1"}`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreOp {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub kind: PreOpKind,
}

/// 后置操作读取响应的哪一部分。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResponseSource {
    Status,
    /// 响应头，名字不区分大小写；多值取第一个。
    Header {
        name: String,
    },
    /// JSON 路径子集 `a.b[0].c`，可带前导 `$.`。
    JsonPath {
        path: String,
    },
    /// Response duration in milliseconds (integer string).
    DurationMs,
    /// Full UTF-8 response body text (up to `OPS_JSON_MAX_BYTES`).
    BodyText,
    /// Cookie value parsed from `Set-Cookie` response headers (case-insensitive name lookup).
    Cookie {
        name: String,
    },
    /// Regular expression match over UTF-8 response body text, extracting capture `group`.
    Regex {
        pattern: String,
        #[serde(default)]
        group: usize,
    },
    /// XPath expression evaluated over an XML response body.
    #[serde(rename = "xpath", alias = "x_path")]
    XPath {
        path: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssertOp {
    Equals,
    NotEquals,
    Contains,
    NotContains,
    MatchesRegex,
    LessThan,
    LessThanOrEqual,
    GreaterThan,
    GreaterThanOrEqual,
    Exists,
    JsonSchema,
}

impl AssertOp {
    pub const ALL: [AssertOp; 11] = [
        AssertOp::Equals,
        AssertOp::NotEquals,
        AssertOp::Contains,
        AssertOp::NotContains,
        AssertOp::MatchesRegex,
        AssertOp::LessThan,
        AssertOp::LessThanOrEqual,
        AssertOp::GreaterThan,
        AssertOp::GreaterThanOrEqual,
        AssertOp::Exists,
        AssertOp::JsonSchema,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|o| *o == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(AssertOp::Equals)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PostOpKind {
    /// 把响应的一部分写进变量。
    Extract {
        scope: VarScope,
        key: String,
        source: ResponseSource,
    },
    /// 断言；`expected` 在发送时做 `{{}}` 替换。
    Assert {
        subject: ResponseSource,
        op: AssertOp,
        #[serde(default)]
        expected: String,
    },
}

/// Optional JavaScript pre-request or post-response script attached to a request or folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptSlot {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub code: String,
}

impl Default for ScriptSlot {
    fn default() -> Self {
        Self {
            enabled: true,
            code: String::new(),
        }
    }
}

impl ScriptSlot {
    pub fn is_empty(&self) -> bool {
        self.code.trim().is_empty()
    }

    pub fn is_active(&self) -> bool {
        self.enabled && !self.code.trim().is_empty()
    }
}

/// 后置操作：响应完成后在后台线程执行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostOp {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub kind: PostOpKind,
}

/// API Key 注入位置：请求头、查询参数或 Cookie。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyLocation {
    #[default]
    Header,
    Query,
    Cookie,
}

impl ApiKeyLocation {
    pub const ALL: [ApiKeyLocation; 3] = [
        ApiKeyLocation::Header,
        ApiKeyLocation::Query,
        ApiKeyLocation::Cookie,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|l| *l == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(ApiKeyLocation::Header)
    }
}

/// Signing algorithm for dynamic JWT Bearer authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum JwtAlgorithm {
    #[default]
    #[serde(rename = "HS256")]
    Hs256,
    #[serde(rename = "HS384")]
    Hs384,
    #[serde(rename = "HS512")]
    Hs512,
    #[serde(rename = "RS256")]
    Rs256,
    #[serde(rename = "ES256")]
    Es256,
    #[serde(rename = "EdDSA")]
    EdDsa,
}

impl JwtAlgorithm {
    pub const ALL: [JwtAlgorithm; 6] = [
        JwtAlgorithm::Hs256,
        JwtAlgorithm::Hs384,
        JwtAlgorithm::Hs512,
        JwtAlgorithm::Rs256,
        JwtAlgorithm::Es256,
        JwtAlgorithm::EdDsa,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            JwtAlgorithm::Hs256 => "HS256",
            JwtAlgorithm::Hs384 => "HS384",
            JwtAlgorithm::Hs512 => "HS512",
            JwtAlgorithm::Rs256 => "RS256",
            JwtAlgorithm::Es256 => "ES256",
            JwtAlgorithm::EdDsa => "EdDSA",
        }
    }

    pub const fn is_asymmetric(self) -> bool {
        matches!(
            self,
            JwtAlgorithm::Rs256 | JwtAlgorithm::Es256 | JwtAlgorithm::EdDsa
        )
    }
}

fn default_jwt_header_prefix() -> String {
    "Bearer".to_string()
}

pub(crate) fn redact_secret(value: &str) -> &'static str {
    if value.is_empty() { "" } else { "<redacted>" }
}

/// 请求级鉴权配置：独立于手写 Headers，发送与代码生成时统一由 `http::prepare` 注入
/// （且不覆盖用户在 Headers 里显式手写的同名头）。所有字符串字段都支持 `{{var}}` 替换。
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthConfig {
    /// 沿文件夹祖先链继承最近一个非继承的鉴权；都没有则等同 `None`。新请求的默认值。
    /// 序列化时省略（见 `RequestDraft.auth`），旧版本读到缺省字段按 `None` 处理，不会因未知变体隔离文件。
    #[default]
    Inherit,
    None,
    Bearer {
        #[serde(default)]
        token: String,
    },
    Basic {
        #[serde(default)]
        username: String,
        #[serde(default)]
        password: String,
    },
    ApiKey {
        #[serde(default)]
        key: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        location: ApiKeyLocation,
    },
    /// HTTP Digest（RFC 7616）：先不带凭据发出，收到 401 challenge 后算出应答重发一次。
    Digest {
        #[serde(default)]
        username: String,
        #[serde(default)]
        password: String,
    },
    /// AWS Signature V4：发送前对最终请求签名。
    AwsSigV4 {
        #[serde(default)]
        access_key: String,
        #[serde(default)]
        secret_key: String,
        #[serde(default)]
        session_token: String,
        #[serde(default)]
        region: String,
        #[serde(default)]
        service: String,
    },
    /// OAuth 2.0：发送前取得访问令牌（缓存 / 刷新 / 客户端凭证获取），以 Bearer 发出。
    OAuth2 {
        #[serde(default)]
        grant: OAuth2Grant,
        #[serde(default)]
        token_url: String,
        /// 授权码模式的授权端点。
        #[serde(default)]
        auth_url: String,
        #[serde(default)]
        client_id: String,
        #[serde(default)]
        client_secret: String,
        #[serde(default)]
        scope: String,
        /// 授权码模式回调监听端口；0 表示随机。
        #[serde(default)]
        redirect_port: u16,
        /// Username for Resource Owner Password Credentials (ROPC) grant.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        username: String,
        /// Password for Resource Owner Password Credentials (ROPC) grant.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        password: String,
        /// Device authorization endpoint URL for RFC 8628 Device Code grant.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        device_auth_url: String,
        /// Optional OAuth 2.0 `audience` parameter (e.g. Auth0).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        audience: String,
        /// Send `client_id` & `client_secret` in the form body instead of HTTP Basic Auth.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        client_auth_in_body: bool,
        /// Use `id_token` (OIDC) instead of `access_token` in the Authorization header when available.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        use_id_token: bool,
    },
    /// Dynamic JWT Bearer: signs a JSON claims payload at send time.
    JwtBearer {
        #[serde(default)]
        algorithm: JwtAlgorithm,
        #[serde(default)]
        secret: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        secret_base64: bool,
        #[serde(default)]
        payload: String,
        #[serde(default = "default_jwt_header_prefix")]
        header_prefix: String,
    },
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Inherit => f.write_str("Inherit"),
            Self::None => f.write_str("None"),
            Self::Bearer { token } => f
                .debug_struct("Bearer")
                .field("token", &redact_secret(token))
                .finish(),
            Self::Basic { username, password } => f
                .debug_struct("Basic")
                .field("username", username)
                .field("password", &redact_secret(password))
                .finish(),
            Self::ApiKey {
                key,
                value,
                location,
            } => f
                .debug_struct("ApiKey")
                .field("key", key)
                .field("value", &redact_secret(value))
                .field("location", location)
                .finish(),
            Self::Digest { username, password } => f
                .debug_struct("Digest")
                .field("username", username)
                .field("password", &redact_secret(password))
                .finish(),
            Self::AwsSigV4 {
                access_key,
                secret_key,
                session_token,
                region,
                service,
            } => f
                .debug_struct("AwsSigV4")
                .field("access_key", access_key)
                .field("secret_key", &redact_secret(secret_key))
                .field("session_token", &redact_secret(session_token))
                .field("region", region)
                .field("service", service)
                .finish(),
            Self::OAuth2 {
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
            } => f
                .debug_struct("OAuth2")
                .field("grant", grant)
                .field("token_url", token_url)
                .field("auth_url", auth_url)
                .field("client_id", client_id)
                .field("client_secret", &redact_secret(client_secret))
                .field("scope", scope)
                .field("redirect_port", redirect_port)
                .field("username", username)
                .field("password", &redact_secret(password))
                .field("device_auth_url", device_auth_url)
                .field("audience", audience)
                .field("client_auth_in_body", client_auth_in_body)
                .field("use_id_token", use_id_token)
                .finish(),
            Self::JwtBearer {
                algorithm,
                secret,
                secret_base64,
                payload,
                header_prefix,
            } => f
                .debug_struct("JwtBearer")
                .field("algorithm", algorithm)
                .field("secret", &redact_secret(secret))
                .field("secret_base64", secret_base64)
                .field("payload", payload)
                .field("header_prefix", header_prefix)
                .finish(),
        }
    }
}

/// OAuth 2.0 授权方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuth2Grant {
    #[default]
    ClientCredentials,
    /// 授权码 + PKCE（S256），在系统浏览器里完成授权。
    AuthorizationCode,
    /// Resource Owner Password Credentials (RFC 6749 §4.3).
    Password,
    /// Device Authorization Grant (RFC 8628).
    DeviceCode,
}

impl AuthConfig {
    pub fn is_inherit(&self) -> bool {
        matches!(self, AuthConfig::Inherit)
    }

    pub fn is_none(&self) -> bool {
        matches!(self, AuthConfig::None)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RequestDraft {
    pub method: Method,
    /// 允许包含 `{name}` 占位符，由 `path_params` 替换。
    pub url: String,
    #[serde(default)]
    pub path_params: Vec<KeyValue>,
    #[serde(default)]
    pub params: Vec<KeyValue>,
    #[serde(default)]
    pub headers: Vec<KeyValue>,
    /// Workspace global header names (lowercased) disabled for this specific request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_global_headers: Vec<String>,
    /// 鉴权配置；缺省即「继承」且不写进 JSON。显式「无鉴权」写成 `{"kind":"none"}`（旧版本可读）。
    #[serde(default, skip_serializing_if = "AuthConfig::is_inherit")]
    pub auth: AuthConfig,
    #[serde(default)]
    pub body: BodyKind,
    /// 前置操作（发送前依次执行）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pre_ops: Vec<PreOp>,
    /// 后置操作（响应完成后执行）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub post_ops: Vec<PostOp>,
    /// Optional JavaScript pre-request script; omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "ScriptSlot::is_empty")]
    pub pre_script: ScriptSlot,
    /// Optional JavaScript post-response script; omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "ScriptSlot::is_empty")]
    pub post_script: ScriptSlot,
    /// Which session UI the request uses; omitted from JSON when it is plain HTTP.
    #[serde(default, skip_serializing_if = "RequestKind::is_http")]
    pub kind: RequestKind,
    /// MCP connection settings (only meaningful when `kind` is `Mcp`).
    #[serde(default, skip_serializing_if = "McpSettings::is_default")]
    pub mcp: McpSettings,
    /// Network diagnostics settings (only meaningful when `kind` is `Diagnostics`).
    #[serde(default, skip_serializing_if = "DiagSettings::is_default")]
    pub diag: DiagSettings,
    /// gRPC settings (only meaningful when `kind` is `Grpc`).
    #[serde(default, skip_serializing_if = "GrpcSettings::is_default")]
    pub grpc: GrpcSettings,
    /// Socket.IO settings (only meaningful when `kind` is `SocketIo`).
    #[serde(default, skip_serializing_if = "SocketIoSettings::is_default")]
    pub socketio: SocketIoSettings,
    /// MQTT settings (only meaningful when `kind` is `Mqtt`).
    #[serde(default, skip_serializing_if = "MqttSettings::is_default")]
    pub mqtt: MqttSettings,
    /// STUN/TURN diagnostic settings (only meaningful when `kind` is `StunTurn`).
    #[serde(default, skip_serializing_if = "StunTurnSettings::is_default")]
    pub stun_turn: StunTurnSettings,
    /// WebRTC session settings (only meaningful when `kind` is `WebRtc`).
    #[serde(default, skip_serializing_if = "WebRtcSettings::is_default")]
    pub webrtc: WebRtcSettings,
    /// S3-compatible object storage settings (only meaningful when `kind` is `S3`).
    #[serde(default, skip_serializing_if = "S3Settings::is_default")]
    pub s3: S3Settings,
    /// WebDAV settings (only meaningful when `kind` is `WebDav`).
    #[serde(default, skip_serializing_if = "WebDavSettings::is_default")]
    pub webdav: WebDavSettings,
    /// WebSocket 消息模板（URL 为 ws:// / wss:// 时使用）；空时不写进 JSON。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ws_messages: Vec<WsTemplate>,
    /// 请求选项（协议 / TLS / 连接安全 / 实验性）；全默认时不写进 JSON。
    #[serde(default, skip_serializing_if = "RequestOptions::is_default")]
    pub options: RequestOptions,
    /// Optional Markdown documentation for this request; omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// What kind of session a request opens. HTTP methods live in [`Method`]; WebSocket and MCP
/// replace the whole request/response area with their own session UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    #[default]
    Http,
    WebSocket,
    Mcp,
    Diagnostics,
    Grpc,
    SocketIo,
    Mqtt,
    StunTurn,
    WebRtc,
    S3,
    #[serde(rename = "webdav")]
    WebDav,
}

impl RequestKind {
    /// Every request kind variant in canonical order.
    pub const ALL: [RequestKind; 11] = [
        RequestKind::Http,
        RequestKind::WebSocket,
        RequestKind::Mcp,
        RequestKind::Diagnostics,
        RequestKind::Grpc,
        RequestKind::SocketIo,
        RequestKind::Mqtt,
        RequestKind::StunTurn,
        RequestKind::WebRtc,
        RequestKind::S3,
        RequestKind::WebDav,
    ];

    /// Wildcard-free index matching [`Self::ALL`]; forces compile-time review when adding variants.
    pub const fn variant_index(self) -> usize {
        match self {
            RequestKind::Http => 0,
            RequestKind::WebSocket => 1,
            RequestKind::Mcp => 2,
            RequestKind::Diagnostics => 3,
            RequestKind::Grpc => 4,
            RequestKind::SocketIo => 5,
            RequestKind::Mqtt => 6,
            RequestKind::StunTurn => 7,
            RequestKind::WebRtc => 8,
            RequestKind::S3 => 9,
            RequestKind::WebDav => 10,
        }
    }

    pub fn is_http(&self) -> bool {
        matches!(self, RequestKind::Http)
    }

    /// Whether the batch collection runner can execute this request kind (unary gRPC is checked
    /// further at planning time).
    pub const fn supports_collection_runner(self) -> bool {
        match self {
            RequestKind::Http | RequestKind::Grpc => true,
            RequestKind::WebSocket
            | RequestKind::Mcp
            | RequestKind::Diagnostics
            | RequestKind::SocketIo
            | RequestKind::Mqtt
            | RequestKind::StunTurn
            | RequestKind::WebRtc
            | RequestKind::S3
            | RequestKind::WebDav => false,
        }
    }

    /// Whether this request kind maintains an interactive long-lived session rather than a
    /// single request/response exchange.
    pub const fn is_interactive_session(self) -> bool {
        match self {
            RequestKind::WebSocket
            | RequestKind::Mcp
            | RequestKind::SocketIo
            | RequestKind::Mqtt
            | RequestKind::WebRtc => true,
            RequestKind::Http
            | RequestKind::Diagnostics
            | RequestKind::Grpc
            | RequestKind::StunTurn
            | RequestKind::S3
            | RequestKind::WebDav => false,
        }
    }
}

fn default_mcp_inherit_env() -> bool {
    true
}

/// Local subprocess configuration for `McpTransport::Stdio`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpStdioConfig {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<KeyValue>,
    #[serde(default = "default_mcp_inherit_env")]
    pub inherit_env: bool,
}

impl Default for McpStdioConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            args: Vec::new(),
            cwd: String::new(),
            env: Vec::new(),
            inherit_env: true,
        }
    }
}

impl McpStdioConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Per-request MCP settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct McpSettings {
    #[serde(default)]
    pub transport: crate::mcp::McpTransport,
    #[serde(default)]
    pub version: crate::mcp::McpVersion,
    #[serde(default, skip_serializing_if = "McpStdioConfig::is_default")]
    pub stdio: McpStdioConfig,
}

impl McpSettings {
    pub fn is_default(&self) -> bool {
        *self == McpSettings::default()
    }
}

/// IP address family preference for network diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagIpFamily {
    #[default]
    Auto,
    Ipv4,
    Ipv6,
}

impl DiagIpFamily {
    pub const ALL: [DiagIpFamily; 3] = [DiagIpFamily::Auto, DiagIpFamily::Ipv4, DiagIpFamily::Ipv6];

    pub fn label(self) -> &'static str {
        match self {
            DiagIpFamily::Auto => "Auto",
            DiagIpFamily::Ipv4 => "IPv4",
            DiagIpFamily::Ipv6 => "IPv6",
        }
    }
}

fn default_diag_max_hops() -> u8 {
    30
}

fn default_diag_probes_per_hop() -> u8 {
    3
}

const DEFAULT_PUBLIC_DNS: &str = "1.1.1.1";

fn default_public_dns() -> String {
    DEFAULT_PUBLIC_DNS.to_string()
}

/// Per-request network diagnostics configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagSettings {
    #[serde(default)]
    pub ip_family: DiagIpFamily,
    #[serde(default = "default_diag_max_hops")]
    pub max_hops: u8,
    #[serde(default = "default_diag_probes_per_hop")]
    pub probes_per_hop: u8,
    #[serde(default = "default_true")]
    pub resolve_ptr: bool,
    #[serde(default = "default_public_dns")]
    pub public_dns: String,
}

impl Default for DiagSettings {
    fn default() -> Self {
        Self {
            ip_family: DiagIpFamily::Auto,
            max_hops: default_diag_max_hops(),
            probes_per_hop: default_diag_probes_per_hop(),
            resolve_ptr: true,
            public_dns: default_public_dns(),
        }
    }
}

impl DiagSettings {
    pub fn is_default(&self) -> bool {
        self.ip_family == DiagIpFamily::Auto
            && self.max_hops == default_diag_max_hops()
            && self.probes_per_hop == default_diag_probes_per_hop()
            && self.resolve_ptr
            && self.public_dns == DEFAULT_PUBLIC_DNS
    }
}

/// Per-request gRPC configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GrpcSettings {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proto_files: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub import_paths: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub service: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub method: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_reflection: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_tls: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compression_gzip: bool,
    /// Optional per-request gRPC deadline in milliseconds (0 = use app request timeout).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub timeout_ms: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

impl GrpcSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Engine.IO / Socket.IO protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SocketIoVersion {
    #[default]
    V4,
    V3,
}

impl SocketIoVersion {
    pub const ALL: [SocketIoVersion; 2] = [SocketIoVersion::V4, SocketIoVersion::V3];

    pub fn label(self) -> &'static str {
        match self {
            SocketIoVersion::V4 => "v4 (EIO 4)",
            SocketIoVersion::V3 => "v3 (EIO 3)",
        }
    }
}

/// Socket.IO connection transport strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SocketIoTransport {
    #[default]
    PollingThenUpgrade,
    WebSocketOnly,
}

impl SocketIoTransport {
    pub const ALL: [SocketIoTransport; 2] = [
        SocketIoTransport::PollingThenUpgrade,
        SocketIoTransport::WebSocketOnly,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SocketIoTransport::PollingThenUpgrade => "Polling → WS",
            SocketIoTransport::WebSocketOnly => "WebSocket",
        }
    }
}

/// Saved Socket.IO emit message template.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SocketIoTemplate {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub payload: String,
    #[serde(default)]
    pub ack: bool,
}

fn default_socketio_path() -> String {
    "/socket.io".to_string()
}

fn default_socketio_namespace() -> String {
    "/".to_string()
}

/// Per-request Socket.IO configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocketIoSettings {
    #[serde(default)]
    pub version: SocketIoVersion,
    #[serde(default)]
    pub transport: SocketIoTransport,
    #[serde(default = "default_socketio_path")]
    pub path: String,
    #[serde(default = "default_socketio_namespace")]
    pub namespace: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auth_json: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<SocketIoTemplate>,
}

impl Default for SocketIoSettings {
    fn default() -> Self {
        Self {
            version: SocketIoVersion::default(),
            transport: SocketIoTransport::default(),
            path: default_socketio_path(),
            namespace: default_socketio_namespace(),
            auth_json: String::new(),
            listeners: Vec::new(),
            templates: Vec::new(),
        }
    }
}

impl SocketIoSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// MQTT protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MqttVersion {
    #[default]
    V311,
    V5,
}

impl MqttVersion {
    pub const ALL: [MqttVersion; 2] = [MqttVersion::V311, MqttVersion::V5];

    pub fn label(self) -> &'static str {
        match self {
            MqttVersion::V311 => "3.1.1",
            MqttVersion::V5 => "5.0",
        }
    }
}

/// MQTT Quality of Service level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MqttQos {
    #[default]
    AtMostOnce,
    AtLeastOnce,
    ExactlyOnce,
}

impl MqttQos {
    pub const ALL: [MqttQos; 3] = [
        MqttQos::AtMostOnce,
        MqttQos::AtLeastOnce,
        MqttQos::ExactlyOnce,
    ];

    pub fn as_u8(self) -> u8 {
        match self {
            MqttQos::AtMostOnce => 0,
            MqttQos::AtLeastOnce => 1,
            MqttQos::ExactlyOnce => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MqttQos::AtMostOnce => "QoS 0",
            MqttQos::AtLeastOnce => "QoS 1",
            MqttQos::ExactlyOnce => "QoS 2",
        }
    }
}

/// Persisted MQTT topic subscription entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MqttSubscription {
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub qos: MqttQos,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Saved MQTT publish template.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MqttTemplate {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub qos: MqttQos,
    #[serde(default)]
    pub retain: bool,
    #[serde(default)]
    pub payload: String,
}

fn default_mqtt_keep_alive() -> u16 {
    30
}

/// Per-request MQTT configuration.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MqttSettings {
    #[serde(default)]
    pub version: MqttVersion,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
    #[serde(default = "default_mqtt_keep_alive")]
    pub keep_alive_secs: u16,
    #[serde(default = "default_true")]
    pub clean_session: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub will_topic: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub will_payload: String,
    #[serde(default)]
    pub will_qos: MqttQos,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub will_retain: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<MqttSubscription>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<MqttTemplate>,
}

impl std::fmt::Debug for MqttSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MqttSettings")
            .field("version", &self.version)
            .field("client_id", &self.client_id)
            .field("username", &self.username)
            .field("password", &redact_secret(&self.password))
            .field("keep_alive_secs", &self.keep_alive_secs)
            .field("clean_session", &self.clean_session)
            .field("will_topic", &self.will_topic)
            .field("will_payload", &self.will_payload)
            .field("will_qos", &self.will_qos)
            .field("will_retain", &self.will_retain)
            .field("subscriptions", &self.subscriptions)
            .field("templates", &self.templates)
            .finish()
    }
}

impl Default for MqttSettings {
    fn default() -> Self {
        Self {
            version: MqttVersion::default(),
            client_id: String::new(),
            username: String::new(),
            password: String::new(),
            keep_alive_secs: default_mqtt_keep_alive(),
            clean_session: true,
            will_topic: String::new(),
            will_payload: String::new(),
            will_qos: MqttQos::default(),
            will_retain: false,
            subscriptions: Vec::new(),
            templates: Vec::new(),
        }
    }
}

impl MqttSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Shared ICE server entry used by both STUN/TURN diagnostics and WebRTC sessions.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IceServerEntry {
    #[serde(default)]
    pub urls: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub credential: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl std::fmt::Debug for IceServerEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IceServerEntry")
            .field("urls", &self.urls)
            .field("username", &self.username)
            .field("credential", &redact_secret(&self.credential))
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Transport preference for STUN/TURN probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StunTurnTransport {
    #[default]
    Auto,
    Udp,
    Tcp,
    Tls,
}

impl StunTurnTransport {
    pub const ALL: [StunTurnTransport; 4] = [
        StunTurnTransport::Auto,
        StunTurnTransport::Udp,
        StunTurnTransport::Tcp,
        StunTurnTransport::Tls,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StunTurnTransport::Auto => "Auto",
            StunTurnTransport::Udp => "UDP",
            StunTurnTransport::Tcp => "TCP",
            StunTurnTransport::Tls => "TLS",
        }
    }
}

/// Authentication mechanism for TURN probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StunTurnAuthMode {
    #[default]
    None,
    Static,
    RestSecret,
}

impl StunTurnAuthMode {
    pub const ALL: [StunTurnAuthMode; 3] = [
        StunTurnAuthMode::None,
        StunTurnAuthMode::Static,
        StunTurnAuthMode::RestSecret,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StunTurnAuthMode::None => "None",
            StunTurnAuthMode::Static => "Static",
            StunTurnAuthMode::RestSecret => "REST HMAC",
        }
    }
}

fn default_stun_rest_ttl_secs() -> u64 {
    3600
}

fn default_stun_timeout_ms() -> u64 {
    5000
}

/// Per-request STUN/TURN diagnostic configuration.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StunTurnSettings {
    #[serde(default)]
    pub transport: StunTurnTransport,
    #[serde(default)]
    pub auth_mode: StunTurnAuthMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub credential: String,
    #[serde(default = "default_stun_rest_ttl_secs")]
    pub rest_ttl_secs: u64,
    #[serde(default = "default_stun_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_true")]
    pub run_nat_mapping_check: bool,
    #[serde(default = "default_true")]
    pub run_relay_loopback: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_servers: Vec<IceServerEntry>,
}

impl std::fmt::Debug for StunTurnSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StunTurnSettings")
            .field("transport", &self.transport)
            .field("auth_mode", &self.auth_mode)
            .field("username", &self.username)
            .field("credential", &redact_secret(&self.credential))
            .field("rest_ttl_secs", &self.rest_ttl_secs)
            .field("timeout_ms", &self.timeout_ms)
            .field("run_nat_mapping_check", &self.run_nat_mapping_check)
            .field("run_relay_loopback", &self.run_relay_loopback)
            .field("extra_servers", &self.extra_servers)
            .finish()
    }
}

impl Default for StunTurnSettings {
    fn default() -> Self {
        Self {
            transport: StunTurnTransport::default(),
            auth_mode: StunTurnAuthMode::default(),
            username: String::new(),
            credential: String::new(),
            rest_ttl_secs: default_stun_rest_ttl_secs(),
            timeout_ms: default_stun_timeout_ms(),
            run_nat_mapping_check: true,
            run_relay_loopback: true,
            extra_servers: Vec::new(),
        }
    }
}

impl StunTurnSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Signaling mode for WebRTC sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebRtcMode {
    #[default]
    Whip,
    Whep,
    ManualSdp,
}

impl WebRtcMode {
    pub const ALL: [WebRtcMode; 3] = [WebRtcMode::Whip, WebRtcMode::Whep, WebRtcMode::ManualSdp];

    pub fn label(self) -> &'static str {
        match self {
            WebRtcMode::Whip => "WHIP",
            WebRtcMode::Whep => "WHEP",
            WebRtcMode::ManualSdp => "Manual SDP",
        }
    }
}

/// Role in Manual SDP signaling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebRtcManualRole {
    #[default]
    Offerer,
    Answerer,
}

impl WebRtcManualRole {
    pub const ALL: [WebRtcManualRole; 2] = [WebRtcManualRole::Offerer, WebRtcManualRole::Answerer];

    pub fn label(self) -> &'static str {
        match self {
            WebRtcManualRole::Offerer => "Offerer",
            WebRtcManualRole::Answerer => "Answerer",
        }
    }
}

fn default_webrtc_channel_label() -> String {
    "getcat".to_string()
}

/// Per-request WebRTC configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebRtcSettings {
    #[serde(default)]
    pub mode: WebRtcMode,
    #[serde(default)]
    pub manual_role: WebRtcManualRole,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ice_servers: Vec<IceServerEntry>,
    #[serde(default = "default_true")]
    pub enable_data_channel: bool,
    #[serde(default = "default_webrtc_channel_label")]
    pub data_channel_label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synthetic_audio: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synthetic_video: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bearer_token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remote_sdp: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<WsTemplate>,
}

impl Default for WebRtcSettings {
    fn default() -> Self {
        Self {
            mode: WebRtcMode::default(),
            manual_role: WebRtcManualRole::default(),
            ice_servers: Vec::new(),
            enable_data_channel: true,
            data_channel_label: default_webrtc_channel_label(),
            synthetic_audio: false,
            synthetic_video: false,
            bearer_token: String::new(),
            remote_sdp: String::new(),
            templates: Vec::new(),
        }
    }
}

impl WebRtcSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The short label shown for a request in tabs, the sidebar, the palette and the runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestBadge {
    Method(Method),
    WebSocket,
    Mcp,
    Diagnostics,
    Grpc,
    SocketIo,
    Mqtt,
    StunTurn,
    WebRtc,
    S3,
    WebDav,
}

impl RequestBadge {
    pub fn label(self) -> &'static str {
        match self {
            RequestBadge::Method(m) => m.as_str(),
            RequestBadge::WebSocket => "WS",
            RequestBadge::Mcp => "MCP",
            RequestBadge::Diagnostics => "DIAG",
            RequestBadge::Grpc => "gRPC",
            RequestBadge::SocketIo => "SIO",
            RequestBadge::Mqtt => "MQTT",
            RequestBadge::StunTurn => "STUN",
            RequestBadge::WebRtc => "RTC",
            RequestBadge::S3 => "S3",
            RequestBadge::WebDav => "DAV",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            RequestBadge::Method(m) => m.short(),
            other => other.label(),
        }
    }
}

impl RequestDraft {
    /// The kind to open this request as. Files written before `kind` existed marked WebSocket
    /// requests only by their ws:// / wss:// URL, so an HTTP kind with such a URL reads as
    /// WebSocket.
    pub fn resolved_kind(&self) -> RequestKind {
        match self.kind {
            RequestKind::Http if crate::ws::is_websocket_url(&self.url) => RequestKind::WebSocket,
            kind => kind,
        }
    }

    pub fn badge(&self) -> RequestBadge {
        match self.resolved_kind() {
            RequestKind::Http => RequestBadge::Method(self.method),
            RequestKind::WebSocket => RequestBadge::WebSocket,
            RequestKind::Mcp => RequestBadge::Mcp,
            RequestKind::Diagnostics => RequestBadge::Diagnostics,
            RequestKind::Grpc => RequestBadge::Grpc,
            RequestKind::SocketIo => RequestBadge::SocketIo,
            RequestKind::Mqtt => RequestBadge::Mqtt,
            RequestKind::StunTurn => RequestBadge::StunTurn,
            RequestKind::WebRtc => RequestBadge::WebRtc,
            RequestKind::S3 => RequestBadge::S3,
            RequestKind::WebDav => RequestBadge::WebDav,
        }
    }
}

/// Settings for an S3-compatible object storage request/browser tab.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3Settings {
    #[serde(default)]
    pub provider: crate::sync::S3ProviderPreset,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default = "default_s3_settings_region")]
    pub region: String,
    #[serde(default)]
    pub path_style: bool,
    #[serde(default)]
    pub account_id: String,
    #[serde(default)]
    pub jurisdiction: crate::storage::s3::S3Jurisdiction,
    #[serde(default)]
    pub bucket_scoped: bool,
    #[serde(default)]
    pub public_base_url: String,
    #[serde(default)]
    pub access_key: String,
    #[serde(default)]
    pub secret_key: String,
    #[serde(default)]
    pub session_token: String,
    #[serde(default)]
    pub operation: crate::storage::s3::S3Operation,
    #[serde(default)]
    pub object_key: String,
}

impl std::fmt::Debug for S3Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Settings")
            .field("provider", &self.provider)
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("region", &self.region)
            .field("path_style", &self.path_style)
            .field("account_id", &self.account_id)
            .field("jurisdiction", &self.jurisdiction)
            .field("bucket_scoped", &self.bucket_scoped)
            .field("public_base_url", &self.public_base_url)
            .field("access_key", &self.access_key)
            .field("secret_key", &redact_secret(&self.secret_key))
            .field("session_token", &redact_secret(&self.session_token))
            .field("operation", &self.operation)
            .field("object_key", &self.object_key)
            .finish()
    }
}

fn default_s3_settings_region() -> String {
    "us-east-1".into()
}

impl Default for S3Settings {
    fn default() -> Self {
        Self {
            provider: crate::sync::S3ProviderPreset::AwsS3,
            endpoint: "https://s3.us-east-1.amazonaws.com".into(),
            bucket: String::new(),
            prefix: String::new(),
            region: default_s3_settings_region(),
            path_style: false,
            account_id: String::new(),
            jurisdiction: crate::storage::s3::S3Jurisdiction::Default,
            bucket_scoped: false,
            public_base_url: String::new(),
            access_key: String::new(),
            secret_key: String::new(),
            session_token: String::new(),
            operation: crate::storage::s3::S3Operation::ListObjectsV2,
            object_key: String::new(),
        }
    }
}

impl S3Settings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Settings for a WebDAV request/browser tab.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSettings {
    #[serde(default)]
    pub preset: crate::storage::webdav::WebDavPreset,
    #[serde(default)]
    pub auth_mode: crate::storage::webdav::WebDavAuthMode,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub method: crate::storage::webdav::WebDavMethod,
    #[serde(default)]
    pub depth: crate::storage::webdav::WebDavDepth,
    #[serde(default)]
    pub target_path: String,
    #[serde(default = "default_webdav_xml_body")]
    pub xml_body: String,
}

impl std::fmt::Debug for WebDavSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebDavSettings")
            .field("preset", &self.preset)
            .field("auth_mode", &self.auth_mode)
            .field("username", &self.username)
            .field("password", &redact_secret(&self.password))
            .field("method", &self.method)
            .field("depth", &self.depth)
            .field("target_path", &self.target_path)
            .field("xml_body", &self.xml_body)
            .finish()
    }
}

fn default_webdav_xml_body() -> String {
    crate::storage::webdav::DEFAULT_PROPFIND_BODY.to_string()
}

impl Default for WebDavSettings {
    fn default() -> Self {
        Self {
            preset: crate::storage::webdav::WebDavPreset::Nextcloud,
            auth_mode: crate::storage::webdav::WebDavAuthMode::Basic,
            username: String::new(),
            password: String::new(),
            method: crate::storage::webdav::WebDavMethod::Propfind,
            depth: crate::storage::webdav::WebDavDepth::One,
            target_path: String::new(),
            xml_body: default_webdav_xml_body(),
        }
    }
}

impl WebDavSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// 已保存的 WebSocket 消息模板：名字 + 原文（发送时展开 `{{var}}`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WsTemplate {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub text: String,
}

/// 历史记录保留条数的默认值（设置里可改，见 [`HistorySettings`]）。
pub const MAX_HISTORY_ENTRIES: usize = 200;
/// 「保留条数」的可选范围。
pub const HISTORY_ENTRIES_RANGE: std::ops::RangeInclusive<usize> = 10..=5000;
/// 单条历史保存的响应体上限（KB）的可选范围。上限与响应对比的上限（`diff::MAX_DIFF_BYTES`）
/// 对齐：存得再多也比不了。
pub const HISTORY_BODY_KB_RANGE: std::ops::RangeInclusive<u32> = 16..=2048;

/// 历史记录的设置（`settings.json` 的 `history` 段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySettings {
    #[serde(default = "default_history_entries")]
    pub max_entries: usize,
    /// 同时把响应（头与正文）存进历史，供之后对比。默认关：响应里常有令牌、个人数据。
    #[serde(default)]
    pub save_responses: bool,
    /// 单条保存的正文上限，超出部分截掉并标记。
    #[serde(default = "default_history_body_kb")]
    pub max_body_kb: u32,
}

fn default_history_entries() -> usize {
    MAX_HISTORY_ENTRIES
}

fn default_history_body_kb() -> u32 {
    1024
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            max_entries: default_history_entries(),
            save_responses: false,
            max_body_kb: default_history_body_kb(),
        }
    }
}

impl HistorySettings {
    /// 手改过的 settings.json 可能越界：用之前夹到合法范围。
    pub fn clamped(self) -> Self {
        Self {
            max_entries: self
                .max_entries
                .clamp(*HISTORY_ENTRIES_RANGE.start(), *HISTORY_ENTRIES_RANGE.end()),
            save_responses: self.save_responses,
            max_body_kb: self
                .max_body_kb
                .clamp(*HISTORY_BODY_KB_RANGE.start(), *HISTORY_BODY_KB_RANGE.end()),
        }
    }

    pub fn max_body_bytes(self) -> usize {
        self.clamped().max_body_kb as usize * 1024
    }
}

/// 历史条目里保存的响应摘要；正文在 `history/<id>.body`（不进 history.json，免得每次记录
/// 都重写几 MB）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// 正文写了文件（空正文不写）。
    #[serde(default)]
    pub body_file: bool,
    /// 正文超过上限被截断。
    #[serde(default)]
    pub truncated: bool,
}

/// 单条请求历史快照（`history.json`）。
///
/// 刻意保存发送前的原始 `draft`（含 `{{var}}` 占位符），绝不落盘展开后的敏感变量明文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: Ulid,
    /// 请求完成（或失败）时的 Unix 毫秒时间戳。
    pub timestamp: i64,
    /// 发送前的原始请求草稿（保留 `{{var}}` 模板）。
    pub draft: RequestDraft,
    /// HTTP 状态码；网络错误时为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// 本次请求总耗时（毫秒）。
    #[serde(default)]
    pub duration_ms: u64,
    /// 响应体大小（字节）；网络错误时为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_len: Option<u64>,
    /// 失败原因摘要（仅网络或后台错误时有值）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 发送时请求所在的文件夹：草稿可能依赖文件夹继承（相对 URL、继承鉴权），重开时要按它合成。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<Ulid>,
    /// 开了「保存响应」时才有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<HistoryResponse>,
    /// Saved request the tab came from when it was sent; `None` = a temporary tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_id: Option<Ulid>,
    /// Name of that saved request at send time (kept even if the request is deleted later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_name: Option<String>,
    /// Environment the request was sent with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_id: Option<Ulid>,
    /// Name of that environment at send time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_name: Option<String>,
    /// The response was a Server-Sent Events stream.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_sse: bool,
    /// Scheduled task that triggered this request, if run automatically by a schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<Ulid>,
    /// Name of the scheduled task at send time (kept even if the task is deleted later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_name: Option<String>,
    /// Non-HTTP status label (e.g. "Connected", "OK", "OK (0)", "Done", "RPC -32602").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_label: Option<String>,
    /// Short operation summary for non-HTTP entries (e.g. "tool: search", "pkg.Svc/Method").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl HistoryEntry {
    /// Returns `true` when the recorded call succeeded.
    /// HTTP entries check `200..300`; non-HTTP entries without an HTTP status code succeed
    /// when there is no `error` and an explicit `status_label` was recorded.
    pub fn is_success(&self) -> bool {
        match self.status {
            Some(code) => (200..300).contains(&code),
            None => self.error.is_none() && self.status_label.is_some(),
        }
    }

    /// Returns `true` when the recorded call represents an error (4xx/5xx, transport failure,
    /// or legacy entry lacking both `status` and `status_label`).
    pub fn is_error(&self) -> bool {
        match self.status {
            Some(code) => code >= 400,
            None => self.error.is_some() || self.status_label.is_none(),
        }
    }

    /// Returns `true` when the call failed without an HTTP status code (network/RPC/handshake error
    /// or legacy entry lacking both `status` and `status_label`).
    pub fn is_failed(&self) -> bool {
        self.status.is_none() && (self.error.is_some() || self.status_label.is_none())
    }

    /// Target string displayed in history lists, command palette, and search: prefers `draft.url`,
    /// falling back to the MCP stdio command line or S3 endpoint/bucket when `url` is empty.
    pub fn display_target(&self) -> String {
        if !self.draft.url.trim().is_empty() {
            return self.draft.url.clone();
        }
        match self.draft.resolved_kind() {
            RequestKind::Mcp if self.draft.mcp.transport == crate::mcp::McpTransport::Stdio => {
                crate::mcp::config::join_command_line(
                    &self.draft.mcp.stdio.command,
                    &self.draft.mcp.stdio.args,
                )
            }
            RequestKind::S3 => {
                let endpoint = self.draft.s3.endpoint.trim();
                let bucket = self.draft.s3.bucket.trim();
                match (endpoint.is_empty(), bucket.is_empty()) {
                    (false, false) => format!("{}/{bucket}", endpoint.trim_end_matches('/')),
                    (false, true) => endpoint.to_string(),
                    (true, false) => bucket.to_string(),
                    (true, true) => String::new(),
                }
            }
            _ => String::new(),
        }
    }
}

/// 历史记录文件（`history.json`）的顶层对象：走版本化包装要求顶层是结构体而非裸数组。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HistoryLog {
    #[serde(default)]
    pub entries: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    OpenApi,
    Postman,
    Curl,
}

/// v2 导入功能的溯源信息；v1 只定义结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub kind: SourceKind,
    pub spec: String,
    pub operation_id: Option<String>,
    /// OpenAPI 根文件夹：上次导入 / 同步时规范的 servers[0]。重新同步只在规范自己的地址变了时
    /// 才提议改 base URL，用户手改过的 base URL 不会被当成「差异」改回去。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// A saved response snapshot attached to a [`SavedRequest`] as an example for documentation
/// and Postman/OpenAPI import/export.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResponseExample {
    #[serde(default = "Ulid::generate")]
    pub id: Ulid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub status_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub created_at: i64,
}

/// 一条已保存请求：一个文件一条（`requests/<ulid>.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRequest {
    pub id: Ulid,
    pub name: String,
    pub draft: RequestDraft,
    /// 所属文件夹（[`crate::folders::Collections`]）；`None` 或指向不存在的文件夹 = 未归类。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<Ulid>,
    /// 旧版单层分类名：只读，启动时由 [`crate::folders::migrate`] 迁移成文件夹后清空，不再写出。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// v2 导入溯源；v1 只保留字段。
    #[serde(default)]
    pub source: Option<Source>,
    /// Saved response examples for API documentation and round-trip export; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<ResponseExample>,
    /// Unix 毫秒。
    pub created_at: i64,
    pub updated_at: i64,
}

impl SavedRequest {
    pub fn new(name: impl Into<String>, draft: RequestDraft) -> SavedRequest {
        let now = now_ms();
        SavedRequest {
            id: Ulid::generate(),
            name: name.into(),
            draft,
            folder: None,
            group: None,
            source: None,
            examples: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }
}

/// Which environment a tab resolves variables, extracts values and keeps cookies in.
///
/// Without an override a tab follows the workspace-wide active environment, exactly as before
/// per-tab environments existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", content = "id", rename_all = "snake_case")]
pub enum TabEnvironment {
    /// Follow the workspace's active environment.
    #[default]
    Inherit,
    /// Use no environment, even when one is active globally.
    None,
    /// Pin this tab to one environment.
    Selected(Ulid),
}

impl TabEnvironment {
    pub fn is_inherit(&self) -> bool {
        matches!(self, TabEnvironment::Inherit)
    }

    /// The environment id this tab really uses. A pinned environment that has been deleted
    /// resolves to no environment rather than silently falling back to the global one.
    pub fn resolve(self, sets: &VariableSets) -> Option<Ulid> {
        match self {
            TabEnvironment::Inherit => sets.active_env().map(|e| e.id),
            TabEnvironment::None => None,
            TabEnvironment::Selected(id) => sets.env(Some(id)).map(|e| e.id),
        }
    }
}

/// 一个 Tab 的草稿文件（`drafts/<tab-id>.json`）：重启后原样恢复，含"来自哪条已保存请求"与"是否有未保存修改"。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabDraft {
    pub id: TabId,
    pub draft: RequestDraft,
    #[serde(default)]
    pub saved_id: Option<Ulid>,
    #[serde(default)]
    pub dirty: bool,
    /// 未保存 Tab 的「所在文件夹」上下文（从历史重开、复制而来），决定继承；已保存的 Tab 以请求文件为准。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<Ulid>,
    /// Per-tab environment override; absent in older files, meaning "follow the global one".
    #[serde(default, skip_serializing_if = "TabEnvironment::is_inherit")]
    pub environment: TabEnvironment,
}

/// 主题偏好：跟随系统，或固定明 / 暗。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePref {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePref {
    pub const ALL: [ThemePref; 3] = [ThemePref::System, ThemePref::Light, ThemePref::Dark];

    /// 循环切换：系统 → 浅色 → 深色 → 系统。
    pub fn next(self) -> ThemePref {
        match self {
            ThemePref::System => ThemePref::Light,
            ThemePref::Light => ThemePref::Dark,
            ThemePref::Dark => ThemePref::System,
        }
    }
}

/// Application color scheme.
///
/// Includes coordinated traditional Chinese color palettes plus a dedicated WCAG AAA
/// [`ColorScheme::HighContrast`] accessibility theme; each variant pairs a light and dark
/// palette loaded by `getcat-app::theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    /// Songyan Ink: calm monochrome ink and rice-paper neutral palette (default).
    #[default]
    Ink,
    /// Lake Water Blue (`#B0D5DF`): soft pale cyan-slate accent.
    Lake,
    /// Deep Lake Teal: deeper lake-water teal with white primary button text.
    Teal,
    /// Mountain Slate: low-chroma desaturated slate blue.
    Slate,
    /// Classic Indigo: original vivid indigo / cloisonne blue palette.
    Indigo,
    /// Roasted Tea: warm camel-brown and rice-paper neutral palette.
    Tea,
    /// Terracotta Clay: muted warm earthen red-brown palette.
    Terracotta,
    /// Smoky Plum: restrained desaturated plum-rose palette.
    Plum,
    /// Antique Amber: soft bronze-gold and parchment neutral palette.
    Amber,
    /// Dedicated WCAG AAA high-contrast accessibility palette (light & dark).
    HighContrast,
}

impl ColorScheme {
    pub const ALL: [ColorScheme; 10] = [
        ColorScheme::Ink,
        ColorScheme::Lake,
        ColorScheme::Teal,
        ColorScheme::Slate,
        ColorScheme::Indigo,
        ColorScheme::Tea,
        ColorScheme::Terracotta,
        ColorScheme::Plum,
        ColorScheme::Amber,
        ColorScheme::HighContrast,
    ];

    /// Standard aesthetic palettes (everything except dedicated accessibility themes).
    pub const STANDARD: [ColorScheme; 9] = [
        ColorScheme::Ink,
        ColorScheme::Lake,
        ColorScheme::Teal,
        ColorScheme::Slate,
        ColorScheme::Indigo,
        ColorScheme::Tea,
        ColorScheme::Terracotta,
        ColorScheme::Plum,
        ColorScheme::Amber,
    ];

    /// Stable lowercase identifier used in serialized settings and UI keys.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ink => "ink",
            Self::Lake => "lake",
            Self::Teal => "teal",
            Self::Slate => "slate",
            Self::Indigo => "indigo",
            Self::Tea => "tea",
            Self::Terracotta => "terracotta",
            Self::Plum => "plum",
            Self::Amber => "amber",
            Self::HighContrast => "high_contrast",
        }
    }
}

/// 界面语言偏好：跟随系统，或固定英文 / 简体中文 / 繁体中文 / 日文 / 法文 / 德文 / 西班牙文。
///
/// 序列化值就是 BCP 47 语言标签（`"en"` / `"zh-CN"` / `"zh-TW"` / `"ja"` / `"fr"` / `"de"` / `"es"`），
/// `"system"` 表示跟随系统。
/// `Chinese` 是简体（沿用旧名，`settings.json` 里一直是 `"zh-CN"`）；繁体文案按台湾用语写。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LanguagePref {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    Chinese,
    #[serde(rename = "zh-TW")]
    TraditionalChinese,
    #[serde(rename = "ja")]
    Japanese,
    #[serde(rename = "fr")]
    French,
    #[serde(rename = "de")]
    German,
    #[serde(rename = "es")]
    Spanish,
}

impl LanguagePref {
    pub const ALL: [LanguagePref; 8] = [
        LanguagePref::System,
        LanguagePref::English,
        LanguagePref::Chinese,
        LanguagePref::TraditionalChinese,
        LanguagePref::Japanese,
        LanguagePref::French,
        LanguagePref::German,
        LanguagePref::Spanish,
    ];

    /// Serialized BCP 47 tag (or `"system"` for `LanguagePref::System`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::English => "en",
            Self::Chinese => "zh-CN",
            Self::TraditionalChinese => "zh-TW",
            Self::Japanese => "ja",
            Self::French => "fr",
            Self::German => "de",
            Self::Spanish => "es",
        }
    }
}

/// 更新源偏好：自动（按界面语言挑）、GitHub Releases（全球）、或阿里云 OSS 镜像（中国大陆）。
///
/// 自动的解析规则在 app 层（`state/update.rs::resolve_source`）：界面语言是简体中文走大陆镜像，
/// 其余一律走 GitHub。两个源的产物、校验和与 minisign 签名完全同源（CI 的 mirror 任务
/// 从 GitHub Release 原样搬运），安全性没有差别，差别只在链路快慢。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateSourcePref {
    #[default]
    Auto,
    Global,
    ChinaMirror,
}

impl UpdateSourcePref {
    pub const ALL: [UpdateSourcePref; 3] = [
        UpdateSourcePref::Auto,
        UpdateSourcePref::Global,
        UpdateSourcePref::ChinaMirror,
    ];
}

/// UI rendering & animation cadence preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    /// CPU- and battery-conscious defaults with capped animation FPS and throttled tickers.
    #[default]
    Default,
    /// Uncapped native display refresh rate (120Hz+), spring animations, and higher-frequency live updates.
    Quality,
}

impl RenderMode {
    pub const ALL: [RenderMode; 2] = [RenderMode::Default, RenderMode::Quality];
}

/// 这次请求走哪个 HTTP 版本（[`RequestOptions::http_version`]，随请求保存）。
///
/// 版本是 ALPN 协商的结果，只能在 client 级别定死（`http1_only` /
/// `http2_prior_knowledge`）——reqwest 的 per-request `version()` 只是个断言，
/// 协商不上就直接报 `UserUnsupportedVersion`。所以每个偏好各配一个 client。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HttpVersionPref {
    /// ALPN 自己谈：https 优先 h2，谈不拢回落 http/1.1
    #[default]
    Auto,
    Http1,
    Http2,
    /// QUIC 上的 HTTP/3：由单独的 quinn + h3 客户端发送（只支持 https、不走代理）
    Http3,
}

impl HttpVersionPref {
    /// 顺序即请求选项里的顺序。
    pub const ALL: [HttpVersionPref; 4] = [
        HttpVersionPref::Auto,
        HttpVersionPref::Http1,
        HttpVersionPref::Http2,
        HttpVersionPref::Http3,
    ];

    /// 协议名照写不翻译；`Auto` 不是协议名，UI 那边会换成本地化文案。
    pub fn label(self) -> &'static str {
        match self {
            HttpVersionPref::Auto => "Auto",
            HttpVersionPref::Http1 => "HTTP/1.1",
            HttpVersionPref::Http2 => "HTTP/2",
            HttpVersionPref::Http3 => "HTTP/3",
        }
    }
}

/// 请求允许的 TLS 版本。rustls 只实现了 TLS 1.2 / 1.3，测不了 1.0 / 1.1。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsVersionPref {
    /// 1.3 优先，可回落 1.2
    #[default]
    Auto,
    /// 只用 TLS 1.2
    Tls12,
    /// 只用 TLS 1.3
    Tls13,
}

impl TlsVersionPref {
    pub const ALL: [TlsVersionPref; 3] = [
        TlsVersionPref::Auto,
        TlsVersionPref::Tls12,
        TlsVersionPref::Tls13,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TlsVersionPref::Auto => "Auto",
            TlsVersionPref::Tls12 => "TLS 1.2",
            TlsVersionPref::Tls13 => "TLS 1.3",
        }
    }
}

/// 针对单个请求的高级 / 实验性选项（URL 栏「请求选项」面板与请求设置页）。随请求保存；
/// 全是默认值时不写进 JSON。集合运行器与 CLI 同样遵守。
/// Default content presentation mode for recognized LLM responses (SSE/NDJSON and LLM JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmContentMode {
    /// Extract LLM content and render Markdown / structured cards (default).
    #[default]
    Rendered,
    /// Extract LLM content as unrendered plain text.
    Extracted,
    /// Show raw wire payload without LLM extraction.
    Raw,
}

impl LlmContentMode {
    pub const ALL: [LlmContentMode; 3] = [
        LlmContentMode::Rendered,
        LlmContentMode::Extracted,
        LlmContentMode::Raw,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or_default()
    }
}

/// Default extracted layout level for recognized LLM responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmViewMode {
    /// Concise view displaying only the extracted main answer body (default).
    #[default]
    Concise,
    /// Advanced view with a left directory rail, split thinking/tool/answer blocks, and token telemetry.
    Advanced,
}

impl LlmViewMode {
    pub const ALL: [LlmViewMode; 2] = [LlmViewMode::Concise, LlmViewMode::Advanced];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RequestOptions {
    #[serde(default)]
    pub http_version: HttpVersionPref,
    #[serde(default)]
    pub tls_version: TlsVersionPref,
    /// 连接安全检测：响应后对同一主机额外握手，探测 TLS 版本与后量子支持
    #[serde(default)]
    pub security_probe: bool,
    /// 不复用连接：每次新建连接，测出完整的 DNS / TCP / TLS 耗时
    #[serde(default)]
    pub fresh_connection: bool,
    /// 关闭后量子密钥交换（只提供经典 ECDHE 组），排查中间设备不兼容
    #[serde(default)]
    pub disable_post_quantum: bool,
    /// Per-request total timeout override in seconds (`None` = follow global, `Some(0)` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Per-request TLS certificate verification override (`None` = follow global).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_tls: Option<bool>,
    /// Per-request automatic redirect following override (`None` = follow global).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_redirects: Option<bool>,
    /// Per-request max redirect hops override (`None` = follow global).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_redirects: Option<u32>,
    /// Disable cookie jar for this request (neither send cookies nor store `Set-Cookie`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disable_cookies: bool,
    /// Automatically percent-encode path and query parameters (default `true`).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub encode_url: bool,
    /// Keep original HTTP method (and body) on 301/302/303 redirects instead of switching to GET.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follow_original_method: bool,
    /// Retain `Authorization` header when redirecting across origins.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follow_auth_header: bool,
    /// Strip `Referer` header when following redirects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remove_referer_on_redirect: bool,
    /// Optional Unix domain socket path (Unix platforms only); routes HTTP requests over the socket.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unix_socket: String,
    /// Per-request LLM default content presentation override (`None` = follow global setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_content_mode: Option<LlmContentMode>,
    /// Per-request LLM default extracted layout level override (`None` = follow global setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_view_mode: Option<LlmViewMode>,
    /// Per-request inline `<think>...</think>` tag splitting override (`None` = follow global setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_parse_think_tags: Option<bool>,
    /// Per-request DNS resolution override (`FollowGlobal` = follow workspace/global DNS settings).
    #[serde(default, skip_serializing_if = "RequestDnsOverride::is_default")]
    pub dns: RequestDnsOverride,
    /// Per-request proxy override (`None` = inherit workspace/global proxy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxySettings>,
    /// Per-request host resolution overrides (`None` = inherit workspace/global hosts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_overrides: Option<Vec<KeyValue>>,
    /// How `resolve_overrides` combines with inherited entries (`Append` or `Replace`).
    #[serde(default, skip_serializing_if = "ListMergeMode::is_default")]
    pub resolve_overrides_mode: ListMergeMode,
    /// Per-request cookie handling override (`None` = inherit workspace/global; overrides legacy `disable_cookies`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies_enabled: Option<bool>,
    /// Per-request post-quantum key exchange disable override (`None` = inherit; overrides legacy `disable_post_quantum`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_post_quantum_override: Option<bool>,
}

/// How a list-valued override combines with inherited parent entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListMergeMode {
    /// Append entries onto the inherited parent list, replacing entries with the same key/host.
    #[default]
    Append,
    /// Replace the inherited parent list completely.
    Replace,
}

impl ListMergeMode {
    pub const ALL: [Self; 2] = [Self::Append, Self::Replace];

    pub fn is_default(&self) -> bool {
        matches!(self, Self::Append)
    }

    pub fn index(self) -> usize {
        match self {
            Self::Append => 0,
            Self::Replace => 1,
        }
    }

    pub fn from_index(ix: usize) -> Self {
        match ix {
            1 => Self::Replace,
            _ => Self::Append,
        }
    }
}

/// Combines inherited host resolve overrides with a child layer's overrides.
pub fn merge_resolve_overrides(
    base: &[KeyValue],
    mode: ListMergeMode,
    overlay: &[KeyValue],
) -> Vec<KeyValue> {
    match mode {
        ListMergeMode::Replace => overlay.to_vec(),
        ListMergeMode::Append => {
            let mut out = base.to_vec();
            for entry in overlay {
                let needle = entry.key.trim();
                if !needle.is_empty() {
                    out.retain(|e| !e.key.trim().eq_ignore_ascii_case(needle));
                }
                out.push(entry.clone());
            }
            out
        }
    }
}

/// Combines inherited custom root CA certificate paths with a child layer's overrides.
pub fn merge_custom_ca_certs(
    base: &[PathBuf],
    mode: ListMergeMode,
    overlay: &[PathBuf],
) -> Vec<PathBuf> {
    match mode {
        ListMergeMode::Replace => overlay.to_vec(),
        ListMergeMode::Append => {
            let mut out = base.to_vec();
            for path in overlay {
                if !out.iter().any(|existing| existing == path) {
                    out.push(path.clone());
                }
            }
            out
        }
    }
}

/// Combines inherited mTLS client certificates with a child layer's overrides (matching host replaced).
pub fn merge_client_certs(
    base: &[ClientCert],
    mode: ListMergeMode,
    overlay: &[ClientCert],
) -> Vec<ClientCert> {
    match mode {
        ListMergeMode::Replace => overlay.to_vec(),
        ListMergeMode::Append => {
            let mut out = base.to_vec();
            for cert in overlay {
                let needle = cert.host.trim();
                if !needle.is_empty() {
                    out.retain(|existing| !existing.host.trim().eq_ignore_ascii_case(needle));
                }
                out.push(cert.clone());
            }
            out
        }
    }
}

fn is_true(v: &bool) -> bool {
    *v
}

impl Default for RequestOptions {
    fn default() -> Self {
        Self {
            http_version: HttpVersionPref::Auto,
            tls_version: TlsVersionPref::Auto,
            security_probe: false,
            fresh_connection: false,
            disable_post_quantum: false,
            timeout_secs: None,
            verify_tls: None,
            follow_redirects: None,
            max_redirects: None,
            disable_cookies: false,
            encode_url: true,
            follow_original_method: false,
            follow_auth_header: false,
            remove_referer_on_redirect: false,
            unix_socket: String::new(),
            llm_content_mode: None,
            llm_view_mode: None,
            llm_parse_think_tags: None,
            dns: RequestDnsOverride::default(),
            proxy: None,
            resolve_overrides: None,
            resolve_overrides_mode: ListMergeMode::Append,
            cookies_enabled: None,
            disable_post_quantum_override: None,
        }
    }
}

impl RequestOptions {
    pub fn is_default(&self) -> bool {
        *self == RequestOptions::default()
    }

    /// Effective per-request cookies override (`Some(bool)` when explicitly set, `None` when inherited).
    pub fn effective_cookies_override(&self) -> Option<bool> {
        self.cookies_enabled
            .or_else(|| self.disable_cookies.then_some(false))
    }

    /// Effective per-request disable-PQ override (`Some(bool)` when explicitly set, `None` when inherited).
    pub fn effective_disable_pq_override(&self) -> Option<bool> {
        self.disable_post_quantum_override
            .or_else(|| self.disable_post_quantum.then_some(true))
    }

    /// Number of fields differing from defaults (for the `Settings (N)` tab badge).
    pub fn override_count(&self) -> usize {
        let d = Self::default();
        usize::from(self.http_version != d.http_version)
            + usize::from(self.tls_version != d.tls_version)
            + usize::from(self.security_probe != d.security_probe)
            + usize::from(self.fresh_connection != d.fresh_connection)
            + usize::from(self.effective_disable_pq_override().is_some())
            + usize::from(self.timeout_secs.is_some())
            + usize::from(self.verify_tls.is_some())
            + usize::from(self.follow_redirects.is_some())
            + usize::from(self.max_redirects.is_some())
            + usize::from(self.effective_cookies_override().is_some())
            + usize::from(!self.encode_url)
            + usize::from(self.follow_original_method)
            + usize::from(self.follow_auth_header)
            + usize::from(self.remove_referer_on_redirect)
            + usize::from(!self.unix_socket.trim().is_empty())
            + usize::from(self.llm_content_mode.is_some())
            + usize::from(self.llm_view_mode.is_some())
            + usize::from(self.llm_parse_think_tags.is_some())
            + usize::from(!self.dns.is_default())
            + usize::from(self.proxy.is_some())
            + usize::from(self.resolve_overrides.is_some())
    }

    /// Resolves the effective LLM response content mode (per-request override > global default).
    pub fn effective_llm_content_mode(&self, app: &AppSettings) -> LlmContentMode {
        self.llm_content_mode.unwrap_or(app.llm_content_mode)
    }

    /// Resolves the effective LLM extracted layout mode (per-request override > global default).
    pub fn effective_llm_view_mode(&self, app: &AppSettings) -> LlmViewMode {
        self.llm_view_mode.unwrap_or(app.llm_view_mode)
    }

    /// Resolves whether inline `<think>...</think>` tags should be split (per-request > global).
    pub fn effective_llm_parse_think_tags(&self, app: &AppSettings) -> bool {
        self.llm_parse_think_tags
            .unwrap_or(app.llm_parse_think_tags)
    }

    /// Whether per-request DNS or proxy settings reference `{{var}}` placeholders.
    pub fn uses_network_variables(&self) -> bool {
        self.dns.uses_variables()
            || self
                .proxy
                .as_ref()
                .is_some_and(ProxySettings::uses_variables)
    }

    /// Expands `{{var}}` placeholders in per-request DNS and proxy overrides.
    pub fn resolve_network_variables(&mut self, resolver: &mut crate::vars::Resolver<'_>) {
        if let RequestDnsOverride::Custom { servers, .. } = &mut self.dns {
            for srv in servers {
                resolver.resolve_in(&mut srv.address);
                resolver.resolve_in(&mut srv.bootstrap_ip);
            }
        }
        if let Some(proxy) = &mut self.proxy {
            resolver.resolve_in(&mut proxy.url);
            resolver.resolve_in(&mut proxy.no_proxy);
        }
    }

    /// Options that select which pre-built client instance is used.
    pub fn client_key(&self) -> ClientKey {
        ClientKey {
            http_version: self.http_version,
            tls_version: self.tls_version,
            fresh_connection: self.fresh_connection,
            post_quantum: self.effective_disable_pq_override().map(|d| !d),
            verify_tls: self.verify_tls,
            cookies_enabled: self.effective_cookies_override(),
            unix_socket: self.unix_socket.trim().to_string(),
            dns: self.dns.clone(),
            proxy: self.proxy.clone(),
            resolve_overrides: self
                .resolve_overrides
                .as_ref()
                .map(|list| (self.resolve_overrides_mode, list.clone())),
        }
    }
}

/// 一组 client 里按这个键挑具体的 client：这些选项都只能在 client 构建时定死。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClientKey {
    pub http_version: HttpVersionPref,
    pub tls_version: TlsVersionPref,
    pub fresh_connection: bool,
    pub post_quantum: Option<bool>,
    pub verify_tls: Option<bool>,
    pub cookies_enabled: Option<bool>,
    pub unix_socket: String,
    pub dns: RequestDnsOverride,
    pub proxy: Option<ProxySettings>,
    pub resolve_overrides: Option<(ListMergeMode, Vec<KeyValue>)>,
}

impl Default for ClientKey {
    fn default() -> Self {
        RequestOptions::default().client_key()
    }
}

impl From<HttpVersionPref> for ClientKey {
    fn from(http_version: HttpVersionPref) -> Self {
        RequestOptions {
            http_version,
            ..Default::default()
        }
        .client_key()
    }
}

/// 发送请求的行为设置（`settings.json` 的 `request` 段）；改动后要重建 HTTP client。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestSettings {
    /// Default HTTP protocol version for requests set to `Auto`.
    #[serde(default)]
    pub http_version: HttpVersionPref,
    /// Default TLS protocol version for requests set to `Auto`.
    #[serde(default)]
    pub tls_version: TlsVersionPref,
    /// Disable post-quantum TLS key exchange by default (use classic ECDHE only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disable_post_quantum: bool,
    /// 整个请求（连接 + 读完响应）的总超时，秒；0 表示不限（默认值，见 [`default_timeout_secs`]）。
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    /// 是否自动跟随 3xx 跳转。
    #[serde(default = "default_true")]
    pub follow_redirects: bool,
    /// 跟随跳转的最大次数（仅 follow_redirects 为真时有效）。
    #[serde(default = "default_max_redirects")]
    pub max_redirects: u32,
    /// 校验 HTTPS 证书。默认**打开**（安全默认，与 curl / Postman / Insomnia 一致）：
    /// 坏证书直接握手失败。调试本地自签名接口时可在设置里关闭——关掉后仍会
    /// 解析对端证书并在有问题时提示（见 [`crate::tls`]），不是「不管了」。
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    /// 被用户关掉的默认请求头（小写 key，取值见 [`crate::http::DEFAULT_HEADERS`]）。
    /// 空表示全部启用。
    ///
    /// 存「禁用清单」而不是「启用清单」：往 `DEFAULT_HEADERS` 里加条目时，
    /// 老的 `settings.json` 不必迁移，新头自动生效。
    #[serde(default)]
    pub disabled_default_headers: Vec<String>,
    /// 代理：默认跟随系统（环境变量 / 系统设置）。
    #[serde(default)]
    pub proxy: ProxySettings,
    /// 自动保存响应的 Set-Cookie 并在后续请求中带上（按环境隔离）。
    #[serde(default = "default_true")]
    pub cookies_enabled: bool,
    /// mTLS 客户端证书，按主机匹配（见 [`crate::client_cert`]）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_certs: Vec<ClientCert>,
    /// Custom Root CA PEM certificate files trusted in addition to OS roots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_ca_certs: Vec<PathBuf>,
    /// Host DNS resolution overrides (`host` or `host:port` -> IP address).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolve_overrides: Vec<KeyValue>,
    /// Custom upstream DNS resolver configuration (defaults to OS system DNS).
    #[serde(default, skip_serializing_if = "DnsSettings::is_default")]
    pub dns: DnsSettings,
}

/// Default per-query timeout in milliseconds for custom DNS lookups.
pub const DEFAULT_DNS_TIMEOUT_MS: u64 = 3000;
/// Allowed bounds for custom DNS query timeouts in milliseconds.
pub const DNS_TIMEOUT_MS_RANGE: std::ops::RangeInclusive<u64> = 500..=30_000;

fn default_dns_timeout_ms() -> u64 {
    DEFAULT_DNS_TIMEOUT_MS
}

/// Supported DNS transport protocols for custom upstream nameservers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DnsProtocol {
    /// Standard DNS over UDP (RFC 1035, default port 53, automatic TCP fallback on truncation).
    #[default]
    Udp,
    /// DNS over TCP (RFC 1035, default port 53).
    Tcp,
    /// DNS over TLS (DoT, RFC 7858, default port 853).
    Dot,
    /// DNS over HTTPS / HTTP/2 (DoH, RFC 8484, default port 443).
    Doh,
    /// DNS over QUIC (DoQ, RFC 9250, default port 853).
    Doq,
    /// DNS over HTTP/3 (DoH3, RFC 8484 over RFC 9114, default port 443).
    Doh3,
}

impl DnsProtocol {
    pub const ALL: [DnsProtocol; 6] = [
        DnsProtocol::Udp,
        DnsProtocol::Tcp,
        DnsProtocol::Dot,
        DnsProtocol::Doh,
        DnsProtocol::Doq,
        DnsProtocol::Doh3,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            DnsProtocol::Udp => "UDP",
            DnsProtocol::Tcp => "TCP",
            DnsProtocol::Dot => "DoT",
            DnsProtocol::Doh => "DoH",
            DnsProtocol::Doq => "DoQ",
            DnsProtocol::Doh3 => "DoH3",
        }
    }

    pub const fn scheme(self) -> &'static str {
        match self {
            DnsProtocol::Udp => "udp",
            DnsProtocol::Tcp => "tcp",
            DnsProtocol::Dot => "tls",
            DnsProtocol::Doh => "https",
            DnsProtocol::Doq => "quic",
            DnsProtocol::Doh3 => "h3",
        }
    }

    pub const fn default_port(self) -> u16 {
        match self {
            DnsProtocol::Udp | DnsProtocol::Tcp => 53,
            DnsProtocol::Dot | DnsProtocol::Doq => 853,
            DnsProtocol::Doh | DnsProtocol::Doh3 => 443,
        }
    }

    pub const fn is_encrypted(self) -> bool {
        matches!(
            self,
            DnsProtocol::Dot | DnsProtocol::Doh | DnsProtocol::Doq | DnsProtocol::Doh3
        )
    }
}

/// One configured custom DNS server entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DnsServer {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Server URI or IP[:port] (e.g. `1.1.1.1`, `tcp://8.8.8.8`, `tls://dns.google`,
    /// `https://dns.google/dns-query`, `quic://dns.adguard-dns.com`, `h3://dns.google/dns-query`).
    #[serde(default)]
    pub address: String,
    /// Optional bootstrap IP used to dial hostname-based DoT/DoH/DoQ/DoH3 servers while
    /// keeping the URI hostname for TLS SNI and certificate verification.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bootstrap_ip: String,
}

impl DnsServer {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            enabled: true,
            address: address.into(),
            bootstrap_ip: String::new(),
        }
    }

    pub fn with_bootstrap(address: impl Into<String>, bootstrap_ip: impl Into<String>) -> Self {
        Self {
            enabled: true,
            address: address.into(),
            bootstrap_ip: bootstrap_ip.into(),
        }
    }

    pub fn uses_variables(&self) -> bool {
        self.address.contains("{{") || self.bootstrap_ip.contains("{{")
    }
}

/// How multiple configured custom DNS servers are queried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DnsStrategy {
    /// Query enabled servers in list order, falling back to the next server on failure.
    #[default]
    Sequential,
    /// Query all enabled servers concurrently and use the fastest valid response.
    Concurrent,
}

impl DnsStrategy {
    pub const ALL: [DnsStrategy; 2] = [DnsStrategy::Sequential, DnsStrategy::Concurrent];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or_default()
    }
}

/// IP address family strategy for custom DNS lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DnsIpStrategy {
    /// Query A and AAAA concurrently (dual-stack, IPv4 preferred ordering).
    #[default]
    DualStack,
    /// Query A (IPv4) records only.
    Ipv4Only,
    /// Query AAAA (IPv6) records only.
    Ipv6Only,
    /// Query A first; fall back to AAAA only when no IPv4 record exists.
    Ipv4First,
    /// Query AAAA first; fall back to A only when no IPv6 record exists.
    Ipv6First,
}

impl DnsIpStrategy {
    pub const ALL: [DnsIpStrategy; 5] = [
        DnsIpStrategy::DualStack,
        DnsIpStrategy::Ipv4Only,
        DnsIpStrategy::Ipv6Only,
        DnsIpStrategy::Ipv4First,
        DnsIpStrategy::Ipv6First,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or_default()
    }
}

/// DNS resolution mode for global or workspace-level settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DnsMode {
    /// Use the operating system's native resolver (`getaddrinfo`).
    #[default]
    System,
    /// Use configured custom upstream DNS servers.
    Custom,
}

impl DnsMode {
    pub const ALL: [DnsMode; 2] = [DnsMode::System, DnsMode::Custom];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or_default()
    }
}

/// Global or workspace-level DNS resolver configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DnsSettings {
    #[serde(default)]
    pub mode: DnsMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<DnsServer>,
    #[serde(default)]
    pub strategy: DnsStrategy,
    #[serde(default)]
    pub ip_strategy: DnsIpStrategy,
    #[serde(default = "default_dns_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_true")]
    pub cache_enabled: bool,
}

impl Default for DnsSettings {
    fn default() -> Self {
        Self {
            mode: DnsMode::System,
            servers: Vec::new(),
            strategy: DnsStrategy::Sequential,
            ip_strategy: DnsIpStrategy::DualStack,
            timeout_ms: DEFAULT_DNS_TIMEOUT_MS,
            cache_enabled: true,
        }
    }
}

impl DnsSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn clamped_timeout_ms(&self) -> u64 {
        self.timeout_ms
            .clamp(*DNS_TIMEOUT_MS_RANGE.start(), *DNS_TIMEOUT_MS_RANGE.end())
    }

    pub fn uses_variables(&self) -> bool {
        self.mode == DnsMode::Custom && self.servers.iter().any(DnsServer::uses_variables)
    }
}

/// Per-request DNS resolution override stored in [`RequestOptions`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RequestDnsOverride {
    /// Inherit workspace/global DNS configuration.
    #[default]
    FollowGlobal,
    /// Force the OS native resolver for this request even when global DNS is custom.
    System,
    /// Use request-specific custom upstream DNS servers.
    Custom {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        servers: Vec<DnsServer>,
        #[serde(default)]
        strategy: DnsStrategy,
        #[serde(default)]
        ip_strategy: DnsIpStrategy,
        #[serde(default = "default_dns_timeout_ms")]
        timeout_ms: u64,
        #[serde(default = "default_true")]
        cache_enabled: bool,
    },
}

impl RequestDnsOverride {
    pub fn is_default(&self) -> bool {
        matches!(self, RequestDnsOverride::FollowGlobal)
    }

    pub fn mode_index(&self) -> usize {
        match self {
            RequestDnsOverride::FollowGlobal => 0,
            RequestDnsOverride::System => 1,
            RequestDnsOverride::Custom { .. } => 2,
        }
    }

    pub fn custom_from(base: &DnsSettings) -> Self {
        RequestDnsOverride::Custom {
            servers: base.servers.clone(),
            strategy: base.strategy,
            ip_strategy: base.ip_strategy,
            timeout_ms: base.timeout_ms,
            cache_enabled: base.cache_enabled,
        }
    }

    /// Resolves the effective [`DnsSettings`] given the workspace/global fallback.
    pub fn resolve_against(&self, global: &DnsSettings) -> DnsSettings {
        match self {
            RequestDnsOverride::FollowGlobal => global.clone(),
            RequestDnsOverride::System => DnsSettings::default(),
            RequestDnsOverride::Custom {
                servers,
                strategy,
                ip_strategy,
                timeout_ms,
                cache_enabled,
            } => DnsSettings {
                mode: DnsMode::Custom,
                servers: servers.clone(),
                strategy: *strategy,
                ip_strategy: *ip_strategy,
                timeout_ms: *timeout_ms,
                cache_enabled: *cache_enabled,
            },
        }
    }

    pub fn uses_variables(&self) -> bool {
        match self {
            RequestDnsOverride::FollowGlobal | RequestDnsOverride::System => false,
            RequestDnsOverride::Custom { servers, .. } => {
                servers.iter().any(DnsServer::uses_variables)
            }
        }
    }
}

/// 一条客户端证书配置。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClientCert {
    /// 主机名，支持 `*.example.com` 通配。
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub kind: ClientCertKind,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientCertKind {
    /// PEM 证书（可含中间证书链）+ PEM 私钥。
    Pem {
        #[serde(default)]
        cert: PathBuf,
        #[serde(default)]
        key: PathBuf,
    },
    /// PKCS#12（.p12 / .pfx）。
    Pkcs12 {
        #[serde(default)]
        path: PathBuf,
        #[serde(default)]
        password: String,
    },
}

impl std::fmt::Debug for ClientCertKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pem { cert, key } => f
                .debug_struct("Pem")
                .field("cert", cert)
                .field("key", key)
                .finish(),
            Self::Pkcs12 { path, password } => f
                .debug_struct("Pkcs12")
                .field("path", path)
                .field("password", &redact_secret(password))
                .finish(),
        }
    }
}

impl Default for ClientCertKind {
    fn default() -> Self {
        ClientCertKind::Pem {
            cert: PathBuf::new(),
            key: PathBuf::new(),
        }
    }
}

/// 代理模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// 跟随系统（`HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY` 与系统代理设置）。
    #[default]
    System,
    /// 手动指定一个代理（HTTP / HTTPS / SOCKS5），所有请求都走它，例外列表除外。
    Manual,
    /// 一律直连，连环境变量里的代理也忽略。
    None,
}

impl ProxyMode {
    pub const ALL: [ProxyMode; 3] = [ProxyMode::System, ProxyMode::Manual, ProxyMode::None];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or_default()
    }
}

/// 代理设置。`url` 与 `no_proxy` 支持 `{{var}}`（构建 client 前由调用方按当前变量展开）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ProxySettings {
    #[serde(default)]
    pub mode: ProxyMode,
    /// `http://host:port`、`https://…`、`socks5://…` 或 `socks5h://…`，可带 `user:pass@`。
    #[serde(default)]
    pub url: String,
    /// 逗号分隔的直连例外：域名（含子域）、IP、CIDR，`*` 表示全部直连。
    #[serde(default)]
    pub no_proxy: String,
}

/// 代理地址不合法的原因。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProxyError {
    #[error("proxy URL is empty")]
    Empty,
    #[error("unsupported proxy scheme: {0}")]
    Scheme(String),
    #[error("invalid proxy URL: {0}")]
    Invalid(String),
}

impl ProxySettings {
    pub fn uses_variables(&self) -> bool {
        self.url.contains("{{") || self.no_proxy.contains("{{")
    }

    /// 手动模式下校验代理地址；含 `{{` 的留到展开后再说。
    pub fn validate(&self) -> Result<(), ProxyError> {
        if self.mode != ProxyMode::Manual {
            return Ok(());
        }
        let url = self.url.trim();
        if url.is_empty() {
            return Err(ProxyError::Empty);
        }
        if url.contains("{{") {
            return Ok(());
        }
        let parsed = url::Url::parse(url).map_err(|e| ProxyError::Invalid(e.to_string()))?;
        match parsed.scheme() {
            "http" | "https" | "socks5" | "socks5h" => {}
            other => return Err(ProxyError::Scheme(other.to_string())),
        }
        if parsed.host_str().is_none_or(str::is_empty) {
            return Err(ProxyError::Invalid(url.to_string()));
        }
        Ok(())
    }
}

/// 默认**不限**总超时。调接口时「慢」和「挂了」得由人来判断：卡在 30 s 上限
/// 会把一个还在跑的慢查询报成超时错误，而真正卡死的请求随时可以按取消。
fn default_timeout_secs() -> u64 {
    0
}
fn default_max_redirects() -> u32 {
    10
}
pub(crate) fn default_true() -> bool {
    true
}

impl Default for RequestSettings {
    fn default() -> Self {
        Self {
            http_version: HttpVersionPref::Auto,
            tls_version: TlsVersionPref::Auto,
            disable_post_quantum: false,
            timeout_secs: default_timeout_secs(),
            follow_redirects: true,
            max_redirects: default_max_redirects(),
            verify_tls: true,
            disabled_default_headers: Vec::new(),
            proxy: ProxySettings::default(),
            cookies_enabled: true,
            client_certs: Vec::new(),
            custom_ca_certs: Vec::new(),
            resolve_overrides: Vec::new(),
            dns: DnsSettings::default(),
        }
    }
}

impl RequestSettings {
    /// Whether proxy or custom DNS settings reference `{{var}}` placeholders.
    pub fn uses_network_variables(&self) -> bool {
        self.proxy.uses_variables() || self.dns.uses_variables()
    }

    /// Expands `{{var}}` placeholders in proxy and custom DNS server entries.
    pub fn resolve_network_variables(&mut self, resolver: &mut crate::vars::Resolver<'_>) {
        if self.proxy.uses_variables() {
            resolver.resolve_in(&mut self.proxy.url);
            resolver.resolve_in(&mut self.proxy.no_proxy);
        }
        if self.dns.uses_variables() {
            for srv in &mut self.dns.servers {
                resolver.resolve_in(&mut srv.address);
                resolver.resolve_in(&mut srv.bootstrap_ip);
            }
        }
    }
}

/// 应用设置（`settings.json`）。布局类状态在 [`WorkspaceState`]，这里只放用户显式调整的偏好。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub request: RequestSettings,
    /// Base UI font size (`rem` root size in px).
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: u32,
    /// Selected UI font family (`None` = bundled Inter, `Some(".SystemUIFont")` = OS default, or installed family).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_font_family: Option<String>,
    /// 请求 / 响应编辑器的等宽字号（px）。
    #[serde(default = "default_editor_font_size")]
    pub editor_font_size: u32,
    /// The selected monospace family, or the theme default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_font_family: Option<String>,
    /// 启动后自动向 GitHub Releases 查询一次新版本（只检查，不下载）。
    #[serde(default = "default_true")]
    pub check_updates_on_launch: bool,
    /// Unix timestamp (seconds) of the last completed update check, used to skip redundant
    /// launch checks within `PERIODIC_CHECK_INTERVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_check_at: Option<u64>,
    /// 界面语言；旧版 settings.json 没有这个字段时按跟随系统处理。
    #[serde(default)]
    pub language: LanguagePref,
    /// Application color scheme; older `settings.json` files default to [`ColorScheme::Ink`].
    #[serde(default)]
    pub color_scheme: ColorScheme,
    /// UI rendering & animation cadence mode.
    #[serde(default)]
    pub render_mode: RenderMode,
    /// 更新源；旧版 settings.json 没有这个字段时按自动（跟随界面语言）处理。
    #[serde(default)]
    pub update_source: UpdateSourcePref,
    /// 请求体编辑器自动换行。**默认开**：请求体是自己写的，横向找不到行尾比多几行更烦。
    #[serde(default = "default_true")]
    pub wrap_request_body: bool,
    /// 响应体编辑器自动换行。**默认关**：响应多是美化过的结构化文本，保持行与缩进
    /// 对齐才好扫；需要看长行时随时可以开。
    #[serde(default)]
    pub wrap_response_body: bool,
    /// 响应区顶部的时间轴展开成瀑布图（默认折叠成一行，不占正文空间）。
    #[serde(default)]
    pub timeline_expanded: bool,
    #[serde(default)]
    pub history: HistorySettings,
    /// Opt-in integration with the host OS keychain (macOS Keychain / Windows DPAPI).
    /// Disabled by default so GetCat never triggers OS keychain permission prompts unless
    /// explicitly enabled; when disabled, keys stay in a strict `0600` local file.
    #[serde(default)]
    pub use_os_keychain: bool,
    /// Opt-in cross-platform OS desktop notifications (macOS `UNUserNotificationCenter`,
    /// Windows Toast, Linux XDG notifications) for background events such as failed scheduled
    /// tasks, completed collection runs, and long-running requests. Disabled by default so
    /// GetCat never triggers OS notification permission prompts unless explicitly enabled.
    #[serde(default)]
    pub system_notifications: bool,
    /// Automatically switch to [`ColorScheme::HighContrast`] when the operating system's
    /// high-contrast / Increase Contrast accessibility setting is enabled. Preserves the
    /// user's saved `color_scheme` so turning off the OS setting restores it.
    #[serde(default = "default_true")]
    pub follow_system_high_contrast: bool,
    /// User-customized keyboard shortcuts keyed by stable action ID (e.g. `"close_tab"`).
    /// Missing keys fall back to platform defaults; an empty string explicitly unbinds the action.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shortcuts: BTreeMap<String, String>,
    /// Opt-in external secret provider CLI integration (e.g. 1Password `{{$op.<vault/item/field>}}`).
    /// Disabled by default so GetCat never spawns external CLI subprocesses unless explicitly enabled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_external_secret_providers: bool,
    /// Global default content presentation mode for LLM responses (Rendered / Extracted / Raw).
    #[serde(default)]
    pub llm_content_mode: LlmContentMode,
    /// Global default extracted layout level for LLM responses (Concise / Advanced).
    #[serde(default)]
    pub llm_view_mode: LlmViewMode,
    /// Automatically split leading `<think>...</think>` blocks from model text content.
    #[serde(default = "default_true")]
    pub llm_parse_think_tags: bool,
}

pub const UI_FONT_SIZE_RANGE: std::ops::RangeInclusive<u32> = 13..=20;
pub const DEFAULT_UI_FONT_SIZE: u32 = 16;
pub const EDITOR_FONT_SIZE_RANGE: std::ops::RangeInclusive<u32> = 10..=24;

fn default_ui_font_size() -> u32 {
    DEFAULT_UI_FONT_SIZE
}

fn default_editor_font_size() -> u32 {
    13
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            request: RequestSettings::default(),
            ui_font_size: default_ui_font_size(),
            ui_font_family: None,
            editor_font_size: default_editor_font_size(),
            editor_font_family: None,
            check_updates_on_launch: true,
            last_update_check_at: None,
            language: LanguagePref::System,
            color_scheme: ColorScheme::Ink,
            render_mode: RenderMode::Default,
            update_source: UpdateSourcePref::Auto,
            wrap_request_body: true,
            wrap_response_body: false,
            timeline_expanded: false,
            history: HistorySettings::default(),
            use_os_keychain: false,
            system_notifications: false,
            follow_system_high_contrast: true,
            shortcuts: BTreeMap::new(),
            allow_external_secret_providers: false,
            llm_content_mode: LlmContentMode::Rendered,
            llm_view_mode: LlmViewMode::Concise,
            llm_parse_think_tags: true,
        }
    }
}

/// 请求 / 响应分栏方向（spec §7.1）：左右（默认，响应区在右侧）或上下。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDirection {
    Vertical,
    #[default]
    Horizontal,
}

/// 工作区状态（`workspace.json`）：只有布局与顺序，不含任何请求内容。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceState {
    #[serde(default)]
    pub tab_order: Vec<TabId>,
    #[serde(default)]
    pub active: Option<TabId>,
    /// 侧栏宽度（逻辑像素）；None 表示用 app 层的默认值（`SIDEBAR_DEFAULT_WIDTH`）。
    #[serde(default)]
    pub sidebar_width: Option<f32>,
    /// 侧栏是否收成图标栏。首次启动默认收起：主工作区是请求 / 响应，
    /// 列表按需展开；旧文件没有此字段时同样视为收起。
    #[serde(default = "default_sidebar_collapsed")]
    pub sidebar_collapsed: bool,
    #[serde(default)]
    pub theme: ThemePref,
    /// 请求 / 响应分栏方向；旧文件没有此字段时为左右（响应区在右侧）。
    #[serde(default)]
    pub split: SplitDirection,
    /// 标签栏行数：1 = 单行横向滚动，[`MAX_TAB_ROWS`] = 多行分页。
    /// 旧文件没有此字段时为单行；越界值读入后夹回合法范围。
    #[serde(default = "default_tab_rows")]
    pub tab_rows: u8,
    /// 侧栏里展开着的文件夹。指向已删除文件夹的 id 无害，读入时忽略。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expanded_folders: Vec<Ulid>,
    /// Split layout of the main area. Absent in older files (a single pane); `tab_order` and
    /// `active` stay written so an older build still restores every tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dock_layout: Option<SavedDockNode>,
    /// Last active environment id for this workspace (persisted in local UI state so switching
    /// environments never dirties shared Git environment files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_environment: Option<Ulid>,
    /// Tabs pinned by the user (skipped by close-active-tab until unpinned).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_tabs: Vec<TabId>,
}

/// 标签栏多行模式的行数上限。再多行标签栏就该自己占半屏了。
pub const MAX_TAB_ROWS: u8 = 3;

fn default_tab_rows() -> u8 {
    1
}

fn default_sidebar_collapsed() -> bool {
    true
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            tab_order: Vec::new(),
            active: None,
            sidebar_width: None,
            sidebar_collapsed: default_sidebar_collapsed(),
            theme: ThemePref::default(),
            split: SplitDirection::default(),
            tab_rows: default_tab_rows(),
            expanded_folders: Vec::new(),
            dock_layout: None,
            active_environment: None,
            pinned_tabs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResponseMeta {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub duration: Duration,
    /// 首个 body 字节到达的耗时（TTFB）。空 body 的响应为 None。
    pub ttfb: Option<Duration>,
    pub body_len: u64,
    pub content_type: Option<String>,
    /// 实际协商到的版本（"HTTP/1.1" / "HTTP/2"）。选了 Auto 时这是唯一能知道
    /// 到底走了哪条路的地方。
    pub http_version: Option<String>,
    /// 对端叶子证书；只有 https 且握手成功才有。响应不落盘，所以这里放
    /// 解析好的结构没有兼容负担。
    ///
    /// Box 是因为它有近 240 字节，而绝大多数请求（http、以及不看证书的场景）
    /// 用不上——inline 会把整个 `ResponseState` 撑到每次移动都拖着这坨。
    pub certificate: Option<Box<CertificateInfo>>,
    /// 分阶段时间轴（DNS / TCP / TLS / 等待 / 下载）。
    pub timeline: Option<Box<crate::http::Timeline>>,
    /// 连接信息：远端地址、最终 URL、真实协商的 TLS 参数。
    pub connection: Option<Box<ConnectionInfo>>,
    /// Passive diagnostics from the final response.
    pub diagnostics: Option<Box<crate::http::ResponseDiagnostics>>,
}

/// 一次响应所走连接的信息。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConnectionInfo {
    /// 对端 IP:端口（走代理时是代理的地址）
    pub remote_addr: Option<String>,
    /// 跟随跳转后的最终 URL
    pub final_url: String,
    /// 本次 https 连接协商出的 TLS 参数；明文 http 为 None
    pub tls: Option<crate::http::TlsDetails>,
    /// DNS resolution details for this connection (or the earlier connection when reused).
    pub dns: Option<crate::dns::DnsDetails>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::McpVersion;

    #[test]
    fn history_settings_default_and_old_files() {
        let old: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.history, HistorySettings::default());
        assert_eq!(old.history.max_entries, 200);
        assert!(!old.history.save_responses);
        let wild = HistorySettings {
            max_entries: 1,
            save_responses: true,
            max_body_kb: 1_000_000,
        }
        .clamped();
        assert_eq!(wild.max_entries, 10);
        assert_eq!(wild.max_body_kb, 2048);
        assert_eq!(HistorySettings::default().max_body_bytes(), 1024 * 1024);
        // 旧历史条目没有 response 字段；新条目没有响应时也不写这个字段
        let entry: HistoryEntry = serde_json::from_str(
            r#"{"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","timestamp":1,"draft":{"method":"GET","url":""}}"#,
        )
        .unwrap();
        assert!(entry.response.is_none());
        assert!(!serde_json::to_string(&entry).unwrap().contains("response"));
    }

    #[test]
    fn method_roundtrip() {
        for m in Method::ALL {
            assert_eq!(Method::parse(m.as_str()), Some(m));
        }
        assert_eq!(Method::parse("get"), Some(Method::Get));
        assert_eq!(Method::parse("BREW"), None);
    }

    /// 标签栏的 method 角标列只有 40 px，缩写不能比它还宽。
    #[test]
    fn method_short_names_fit_the_tab_badge() {
        for m in Method::ALL {
            assert!(m.short().len() <= 5, "{} 太长，会挤掉标签标题", m.short());
        }
        assert_eq!(Method::Delete.short(), "DEL");
        assert_eq!(Method::Options.short(), "OPT");
        // 本来就短的不动，保持和侧栏的 method 列一致
        assert_eq!(Method::Get.short(), "GET");
        assert_eq!(Method::Patch.short(), "PATCH");
    }

    #[test]
    fn http_version_pref_defaults_to_auto() {
        assert_eq!(HttpVersionPref::default(), HttpVersionPref::Auto);
        // ALL 的顺序就是下拉菜单顺序，Auto 排最前
        assert_eq!(HttpVersionPref::ALL[0], HttpVersionPref::Auto);
        // 协议名照写不翻译
        assert_eq!(HttpVersionPref::Http1.label(), "HTTP/1.1");
        assert_eq!(HttpVersionPref::Http2.label(), "HTTP/2");
    }

    /// `ALL` 的顺序就是格式分段控件上的位置，UI 靠下标做选中与切换。
    #[test]
    fn raw_format_roundtrips_through_index() {
        for (ix, format) in RawFormat::ALL.iter().enumerate() {
            assert_eq!(format.index(), ix);
            assert_eq!(RawFormat::from_index(ix), *format);
        }
        assert_eq!(RawFormat::ALL[0], RawFormat::Json, "JSON 排在第一位");
        // 越界回落到 JSON，不 panic
        assert_eq!(RawFormat::from_index(99), RawFormat::Json);
    }

    #[test]
    fn key_value_defaults_enabled() {
        let kv = KeyValue::new("a", "b");
        assert!(kv.enabled);
        assert_eq!(kv.key, "a");
    }

    #[test]
    fn draft_default_is_empty_get() {
        let d = RequestDraft::default();
        assert_eq!(d.method, Method::Get);
        assert!(d.url.is_empty());
        assert_eq!(d.body, BodyKind::None);
    }

    #[test]
    fn draft_serde_roundtrip() {
        let d = RequestDraft {
            method: Method::Post,
            url: "https://x.com/{id}".into(),
            path_params: vec![KeyValue::new("id", "1")],
            params: vec![KeyValue::new("q", "v")],
            headers: vec![KeyValue {
                enabled: false,
                ..KeyValue::new("X", "1")
            }],
            disabled_global_headers: vec!["x-ignored".into()],
            auth: AuthConfig::Bearer {
                token: "tok-123".into(),
            },
            body: BodyKind::Raw {
                format: RawFormat::Json,
                text: "{}".into(),
            },
            pre_ops: Vec::new(),
            post_ops: Vec::new(),
            pre_script: ScriptSlot::default(),
            post_script: ScriptSlot::default(),
            kind: RequestKind::Http,
            mcp: McpSettings::default(),
            diag: DiagSettings::default(),
            grpc: GrpcSettings::default(),
            socketio: SocketIoSettings::default(),
            mqtt: MqttSettings::default(),
            stun_turn: StunTurnSettings::default(),
            webrtc: WebRtcSettings::default(),
            s3: S3Settings::default(),
            webdav: WebDavSettings::default(),
            ws_messages: vec![WsTemplate {
                name: "ping".into(),
                text: r#"{"op":"ping"}"#.into(),
            }],
            options: RequestOptions {
                http_version: HttpVersionPref::Http2,
                tls_version: TlsVersionPref::Tls13,
                security_probe: true,
                fresh_connection: true,
                disable_post_quantum: true,
                ..Default::default()
            },
            description: String::new(),
        };
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains(r#""http_version":"http2""#), "{json}");
        assert!(json.contains(r#""tls_version":"tls13""#), "{json}");
        let back: RequestDraft = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
        // 没有模板时不写进 JSON，旧草稿读出来为空
        assert!(
            !serde_json::to_string(&RequestDraft::default())
                .unwrap()
                .contains("ws_messages")
        );

        // 请求选项全是默认值时不写进 JSON；旧草稿读出来是默认选项
        assert!(
            !serde_json::to_string(&RequestDraft::default())
                .unwrap()
                .contains("options")
        );
        let partial: RequestDraft = serde_json::from_str(
            r#"{"method":"GET","url":"https://x","options":{"tls_version":"tls12"}}"#,
        )
        .unwrap();
        assert_eq!(partial.options.tls_version, TlsVersionPref::Tls12);
        assert_eq!(partial.options.http_version, HttpVersionPref::Auto);

        // 旧版草稿没有 auth 字段时按「继承」读（无文件夹时等同无鉴权），且继承不序列化进 JSON
        let legacy: RequestDraft =
            serde_json::from_str(r#"{"method":"GET","url":"https://x"}"#).unwrap();
        assert_eq!(legacy.auth, AuthConfig::Inherit);
        assert!(!serde_json::to_string(&legacy).unwrap().contains("\"auth\""));
    }

    #[test]
    fn ops_serde_round_trip_and_legacy_drafts_have_no_ops() {
        let legacy: RequestDraft =
            serde_json::from_str(r#"{"method":"GET","url":"https://x"}"#).unwrap();
        assert!(legacy.pre_ops.is_empty() && legacy.post_ops.is_empty());

        let d = RequestDraft {
            pre_ops: vec![PreOp {
                enabled: true,
                kind: PreOpKind::SetVariable {
                    scope: VarScope::Environment,
                    key: "ts".into(),
                    value: "{{$timestamp}}".into(),
                },
            }],
            post_ops: vec![
                PostOp {
                    enabled: true,
                    kind: PostOpKind::Extract {
                        scope: VarScope::Global,
                        key: "token".into(),
                        source: ResponseSource::JsonPath {
                            path: "$.data.token".into(),
                        },
                    },
                },
                PostOp {
                    enabled: false,
                    kind: PostOpKind::Assert {
                        subject: ResponseSource::Status,
                        op: AssertOp::Equals,
                        expected: "200".into(),
                    },
                },
            ],
            ..Default::default()
        };
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains(r#""kind":"extract""#), "{json}");
        assert!(json.contains(r#""kind":"json_path""#), "{json}");
        assert!(json.contains(r#""op":"equals""#), "{json}");
        let back: RequestDraft = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
        // 缺 enabled 时默认启用
        let op: PostOp = serde_json::from_str(
            r#"{"kind":"assert","subject":{"kind":"status"},"op":"exists","expected":""}"#,
        )
        .unwrap();
        assert!(op.enabled);
    }

    /// 前置操作与后置操作同形：`enabled` + 平铺的 `kind` tag，以后加种类不用自定义反序列化。
    #[test]
    fn pre_op_is_kind_tagged_like_post_op() {
        let op = PreOp {
            enabled: true,
            kind: PreOpKind::SetVariable {
                scope: VarScope::Global,
                key: "a".into(),
                value: "1".into(),
            },
        };
        let json = serde_json::to_string(&op).unwrap();
        assert_eq!(
            json,
            r#"{"enabled":true,"kind":"set_variable","scope":"global","key":"a","value":"1"}"#
        );
        assert_eq!(serde_json::from_str::<PreOp>(&json).unwrap(), op);
        // 缺 enabled 默认启用，缺 value 默认空串
        let minimal: PreOp =
            serde_json::from_str(r#"{"kind":"set_variable","scope":"group","key":"k"}"#).unwrap();
        assert_eq!(
            minimal,
            PreOp {
                enabled: true,
                kind: PreOpKind::SetVariable {
                    scope: VarScope::Folder,
                    key: "k".into(),
                    value: String::new(),
                },
            }
        );
        // 没有 kind 的旧形态不再接受（尚未发布，不做兼容）
        assert!(serde_json::from_str::<PreOp>(r#"{"scope":"global","key":"a"}"#).is_err());
    }

    #[test]
    fn context_stacks_globals_folders_and_active_environment() {
        let grp = Ulid::generate();
        let env = Environment {
            variables: vec![Variable::new("a", "env")],
            ..Environment::new("dev")
        };
        let inactive = Environment {
            variables: vec![Variable::new("a", "inactive")],
            ..Environment::new("prod")
        };
        let mut sets = VariableSets {
            globals: vec![Variable::new("a", "g"), Variable::new("b", "g")],
            environments: vec![inactive, env.clone()],
            active_environment: None,
            folders: BTreeMap::from([(grp, vec![Variable::new("b", "grp")])]),
            groups: BTreeMap::new(),
            ..Default::default()
        };
        let resolve = |sets: &VariableSets, chain: &[Ulid]| {
            let ctx = sets.context(chain);
            crate::vars::Resolver::new(&ctx)
                .resolve("{{a}}/{{b}}")
                .into_owned()
        };
        // 没激活环境：环境层为空，未激活的环境不参与
        assert_eq!(resolve(&sets, &[]), "g/g");
        assert_eq!(resolve(&sets, &[grp]), "g/grp");
        sets.active_environment = Some(env.id);
        assert_eq!(resolve(&sets, &[grp]), "env/grp");
        assert_eq!(resolve(&sets, &[Ulid::generate()]), "env/g");
    }

    #[test]
    fn raw_format_content_types() {
        assert_eq!(RawFormat::Json.content_type(), "application/json");
        assert_eq!(RawFormat::Text.content_type(), "text/plain");
        assert_eq!(RawFormat::Xml.content_type(), "application/xml");
    }

    #[test]
    fn form_body_serde_roundtrip() {
        let d = RequestDraft {
            body: BodyKind::FormUrlEncoded {
                fields: vec![KeyValue::new("a", "1")],
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains("\"kind\":\"form_url_encoded\""), "{}", json);
        let back: RequestDraft = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn saved_request_serde_roundtrip_keeps_reserved_fields() {
        let mut req = SavedRequest::new(
            "用户列表",
            RequestDraft {
                method: Method::Get,
                url: "https://api.example.com/users/{id}".into(),
                path_params: vec![KeyValue::new("id", "1")],
                ..Default::default()
            },
        );
        req.group = Some("users".into());
        req.source = Some(Source {
            kind: SourceKind::OpenApi,
            spec: "https://api.example.com/openapi.json".into(),
            operation_id: Some("listUsers".into()),
            server: None,
        });
        assert_eq!(req.created_at, req.updated_at);
        let json = serde_json::to_string(&req).unwrap();
        // ULID 以 26 字符字符串落盘
        assert!(json.contains(&format!("\"id\":\"{}\"", req.id)), "{json}");
        let back: SavedRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn tab_draft_and_workspace_state_tolerate_missing_fields() {
        let id = Ulid::generate();
        let minimal = format!(r#"{{"id":"{id}","draft":{{"method":"GET","url":""}}}}"#);
        let draft: TabDraft = serde_json::from_str(&minimal).unwrap();
        assert_eq!(draft.id, id);
        assert_eq!(draft.saved_id, None);
        assert!(!draft.dirty);

        let ws: WorkspaceState = serde_json::from_str("{}").unwrap();
        assert_eq!(ws, WorkspaceState::default());
        assert_eq!(ws.theme, ThemePref::System);
        // 旧 workspace.json 没有 tab_rows：单行，与改动前的标签栏一致
        assert_eq!(ws.tab_rows, 1);
        let rows: WorkspaceState = serde_json::from_str(r#"{"tab_rows":3}"#).unwrap();
        assert_eq!(rows.tab_rows, MAX_TAB_ROWS);
        // 首次启动侧栏收成图标栏；旧文件缺字段时同样收起
        assert!(ws.sidebar_collapsed);
        let expanded: WorkspaceState =
            serde_json::from_str(r#"{"sidebar_collapsed": false}"#).unwrap();
        assert!(!expanded.sidebar_collapsed);
    }

    #[test]
    fn app_settings_tolerate_missing_fields_and_round_trip() {
        let s: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(s, AppSettings::default());
        // 默认不限：慢接口不该被报成超时，卡死的随时可以取消
        assert_eq!(s.request.timeout_secs, 0);
        assert!(s.request.follow_redirects);
        assert_eq!(s.request.max_redirects, 10);
        // 默认打开（安全默认）：坏证书直接握手失败；调自签接口在设置里显式关
        assert!(s.request.verify_tls);
        // 空清单 = 默认头全启用；老 settings.json 没有这个字段时就落到这里
        assert!(s.request.disabled_default_headers.is_empty());
        assert_eq!(s.ui_font_size, 16);
        assert_eq!(s.ui_font_family, None);
        assert_eq!(s.editor_font_size, 13);
        assert!(s.check_updates_on_launch);
        // 请求体默认换行、响应体默认不换行；两者都能被老 settings.json 的缺字段兜住
        assert!(s.wrap_request_body);
        assert!(!s.wrap_response_body);

        // 老配置里显式关过的必须原样保留：改默认值不该动用户已经做过的选择
        let partial: AppSettings = serde_json::from_str(
            r#"{"request":{"verify_tls":false},"editor_font_size":16,"check_updates_on_launch":false}"#,
        )
        .unwrap();
        assert!(!partial.request.verify_tls);
        assert_eq!(partial.request.timeout_secs, 0);
        assert!(partial.request.disabled_default_headers.is_empty());

        // 关掉过默认头的配置读回来要原样保留
        let disabled: AppSettings = serde_json::from_str(
            r#"{"request":{"disabled_default_headers":["user-agent","connection"]}}"#,
        )
        .unwrap();
        assert_eq!(
            disabled.request.disabled_default_headers,
            ["user-agent", "connection"]
        );
        assert_eq!(partial.ui_font_size, 16);
        assert_eq!(partial.ui_font_family, None);
        assert_eq!(partial.editor_font_size, 16);
        assert!(!partial.check_updates_on_launch);

        let back: AppSettings =
            serde_json::from_str(&serde_json::to_string(&partial).unwrap()).unwrap();
        assert_eq!(back, partial);
    }

    #[test]
    fn theme_pref_cycles_and_serializes_snake_case() {
        assert_eq!(ThemePref::System.next(), ThemePref::Light);
        assert_eq!(ThemePref::Light.next(), ThemePref::Dark);
        assert_eq!(ThemePref::Dark.next(), ThemePref::System);
        assert_eq!(serde_json::to_string(&ThemePref::Dark).unwrap(), "\"dark\"");
    }

    /// 语言偏好序列化成 BCP 47 标签；旧 settings.json 没有 language 字段时回落到跟随系统。
    #[test]
    fn language_pref_serializes_as_language_tag_and_defaults_to_system() {
        assert_eq!(
            serde_json::to_string(&LanguagePref::Chinese).unwrap(),
            "\"zh-CN\""
        );
        assert_eq!(
            serde_json::to_string(&LanguagePref::English).unwrap(),
            "\"en\""
        );
        assert_eq!(
            serde_json::to_string(&LanguagePref::Japanese).unwrap(),
            "\"ja\""
        );
        assert_eq!(
            serde_json::from_str::<LanguagePref>("\"ja\"").unwrap(),
            LanguagePref::Japanese
        );
        assert_eq!(
            serde_json::to_string(&LanguagePref::TraditionalChinese).unwrap(),
            "\"zh-TW\""
        );
        assert_eq!(
            serde_json::from_str::<LanguagePref>("\"zh-TW\"").unwrap(),
            LanguagePref::TraditionalChinese
        );
        assert_eq!(
            serde_json::to_string(&LanguagePref::French).unwrap(),
            "\"fr\""
        );
        assert_eq!(
            serde_json::from_str::<LanguagePref>("\"fr\"").unwrap(),
            LanguagePref::French
        );
        assert_eq!(
            serde_json::to_string(&LanguagePref::German).unwrap(),
            "\"de\""
        );
        assert_eq!(
            serde_json::from_str::<LanguagePref>("\"de\"").unwrap(),
            LanguagePref::German
        );
        assert_eq!(
            serde_json::to_string(&LanguagePref::Spanish).unwrap(),
            "\"es\""
        );
        assert_eq!(
            serde_json::from_str::<LanguagePref>("\"es\"").unwrap(),
            LanguagePref::Spanish
        );
        assert_eq!(
            serde_json::from_str::<LanguagePref>("\"system\"").unwrap(),
            LanguagePref::System
        );
        // 设置面板按 ALL 出下拉项：每个变体都要在里面，且没有重复
        assert_eq!(LanguagePref::ALL.len(), 8);
        assert!(LanguagePref::ALL.contains(&LanguagePref::French));
        assert!(LanguagePref::ALL.contains(&LanguagePref::German));
        assert!(LanguagePref::ALL.contains(&LanguagePref::Spanish));
        assert!(LanguagePref::ALL.contains(&LanguagePref::Japanese));
        assert!(LanguagePref::ALL.contains(&LanguagePref::TraditionalChinese));
        for pref in LanguagePref::ALL {
            assert_eq!(
                serde_json::to_string(&pref).unwrap(),
                format!("\"{}\"", pref.code())
            );
        }
        let legacy: AppSettings =
            serde_json::from_str(r#"{"editor_font_size":14,"check_updates_on_launch":false}"#)
                .unwrap();
        assert_eq!(legacy.language, LanguagePref::System);
        assert_eq!(legacy.editor_font_size, 14);
        assert!(legacy.wrap_request_body);
        assert!(!legacy.wrap_response_body);
    }

    /// 更新源偏好序列化 snake_case；旧 settings.json 没有 update_source 字段时回落到自动。
    #[test]
    fn update_source_pref_serializes_snake_case_and_defaults_to_auto() {
        assert_eq!(
            serde_json::to_string(&UpdateSourcePref::ChinaMirror).unwrap(),
            "\"china_mirror\""
        );
        assert_eq!(
            serde_json::from_str::<UpdateSourcePref>("\"global\"").unwrap(),
            UpdateSourcePref::Global
        );
        assert_eq!(
            serde_json::from_str::<UpdateSourcePref>("\"auto\"").unwrap(),
            UpdateSourcePref::Auto
        );
        let legacy: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.update_source, UpdateSourcePref::Auto);
        let back: AppSettings =
            serde_json::from_str(&serde_json::to_string(&legacy).unwrap()).unwrap();
        assert_eq!(back.update_source, UpdateSourcePref::Auto);
    }

    #[test]
    fn render_mode_defaults_to_default_and_roundtrips() {
        let legacy: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.render_mode, RenderMode::Default);
        assert_eq!(
            serde_json::to_string(&RenderMode::Default).unwrap(),
            "\"default\""
        );
        assert_eq!(
            serde_json::to_string(&RenderMode::Quality).unwrap(),
            "\"quality\""
        );
        assert_eq!(
            serde_json::from_str::<RenderMode>("\"quality\"").unwrap(),
            RenderMode::Quality
        );
        let quality = AppSettings {
            render_mode: RenderMode::Quality,
            ..AppSettings::default()
        };
        let back: AppSettings =
            serde_json::from_str(&serde_json::to_string(&quality).unwrap()).unwrap();
        assert_eq!(back.render_mode, RenderMode::Quality);
    }

    #[test]
    fn now_ms_is_after_2026() {
        assert!(now_ms() > 1_767_225_600_000); // 2026-01-01T00:00:00Z
    }

    #[test]
    fn split_direction_defaults_to_horizontal_and_roundtrips() {
        // 响应区默认在右侧：没有 split 字段的旧 workspace.json 也按左右处理
        let ws: WorkspaceState = serde_json::from_str("{}").unwrap();
        assert_eq!(ws.split, SplitDirection::Horizontal);
        let ws: WorkspaceState = serde_json::from_str(r#"{"split":"horizontal"}"#).unwrap();
        assert_eq!(ws.split, SplitDirection::Horizontal);
        assert_eq!(
            serde_json::to_string(&SplitDirection::Horizontal).unwrap(),
            "\"horizontal\""
        );
    }

    #[test]
    fn key_value_description_defaults_empty_and_is_skipped_when_empty() {
        let kv: KeyValue =
            serde_json::from_str(r#"{"key":"a","value":"b","enabled":true}"#).unwrap();
        assert_eq!(kv.description, "");
        let json = serde_json::to_string(&KeyValue::new("a", "b")).unwrap();
        assert!(!json.contains("description"), "{json}");
        let with = KeyValue {
            description: "备注".into(),
            ..KeyValue::new("a", "b")
        };
        let back: KeyValue = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back, with);
    }

    #[test]
    fn form_data_body_serde_roundtrip() {
        let d = RequestDraft {
            body: BodyKind::FormData {
                fields: vec![
                    FormField::text("note", "hi"),
                    FormField {
                        description: "头像".into(),
                        ..FormField::file("avatar", PathBuf::from("/tmp/a.png"))
                    },
                    FormField {
                        enabled: false,
                        ..FormField::text("off", "")
                    },
                ],
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains(r#""kind":"form_data""#), "{json}");
        assert!(json.contains(r#""kind":"file""#), "{json}");
        assert!(json.contains(r#""kind":"text""#), "{json}");
        let back: RequestDraft = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn legacy_file_body_loads_as_binary_and_saves_as_binary() {
        let legacy = r#"{"method":"POST","url":"","body":{"kind":"file","path":"/tmp/x.bin","content_type":null}}"#;
        let d: RequestDraft = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            d.body,
            BodyKind::Binary {
                path: PathBuf::from("/tmp/x.bin"),
                content_type: None
            }
        );
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains(r#""kind":"binary""#), "{json}");
        assert!(!json.contains(r#""kind":"file""#), "{json}");
    }

    #[test]
    fn form_value_defaults_to_empty_text() {
        assert_eq!(
            FormValue::default(),
            FormValue::Text {
                value: String::new()
            }
        );
        let f = FormField::file("doc", PathBuf::from("/tmp/d.pdf"));
        assert!(f.enabled);
        assert_eq!(
            f.value,
            FormValue::File {
                path: "/tmp/d.pdf".into(),
                content_type: None
            }
        );
    }

    #[test]
    fn variable_defaults_and_serde_skip_empty_flags() {
        let v: Variable = serde_json::from_str(r#"{"key":"a"}"#).unwrap();
        assert_eq!(v.value, "");
        assert!(v.enabled);
        assert!(!v.secret);
        let json = serde_json::to_string(&Variable::new("a", "b")).unwrap();
        assert!(!json.contains("secret"), "{json}");
        assert!(!json.contains("description"), "{json}");
        let s = Variable {
            secret: true,
            ..Variable::new("t", "x")
        };
        let back: Variable = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn variable_sets_tolerate_missing_fields_and_round_trip() {
        let empty: VariableSets = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, VariableSets::default());
        let mut sets = VariableSets::default();
        let env = Environment::new("dev");
        sets.active_environment = Some(env.id);
        sets.environments.push(env);
        sets.globals.push(Variable::new("host", "h"));
        let folder = Ulid::generate();
        sets.folders
            .insert(folder, vec![Variable::new("code", "418")]);
        let back: VariableSets =
            serde_json::from_str(&serde_json::to_string(&sets).unwrap()).unwrap();
        assert_eq!(back, sets);
        assert_eq!(back.active_env().map(|e| e.name.as_str()), Some("dev"));
        assert_eq!(back.folder_vars(folder).len(), 1);
        assert!(back.folder_vars(Ulid::generate()).is_empty());
        // 旧的 groups 为空时不写出
        assert!(!serde_json::to_string(&sets).unwrap().contains("\"groups\""));
    }

    #[test]
    fn set_var_updates_value_keeps_flags_and_reports_unavailable_scopes() {
        let mut sets = VariableSets::default();
        // 没有激活环境 / 没有分类：写不进去
        assert!(!sets.set_var(VarScope::Environment, None, "k", "v"));
        assert!(!sets.set_var(VarScope::Folder, None, "k", "v"));
        assert!(sets.set_var(VarScope::Global, None, "k", "v"));
        assert_eq!(sets.globals, vec![Variable::new("k", "v")]);
        // 已有的 key：只改值，secret / description 保留
        sets.globals[0].secret = true;
        sets.globals[0].description = "d".into();
        assert!(sets.set_var(VarScope::Global, None, "k", "v2"));
        assert_eq!(sets.globals.len(), 1);
        assert_eq!(sets.globals[0].value, "v2");
        assert!(sets.globals[0].secret);
        assert_eq!(sets.globals[0].description, "d");
        // 文件夹：按 id 建条目
        let g = Ulid::generate();
        assert!(sets.set_var(VarScope::Folder, Some(g), "code", "1"));
        assert_eq!(sets.folder_vars(g)[0].value, "1");
        // 环境：写进激活的那个
        let env = Environment::new("dev");
        sets.active_environment = Some(env.id);
        sets.environments.push(env);
        assert!(sets.set_var(VarScope::Environment, None, "token", "t"));
        assert_eq!(sets.active_env().unwrap().variables[0].key, "token");
    }

    /// `set_var` 要写到替换真正会读的那一行：`VarContext` 读第一条**启用**的同名行。
    #[test]
    fn set_var_targets_the_row_substitution_reads() {
        let off = |k: &str, v: &str| Variable {
            enabled: false,
            ..Variable::new(k, v)
        };
        // 禁用行在前、启用行在后：改启用行，禁用行不动
        let mut sets = VariableSets {
            globals: vec![off("k", "old-off"), Variable::new("k", "old-on")],
            ..Default::default()
        };
        assert!(sets.set_var(VarScope::Global, None, "k", "new"));
        assert_eq!(
            sets.globals,
            vec![off("k", "old-off"), Variable::new("k", "new")]
        );
        let ctx = sets.context(&[]);
        assert_eq!(crate::vars::Resolver::new(&ctx).resolve("{{k}}"), "new");

        // 只有禁用行：改第一条并重新启用，secret / description 保留
        let mut sets = VariableSets {
            globals: vec![
                Variable {
                    secret: true,
                    description: "d".into(),
                    ..off("k", "a")
                },
                off("k", "b"),
            ],
            ..Default::default()
        };
        assert!(sets.set_var(VarScope::Global, None, "k", "new"));
        assert_eq!(
            sets.globals,
            vec![
                Variable {
                    secret: true,
                    description: "d".into(),
                    ..Variable::new("k", "new")
                },
                off("k", "b"),
            ]
        );
        let ctx = sets.context(&[]);
        assert_eq!(crate::vars::Resolver::new(&ctx).resolve("{{k}}"), "new");
    }

    /// 手改坏的 variables.json 里某个环境缺 id / name、某个变量缺 key，不该让整个文件被隔离。
    #[test]
    fn environment_and_variable_tolerate_missing_identity_fields() {
        let sets: VariableSets =
            serde_json::from_str(r#"{"environments":[{"variables":[]}]}"#).unwrap();
        assert_eq!(sets.environments.len(), 1);
        assert_eq!(sets.environments[0].name, "");
        assert!(sets.environments[0].variables.is_empty());
        let other: VariableSets =
            serde_json::from_str(r#"{"environments":[{"variables":[]}]}"#).unwrap();
        assert_ne!(
            sets.environments[0].id, other.environments[0].id,
            "缺 id 时每次生成新的"
        );
        let v: Variable = serde_json::from_str(r#"{"value":"x"}"#).unwrap();
        assert_eq!(v.key, "");
        assert_eq!(v.value, "x");
    }

    #[test]
    fn var_scope_folder_keeps_legacy_wire_name() {
        assert_eq!(
            serde_json::from_str::<VarScope>("\"group\"").unwrap(),
            VarScope::Folder
        );
        assert_eq!(
            serde_json::to_string(&VarScope::Folder).unwrap(),
            "\"group\""
        );
    }

    #[test]
    fn remove_folder_drops_its_variables() {
        let mut sets = VariableSets::default();
        let (a, b) = (Ulid::generate(), Ulid::generate());
        sets.folders.insert(a, vec![Variable::new("x", "1")]);
        sets.folders.insert(b, vec![Variable::new("y", "2")]);
        sets.remove_folder(a);
        assert!(sets.folder_vars(a).is_empty());
        assert_eq!(sets.folder_vars(b).len(), 1);
    }

    #[test]
    fn unique_env_name_appends_counter() {
        let mut sets = VariableSets::default();
        assert_eq!(sets.unique_env_name("dev"), "dev");
        sets.environments.push(Environment::new("dev"));
        assert_eq!(sets.unique_env_name("dev"), "dev 2");
        sets.environments.push(Environment::new("dev 2"));
        assert_eq!(sets.unique_env_name("dev"), "dev 3");
    }

    #[test]
    fn kind_defaults_to_http_and_is_omitted_from_json() {
        let d = RequestDraft::default();
        assert_eq!(d.kind, RequestKind::Http);
        let json = serde_json::to_value(&d).unwrap();
        assert!(json.get("kind").is_none());
        assert!(json.get("mcp").is_none());
    }

    #[test]
    fn kind_and_mcp_version_round_trip() {
        let d = RequestDraft {
            kind: RequestKind::Mcp,
            mcp: McpSettings {
                version: McpVersion::Session2025,
                ..Default::default()
            },
            ..Default::default()
        };
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["kind"], "mcp");
        assert_eq!(json["mcp"]["version"], "session2025");
        assert_eq!(serde_json::from_value::<RequestDraft>(json).unwrap(), d);

        // Legacy saved drafts without `transport` or `stdio` still deserialize cleanly.
        let legacy: RequestDraft = serde_json::from_str(
            r#"{"method":"GET","kind":"mcp","url":"https://h/mcp","mcp":{"version":"stateless2026"}}"#,
        )
        .unwrap();
        assert_eq!(
            legacy.mcp.transport,
            crate::mcp::McpTransport::StreamableHttp
        );
        assert_eq!(legacy.mcp.version, McpVersion::Stateless2026);
        assert!(legacy.mcp.stdio.is_default());

        // Stdio config round-trips cleanly.
        let stdio_draft = RequestDraft {
            kind: RequestKind::Mcp,
            mcp: McpSettings {
                transport: crate::mcp::McpTransport::Stdio,
                version: McpVersion::Auto,
                stdio: McpStdioConfig {
                    command: "npx".into(),
                    args: vec!["-y".into(), "server".into()],
                    cwd: "/tmp".into(),
                    env: vec![KeyValue::new("API_KEY", "secret")],
                    inherit_env: false,
                },
            },
            ..Default::default()
        };
        let stdio_json = serde_json::to_value(&stdio_draft).unwrap();
        assert_eq!(stdio_json["mcp"]["transport"], "stdio");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(stdio_json).unwrap(),
            stdio_draft
        );
    }

    #[test]
    fn legacy_ws_url_without_kind_resolves_to_websocket() {
        let d: RequestDraft =
            serde_json::from_str(r#"{"method":"GET","url":"wss://x/y"}"#).unwrap();
        assert_eq!(d.kind, RequestKind::Http);
        assert_eq!(d.resolved_kind(), RequestKind::WebSocket);
        assert_eq!(d.badge(), RequestBadge::WebSocket);
    }

    #[test]
    fn explicit_mcp_kind_wins_and_badges_label() {
        let d = RequestDraft {
            kind: RequestKind::Mcp,
            url: "https://h/mcp".into(),
            ..Default::default()
        };
        assert_eq!(d.badge().label(), "MCP");
        assert_eq!(RequestBadge::Method(Method::Delete).short(), "DEL");
        assert_eq!(RequestBadge::Method(Method::Post).label(), "POST");
    }

    #[test]
    fn diagnostics_kind_and_settings_round_trip() {
        let default_draft = RequestDraft::default();
        let default_json = serde_json::to_value(&default_draft).unwrap();
        assert!(default_json.get("diag").is_none());

        let d = RequestDraft {
            kind: RequestKind::Diagnostics,
            url: "api.example.com".into(),
            diag: DiagSettings {
                ip_family: DiagIpFamily::Ipv6,
                max_hops: 20,
                probes_per_hop: 2,
                resolve_ptr: false,
                public_dns: "8.8.8.8".into(),
            },
            ..Default::default()
        };
        assert!(!d.resolved_kind().is_http());
        assert_eq!(d.badge(), RequestBadge::Diagnostics);
        assert_eq!(d.badge().label(), "DIAG");
        assert_eq!(d.badge().short(), "DIAG");
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["kind"], "diagnostics");
        assert_eq!(json["diag"]["ip_family"], "ipv6");
        assert_eq!(json["diag"]["max_hops"], 20);
        assert_eq!(serde_json::from_value::<RequestDraft>(json).unwrap(), d);
    }

    #[test]
    fn grpc_socketio_mqtt_kinds_and_settings_round_trip() {
        let default_json = serde_json::to_value(RequestDraft::default()).unwrap();
        assert!(default_json.get("grpc").is_none());
        assert!(default_json.get("socketio").is_none());
        assert!(default_json.get("mqtt").is_none());

        let grpc_draft = RequestDraft {
            kind: RequestKind::Grpc,
            url: "grpcs://api.example.com:443".into(),
            grpc: GrpcSettings {
                proto_files: vec![PathBuf::from("echo.proto")],
                service: "echo.EchoService".into(),
                method: "SayHello".into(),
                message: r#"{"name":"cat"}"#.into(),
                use_tls: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(grpc_draft.badge(), RequestBadge::Grpc);
        assert_eq!(grpc_draft.badge().label(), "gRPC");
        let json = serde_json::to_value(&grpc_draft).unwrap();
        assert_eq!(json["kind"], "grpc");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(json).unwrap(),
            grpc_draft
        );

        let sio_draft = RequestDraft {
            kind: RequestKind::SocketIo,
            url: "http://127.0.0.1:3000".into(),
            socketio: SocketIoSettings {
                namespace: "/chat".into(),
                listeners: vec!["message".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(sio_draft.badge(), RequestBadge::SocketIo);
        assert_eq!(sio_draft.badge().label(), "SIO");
        let json = serde_json::to_value(&sio_draft).unwrap();
        assert_eq!(json["kind"], "socket_io");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(json).unwrap(),
            sio_draft
        );

        let mqtt_draft = RequestDraft {
            kind: RequestKind::Mqtt,
            url: "mqtt://127.0.0.1:1883".into(),
            mqtt: MqttSettings {
                version: MqttVersion::V5,
                subscriptions: vec![MqttSubscription {
                    topic: "sensors/#".into(),
                    qos: MqttQos::AtLeastOnce,
                    enabled: true,
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(mqtt_draft.badge(), RequestBadge::Mqtt);
        assert_eq!(mqtt_draft.badge().label(), "MQTT");
        let json = serde_json::to_value(&mqtt_draft).unwrap();
        assert_eq!(json["kind"], "mqtt");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(json).unwrap(),
            mqtt_draft
        );

        // GraphQL operation_name is omitted when empty and round-tripped when non-empty.
        let gql_empty = RequestDraft {
            body: BodyKind::GraphQl {
                query: "{ me { id } }".into(),
                variables: String::new(),
                operation_name: String::new(),
            },
            ..Default::default()
        };
        let gql_json = serde_json::to_value(&gql_empty).unwrap();
        assert!(gql_json["body"].get("operation_name").is_none());

        let gql_named = RequestDraft {
            body: BodyKind::GraphQl {
                query: "query Me { me { id } }".into(),
                variables: String::new(),
                operation_name: "Me".into(),
            },
            ..Default::default()
        };
        let gql_named_json = serde_json::to_value(&gql_named).unwrap();
        assert_eq!(gql_named_json["body"]["operation_name"], "Me");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(gql_named_json).unwrap(),
            gql_named
        );
    }

    #[test]
    fn stun_turn_and_webrtc_kinds_round_trip() {
        let default_json = serde_json::to_value(RequestDraft::default()).unwrap();
        assert!(default_json.get("stun_turn").is_none());
        assert!(default_json.get("webrtc").is_none());

        let stun_draft = RequestDraft {
            kind: RequestKind::StunTurn,
            url: "turn:turn.example.com:3478?transport=tcp".into(),
            stun_turn: StunTurnSettings {
                transport: StunTurnTransport::Tcp,
                auth_mode: StunTurnAuthMode::RestSecret,
                username: "alice".into(),
                credential: "shared-secret".into(),
                rest_ttl_secs: 600,
                timeout_ms: 3000,
                run_nat_mapping_check: false,
                run_relay_loopback: true,
                extra_servers: vec![IceServerEntry {
                    urls: "stun:stun.example.com:3478".into(),
                    username: String::new(),
                    credential: String::new(),
                    enabled: true,
                }],
            },
            ..Default::default()
        };
        assert!(!stun_draft.resolved_kind().is_http());
        assert_eq!(stun_draft.badge(), RequestBadge::StunTurn);
        assert_eq!(stun_draft.badge().label(), "STUN");
        let json = serde_json::to_value(&stun_draft).unwrap();
        assert_eq!(json["kind"], "stun_turn");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(json).unwrap(),
            stun_draft
        );

        let rtc_draft = RequestDraft {
            kind: RequestKind::WebRtc,
            url: "https://rtc.example.com/whip".into(),
            webrtc: WebRtcSettings {
                mode: WebRtcMode::ManualSdp,
                manual_role: WebRtcManualRole::Answerer,
                ice_servers: vec![IceServerEntry {
                    urls: "stun:stun.example.com:3478".into(),
                    username: String::new(),
                    credential: String::new(),
                    enabled: true,
                }],
                enable_data_channel: true,
                data_channel_label: "chat".into(),
                synthetic_audio: true,
                synthetic_video: false,
                bearer_token: "tok".into(),
                remote_sdp: "v=0\r\n".into(),
                templates: vec![WsTemplate {
                    name: "ping".into(),
                    text: "ping".into(),
                }],
            },
            ..Default::default()
        };
        assert!(!rtc_draft.resolved_kind().is_http());
        assert_eq!(rtc_draft.badge(), RequestBadge::WebRtc);
        assert_eq!(rtc_draft.badge().label(), "RTC");
        let json = serde_json::to_value(&rtc_draft).unwrap();
        assert_eq!(json["kind"], "web_rtc");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(json).unwrap(),
            rtc_draft
        );
    }

    #[test]
    fn tab_environment_resolves_against_the_variable_sets() {
        let dev = Environment::new("dev");
        let prod = Environment::new("prod");
        let (dev_id, prod_id) = (dev.id, prod.id);
        let mut sets = VariableSets {
            active_environment: Some(dev_id),
            environments: vec![dev, prod],
            ..Default::default()
        };
        assert_eq!(TabEnvironment::Inherit.resolve(&sets), Some(dev_id));
        assert_eq!(TabEnvironment::None.resolve(&sets), None);
        assert_eq!(
            TabEnvironment::Selected(prod_id).resolve(&sets),
            Some(prod_id)
        );
        // A deleted environment resolves to none instead of falling back to the global one.
        assert_eq!(
            TabEnvironment::Selected(Ulid::generate()).resolve(&sets),
            None
        );
        sets.active_environment = None;
        assert_eq!(TabEnvironment::Inherit.resolve(&sets), None);
    }

    #[test]
    fn tab_draft_environment_is_optional_on_disk() {
        let mut draft = TabDraft {
            id: Ulid::generate(),
            draft: RequestDraft::default(),
            saved_id: None,
            dirty: false,
            folder: None,
            environment: TabEnvironment::Inherit,
        };
        let json = serde_json::to_string(&draft).unwrap();
        assert!(!json.contains("environment"), "inherit is not written");
        let back: TabDraft = serde_json::from_str(&json).unwrap();
        assert_eq!(back.environment, TabEnvironment::Inherit);

        let env = Ulid::generate();
        draft.environment = TabEnvironment::Selected(env);
        let back: TabDraft = serde_json::from_str(&serde_json::to_string(&draft).unwrap()).unwrap();
        assert_eq!(back.environment, TabEnvironment::Selected(env));
        draft.environment = TabEnvironment::None;
        let back: TabDraft = serde_json::from_str(&serde_json::to_string(&draft).unwrap()).unwrap();
        assert_eq!(back.environment, TabEnvironment::None);
    }

    #[test]
    fn workspace_state_dock_layout_is_optional_on_disk() {
        let ws: WorkspaceState = serde_json::from_str("{}").unwrap();
        assert!(ws.dock_layout.is_none());
        assert!(
            !serde_json::to_string(&ws).unwrap().contains("dock_layout"),
            "absent layout is not written"
        );
        let tab = Ulid::generate();
        let with_layout = WorkspaceState {
            dock_layout: Some(SavedDockNode::single(vec![tab], Some(tab))),
            ..Default::default()
        };
        let back: WorkspaceState =
            serde_json::from_str(&serde_json::to_string(&with_layout).unwrap()).unwrap();
        assert_eq!(back, with_layout);
    }

    #[test]
    fn disabled_global_headers_is_optional_and_roundtrips() {
        let minimal = r#"{"method":"GET","url":"https://example.com"}"#;
        let parsed: RequestDraft = serde_json::from_str(minimal).unwrap();
        assert!(parsed.disabled_global_headers.is_empty());
        let json = serde_json::to_string(&parsed).unwrap();
        assert!(!json.contains("disabled_global_headers"), "{json}");

        let draft = RequestDraft {
            disabled_global_headers: vec!["x-tenant-id".into()],
            ..Default::default()
        };
        let encoded = serde_json::to_string(&draft).unwrap();
        assert!(encoded.contains("disabled_global_headers"), "{encoded}");
        let back: RequestDraft = serde_json::from_str(&encoded).unwrap();
        assert_eq!(back.disabled_global_headers, vec!["x-tenant-id"]);
    }

    #[test]
    fn app_settings_shortcuts_are_optional_and_roundtrip() {
        let minimal = r#"{"editor_font_size":14}"#;
        let parsed: AppSettings = serde_json::from_str(minimal).unwrap();
        assert!(parsed.shortcuts.is_empty());
        let encoded = serde_json::to_string(&parsed).unwrap();
        assert!(!encoded.contains("shortcuts"), "{encoded}");

        let mut custom = AppSettings::default();
        custom
            .shortcuts
            .insert("close_tab".into(), "cmd-shift-w".into());
        custom.shortcuts.insert("toggle_sidebar".into(), "".into());
        let json = serde_json::to_string(&custom).unwrap();
        assert!(json.contains("shortcuts"), "{json}");
        let back: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.shortcuts, custom.shortcuts);
    }

    #[test]
    fn app_settings_color_scheme_defaults_to_ink_and_roundtrips() {
        let minimal = r#"{"editor_font_size":14}"#;
        let parsed: AppSettings = serde_json::from_str(minimal).unwrap();
        assert_eq!(parsed.color_scheme, ColorScheme::Ink);

        for scheme in ColorScheme::ALL {
            let custom = AppSettings {
                color_scheme: scheme,
                ..Default::default()
            };
            let json = serde_json::to_string(&custom).unwrap();
            assert!(
                json.contains(&format!("\"color_scheme\":\"{}\"", scheme.as_str())),
                "{json}"
            );
            let back: AppSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(back.color_scheme, scheme);
        }
    }

    #[test]
    fn s3_and_webdav_kinds_and_settings_round_trip() {
        let default_json = serde_json::to_value(RequestDraft::default()).unwrap();
        assert!(default_json.get("s3").is_none());
        assert!(default_json.get("webdav").is_none());

        let s3_draft = RequestDraft {
            kind: RequestKind::S3,
            url: "https://acct.r2.cloudflarestorage.com".into(),
            s3: S3Settings {
                provider: crate::sync::S3ProviderPreset::CloudflareR2,
                endpoint: "https://acct.r2.cloudflarestorage.com".into(),
                bucket: "cdn-assets".into(),
                prefix: "uploads/".into(),
                region: "auto".into(),
                path_style: true,
                account_id: "acct".into(),
                jurisdiction: crate::storage::s3::S3Jurisdiction::Eu,
                bucket_scoped: true,
                public_base_url: "https://cdn.example.com".into(),
                access_key: "AK".into(),
                secret_key: String::new(),
                session_token: String::new(),
                operation: crate::storage::s3::S3Operation::ListObjectsV2,
                object_key: "uploads/a.json".into(),
            },
            ..Default::default()
        };
        assert_eq!(s3_draft.badge(), RequestBadge::S3);
        assert_eq!(s3_draft.badge().label(), "S3");
        let s3_json = serde_json::to_value(&s3_draft).unwrap();
        assert_eq!(s3_json["kind"], "s3");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(s3_json).unwrap(),
            s3_draft
        );

        let dav_draft = RequestDraft {
            kind: RequestKind::WebDav,
            url: "https://dav.example.com/files/".into(),
            webdav: WebDavSettings {
                preset: crate::storage::webdav::WebDavPreset::Synology,
                auth_mode: crate::storage::webdav::WebDavAuthMode::Digest,
                username: "alice".into(),
                password: String::new(),
                method: crate::storage::webdav::WebDavMethod::Propfind,
                depth: crate::storage::webdav::WebDavDepth::One,
                target_path: "docs/".into(),
                xml_body: "<D:propfind/>".into(),
            },
            ..Default::default()
        };
        assert_eq!(dav_draft.badge(), RequestBadge::WebDav);
        assert_eq!(dav_draft.badge().label(), "DAV");
        let dav_json = serde_json::to_value(&dav_draft).unwrap();
        assert_eq!(dav_json["kind"], "webdav");
        assert_eq!(
            serde_json::from_value::<RequestDraft>(dav_json).unwrap(),
            dav_draft
        );
    }

    #[test]
    fn request_options_legacy_json_defaults_encode_url_true_and_counts_overrides() {
        let legacy: RequestOptions = serde_json::from_str(r#"{"http_version":"http2"}"#).unwrap();
        assert!(legacy.encode_url);
        assert_eq!(legacy.http_version, HttpVersionPref::Http2);
        assert_eq!(legacy.override_count(), 1);

        let mut custom = RequestOptions::default();
        assert!(custom.is_default());
        assert_eq!(custom.override_count(), 0);
        custom.encode_url = false;
        custom.disable_cookies = true;
        custom.timeout_secs = Some(15);
        custom.follow_redirects = Some(false);
        assert_eq!(custom.override_count(), 4);
        let back: RequestOptions =
            serde_json::from_str(&serde_json::to_string(&custom).unwrap()).unwrap();
        assert_eq!(back, custom);
    }

    #[test]
    fn app_settings_accessibility_and_notification_defaults_and_serde() {
        let defaults = AppSettings::default();
        assert!(!defaults.system_notifications);
        assert!(defaults.follow_system_high_contrast);

        // Legacy settings.json without the new fields must preserve defaults.
        let legacy: AppSettings = serde_json::from_str(r#"{"editor_font_size":15}"#).unwrap();
        assert!(!legacy.system_notifications);
        assert!(legacy.follow_system_high_contrast);
        assert_eq!(legacy.editor_font_size, 15);

        let custom = AppSettings {
            system_notifications: true,
            follow_system_high_contrast: false,
            ..AppSettings::default()
        };
        let back: AppSettings =
            serde_json::from_str(&serde_json::to_string(&custom).unwrap()).unwrap();
        assert!(back.system_notifications);
        assert!(!back.follow_system_high_contrast);
    }

    #[test]
    fn app_settings_last_update_check_at_defaults_and_roundtrips() {
        let defaults = AppSettings::default();
        assert_eq!(defaults.last_update_check_at, None);

        // Legacy settings.json without last_update_check_at must deserialize as None.
        let legacy: AppSettings = serde_json::from_str(r#"{"editor_font_size":14}"#).unwrap();
        assert_eq!(legacy.last_update_check_at, None);

        let encoded_default = serde_json::to_string(&defaults).unwrap();
        assert!(!encoded_default.contains("last_update_check_at"));

        let checked = AppSettings {
            last_update_check_at: Some(1_766_570_000),
            ..AppSettings::default()
        };
        let back: AppSettings =
            serde_json::from_str(&serde_json::to_string(&checked).unwrap()).unwrap();
        assert_eq!(back.last_update_check_at, Some(1_766_570_000));
    }

    #[test]
    fn request_description_and_response_examples_are_backwards_compatible() {
        // Legacy request JSON without `description` or `examples` must deserialize cleanly.
        let legacy_json = r#"{
            "id": "01J00000000000000000000001",
            "name": "Legacy",
            "draft": { "method": "GET", "url": "https://example.test/legacy" },
            "created_at": 100,
            "updated_at": 200
        }"#;
        let legacy: SavedRequest = serde_json::from_str(legacy_json).unwrap();
        assert!(legacy.draft.description.is_empty());
        assert!(legacy.examples.is_empty());

        // Empty description and empty examples must be omitted on serialization.
        let encoded_empty = serde_json::to_string(&legacy).unwrap();
        assert!(
            !encoded_empty.contains("\"description\""),
            "{encoded_empty}"
        );
        assert!(!encoded_empty.contains("\"examples\""), "{encoded_empty}");

        // Populated description and ResponseExample round-trip losslessly.
        let mut req = SavedRequest::new(
            "Get User",
            RequestDraft {
                method: Method::Get,
                url: "https://example.test/users/1".into(),
                description: "## Overview\nReturns a user profile.".into(),
                ..Default::default()
            },
        );
        req.examples.push(ResponseExample {
            id: Ulid::generate(),
            name: "200 OK".into(),
            status: 200,
            status_text: "OK".into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: r#"{"id":1}"#.into(),
            created_at: 1_700_000_000_000,
        });
        let json = serde_json::to_string(&req).unwrap();
        let back: SavedRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);

        // ResponseExample missing id/headers deserializes with generated ULID and defaults.
        let minimal_ex: ResponseExample = serde_json::from_str(r#"{"name":"Empty"}"#).unwrap();
        assert_eq!(minimal_ex.name, "Empty");
        assert_ne!(minimal_ex.id, Ulid::default());
        assert!(minimal_ex.headers.is_empty());
        let ex_json = serde_json::to_string(&minimal_ex).unwrap();
        assert!(!ex_json.contains("\"headers\""), "{ex_json}");
    }

    #[test]
    fn app_settings_allow_external_secret_providers_defaults_false_and_roundtrips() {
        let defaults = AppSettings::default();
        assert!(!defaults.allow_external_secret_providers);
        let encoded = serde_json::to_string(&defaults).unwrap();
        assert!(!encoded.contains("allow_external_secret_providers"));

        let legacy: AppSettings = serde_json::from_str(r#"{"editor_font_size":14}"#).unwrap();
        assert!(!legacy.allow_external_secret_providers);

        let enabled = AppSettings {
            allow_external_secret_providers: true,
            ..AppSettings::default()
        };
        let back: AppSettings =
            serde_json::from_str(&serde_json::to_string(&enabled).unwrap()).unwrap();
        assert!(back.allow_external_secret_providers);
    }

    #[test]
    fn environment_parent_id_serde_and_inheritance_precedence() {
        let mut base = Environment::new("Base");
        base.variables = vec![
            Variable::new("host", "base.example"),
            Variable::new("shared", "from-base"),
            Variable::new("folder_beat", "from-base"),
        ];
        let mut staging = Environment::new("Staging");
        staging.parent_id = Some(base.id);
        staging.variables = vec![
            Variable::new("host", "staging.example"),
            Variable::new("stage_only", "s1"),
        ];
        let mut local = Environment::new("Local");
        local.parent_id = Some(staging.id);
        local.variables = vec![Variable::new("host", "localhost")];

        // parent_id is omitted when None and round-trips when Some.
        assert!(!serde_json::to_string(&base).unwrap().contains("parent_id"));
        let local_back: Environment =
            serde_json::from_str(&serde_json::to_string(&local).unwrap()).unwrap();
        assert_eq!(local_back.parent_id, Some(staging.id));

        let folder = Ulid::generate();
        let sets = VariableSets {
            globals: vec![
                Variable::new("host", "global.example"),
                Variable::new("global_only", "g1"),
                Variable::new("folder_beat", "from-global"),
            ],
            environments: vec![base.clone(), staging.clone(), local.clone()],
            active_environment: Some(local.id),
            folders: BTreeMap::from([(
                folder,
                vec![
                    Variable::new("folder_beat", "from-folder"),
                    Variable::new("folder_only", "f1"),
                ],
            )]),
            groups: BTreeMap::new(),
            ..Default::default()
        };

        let chain_names: Vec<&str> = sets
            .env_chain(Some(local.id))
            .into_iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(chain_names, vec!["Base", "Staging", "Local"]);

        let ctx = sets.context_for_env(&[folder], Some(local.id));
        let mut r = crate::vars::Resolver::new(&ctx);
        // Child env beats parent env, parent beats grandparent, all envs beat folders & globals.
        assert_eq!(r.resolve("{{host}}"), "localhost");
        assert_eq!(r.resolve("{{stage_only}}"), "s1");
        assert_eq!(r.resolve("{{shared}}"), "from-base");
        assert_eq!(r.resolve("{{folder_beat}}"), "from-base");
        assert_eq!(r.resolve("{{folder_only}}"), "f1");
        assert_eq!(r.resolve("{{global_only}}"), "g1");
    }

    #[test]
    fn env_chain_guards_cycles_dangling_parents_and_max_depth() {
        // Direct 2-node cycle A <-> B
        let mut a = Environment::new("A");
        let mut b = Environment::new("B");
        a.parent_id = Some(b.id);
        b.parent_id = Some(a.id);

        let sets = VariableSets {
            environments: vec![a.clone(), b.clone()],
            ..Default::default()
        };
        let chain_ids: Vec<Ulid> = sets
            .env_chain(Some(a.id))
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(chain_ids, vec![b.id, a.id]);

        // would_create_env_cycle checks self, direct, and transitive cycles
        let mut root = Environment::new("root");
        let mut mid = Environment::new("mid");
        let mut leaf = Environment::new("leaf");
        mid.parent_id = Some(root.id);
        leaf.parent_id = Some(mid.id);
        root.protected = true;
        let tree = VariableSets {
            environments: vec![root.clone(), mid.clone(), leaf.clone()],
            ..Default::default()
        };
        assert!(tree.would_create_env_cycle(root.id, root.id));
        assert!(tree.would_create_env_cycle(root.id, mid.id));
        assert!(tree.would_create_env_cycle(root.id, leaf.id));
        assert!(tree.would_create_env_cycle(mid.id, leaf.id));
        assert!(!tree.would_create_env_cycle(leaf.id, root.id));
        assert!(tree.is_env_protected(Some(leaf.id)));
        assert_eq!(tree.protected_env_name(Some(leaf.id)), Some("root"));

        // Max depth cap (12 linked environments -> capped at MAX_ENV_INHERIT_DEPTH = 8)
        let mut deep_envs: Vec<Environment> =
            (0..12).map(|i| Environment::new(format!("e{i}"))).collect();
        for i in 1..deep_envs.len() {
            deep_envs[i].parent_id = Some(deep_envs[i - 1].id);
        }
        let leaf_id = deep_envs.last().unwrap().id;
        let deep_sets = VariableSets {
            environments: deep_envs,
            ..Default::default()
        };
        let capped = deep_sets.env_chain(Some(leaf_id));
        assert_eq!(capped.len(), MAX_ENV_INHERIT_DEPTH);
        assert_eq!(capped.last().unwrap().name, "e11");
        assert_eq!(capped.first().unwrap().name, "e4");

        // Dangling parent_id stops cleanly without panicking.
        let mut orphan = Environment::new("orphan");
        orphan.parent_id = Some(Ulid::generate());
        let orphan_sets = VariableSets {
            environments: vec![orphan.clone()],
            ..Default::default()
        };
        assert_eq!(orphan_sets.env_chain(Some(orphan.id)).len(), 1);
    }

    #[test]
    fn auth_net_new_fields_serde_roundtrip_and_backwards_compat() {
        // Legacy OAuth2 JSON without new fields still deserializes cleanly.
        let legacy_oauth: AuthConfig = serde_json::from_str(
            r#"{"kind":"o_auth2","grant":"client_credentials","token_url":"https://auth/t","client_id":"c"}"#,
        )
        .unwrap();
        let AuthConfig::OAuth2 {
            grant,
            username,
            password,
            device_auth_url,
            audience,
            client_auth_in_body,
            use_id_token,
            ..
        } = legacy_oauth
        else {
            panic!("expected AuthConfig::OAuth2 variant");
        };
        assert_eq!(grant, OAuth2Grant::ClientCredentials);
        assert!(username.is_empty() && password.is_empty());
        assert!(device_auth_url.is_empty() && audience.is_empty());
        assert!(!client_auth_in_body && !use_id_token);

        // JwtBearer defaults header_prefix to "Bearer" and round-trips.
        let jwt: AuthConfig = serde_json::from_str(
            r#"{"kind":"jwt_bearer","algorithm":"EdDSA","secret":"k","payload":"{\"sub\":\"1\"}"}"#,
        )
        .unwrap();
        assert_eq!(
            jwt,
            AuthConfig::JwtBearer {
                algorithm: JwtAlgorithm::EdDsa,
                secret: "k".into(),
                secret_base64: false,
                payload: r#"{"sub":"1"}"#.into(),
                header_prefix: "Bearer".into(),
            }
        );

        // ApiKeyLocation::Cookie + RequestOptions.unix_socket + RequestSettings custom_ca_certs & resolve_overrides.
        let cookie_key = AuthConfig::ApiKey {
            key: "sid".into(),
            value: "v1".into(),
            location: ApiKeyLocation::Cookie,
        };
        let back: AuthConfig =
            serde_json::from_str(&serde_json::to_string(&cookie_key).unwrap()).unwrap();
        assert_eq!(back, cookie_key);

        let mut opts = RequestOptions::default();
        assert_eq!(opts.override_count(), 0);
        opts.unix_socket = "/var/run/docker.sock".into();
        assert_eq!(opts.override_count(), 1);
        let opts_back: RequestOptions =
            serde_json::from_str(&serde_json::to_string(&opts).unwrap()).unwrap();
        assert_eq!(opts_back, opts);

        let settings = RequestSettings {
            custom_ca_certs: vec![PathBuf::from("/etc/ssl/custom-ca.pem")],
            resolve_overrides: vec![KeyValue::new("api.local:8443", "127.0.0.1")],
            ..RequestSettings::default()
        };
        let s_back: RequestSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(s_back, settings);
    }

    #[test]
    fn auth_and_client_cert_debug_redacts_secrets() {
        let cases: Vec<(String, &[&str], &[&str])> = vec![
            (
                format!(
                    "{:?}",
                    AuthConfig::Bearer {
                        token: "canary-bearer-secret".into(),
                    }
                ),
                &["canary-bearer-secret"],
                &["<redacted>"],
            ),
            (
                format!(
                    "{:?}",
                    AuthConfig::Basic {
                        username: "alice".into(),
                        password: "canary-basic-secret".into(),
                    }
                ),
                &["canary-basic-secret"],
                &["alice", "<redacted>"],
            ),
            (
                format!(
                    "{:?}",
                    AuthConfig::ApiKey {
                        key: "X-Key".into(),
                        value: "canary-apikey-secret".into(),
                        location: ApiKeyLocation::Header,
                    }
                ),
                &["canary-apikey-secret"],
                &["X-Key", "<redacted>"],
            ),
            (
                format!(
                    "{:?}",
                    AuthConfig::Digest {
                        username: "bob".into(),
                        password: "canary-digest-secret".into(),
                    }
                ),
                &["canary-digest-secret"],
                &["bob", "<redacted>"],
            ),
            (
                format!(
                    "{:?}",
                    AuthConfig::AwsSigV4 {
                        access_key: "AKIA123".into(),
                        secret_key: "canary-aws-secret".into(),
                        session_token: "canary-aws-session".into(),
                        region: "us-east-1".into(),
                        service: "s3".into(),
                    }
                ),
                &["canary-aws-secret", "canary-aws-session"],
                &["AKIA123", "us-east-1", "s3", "<redacted>"],
            ),
            (
                format!(
                    "{:?}",
                    AuthConfig::OAuth2 {
                        grant: OAuth2Grant::Password,
                        token_url: "https://auth.example/token".into(),
                        auth_url: String::new(),
                        client_id: "cid".into(),
                        client_secret: "canary-oauth-client-secret".into(),
                        scope: "read".into(),
                        redirect_port: 0,
                        username: "carol".into(),
                        password: "canary-oauth-user-secret".into(),
                        device_auth_url: String::new(),
                        audience: String::new(),
                        client_auth_in_body: false,
                        use_id_token: false,
                    }
                ),
                &["canary-oauth-client-secret", "canary-oauth-user-secret"],
                &["cid", "carol", "<redacted>"],
            ),
            (
                format!(
                    "{:?}",
                    AuthConfig::JwtBearer {
                        algorithm: JwtAlgorithm::Hs256,
                        secret: "canary-jwt-secret".into(),
                        secret_base64: false,
                        payload: r#"{"sub":"1"}"#.into(),
                        header_prefix: "Bearer".into(),
                    }
                ),
                &["canary-jwt-secret"],
                &["Hs256", "Bearer", "<redacted>"],
            ),
            (
                format!(
                    "{:?}",
                    ClientCertKind::Pkcs12 {
                        path: PathBuf::from("/tmp/client.p12"),
                        password: "canary-p12-secret".into(),
                    }
                ),
                &["canary-p12-secret"],
                &["/tmp/client.p12", "<redacted>"],
            ),
        ];

        for (dbg, forbidden, required) in cases {
            for secret in forbidden {
                assert!(
                    !dbg.contains(secret),
                    "Debug output must not contain secret: {dbg}"
                );
            }
            for expected in required {
                assert!(
                    dbg.contains(expected),
                    "Debug output missing {expected:?}: {dbg}"
                );
            }
        }

        let empty_bearer = format!(
            "{:?}",
            AuthConfig::Bearer {
                token: String::new(),
            }
        );
        assert!(
            !empty_bearer.contains("<redacted>"),
            "empty secret should format as empty string: {empty_bearer}"
        );
        assert!(empty_bearer.contains("token: \"\""));
    }

    #[test]
    fn llm_display_settings_default_override_and_legacy_deserialization() {
        // Legacy settings.json without LLM fields must default to Rendered + Concise + parse_think_tags.
        let legacy_app: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy_app.llm_content_mode, LlmContentMode::Rendered);
        assert_eq!(legacy_app.llm_view_mode, LlmViewMode::Concise);
        assert!(legacy_app.llm_parse_think_tags);

        // Legacy RequestOptions without LLM fields must follow global defaults and stay default.
        let legacy_opts: RequestOptions = serde_json::from_str("{}").unwrap();
        assert!(legacy_opts.is_default());
        assert_eq!(legacy_opts.override_count(), 0);
        assert_eq!(
            legacy_opts.effective_llm_content_mode(&legacy_app),
            LlmContentMode::Rendered
        );
        assert_eq!(
            legacy_opts.effective_llm_view_mode(&legacy_app),
            LlmViewMode::Concise
        );
        assert!(legacy_opts.effective_llm_parse_think_tags(&legacy_app));

        // Per-request overrides win over global defaults and increment override_count.
        let global = AppSettings {
            llm_content_mode: LlmContentMode::Extracted,
            llm_view_mode: LlmViewMode::Advanced,
            llm_parse_think_tags: false,
            ..AppSettings::default()
        };
        assert_eq!(
            legacy_opts.effective_llm_content_mode(&global),
            LlmContentMode::Extracted
        );
        assert_eq!(
            legacy_opts.effective_llm_view_mode(&global),
            LlmViewMode::Advanced
        );
        assert!(!legacy_opts.effective_llm_parse_think_tags(&global));

        let custom_opts = RequestOptions {
            llm_content_mode: Some(LlmContentMode::Raw),
            llm_view_mode: Some(LlmViewMode::Concise),
            llm_parse_think_tags: Some(true),
            ..RequestOptions::default()
        };
        assert!(!custom_opts.is_default());
        assert_eq!(custom_opts.override_count(), 3);
        assert_eq!(
            custom_opts.effective_llm_content_mode(&global),
            LlmContentMode::Raw
        );
        assert_eq!(
            custom_opts.effective_llm_view_mode(&global),
            LlmViewMode::Concise
        );
        assert!(custom_opts.effective_llm_parse_think_tags(&global));

        // ClientKey ignores display preferences so HTTP client pooling stays unaffected.
        assert_eq!(
            custom_opts.client_key(),
            RequestOptions::default().client_key()
        );

        let json = serde_json::to_string(&custom_opts).unwrap();
        let roundtrip: RequestOptions = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, custom_opts);
    }
}
