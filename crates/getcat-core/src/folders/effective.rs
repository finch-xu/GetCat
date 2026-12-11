//! 文件夹配置继承：按祖先链把文件夹的 base URL、鉴权、请求头、前后置操作合成进请求，
//! 得到真正发送（以及代码生成）用的「有效请求」。纯函数，发送与代码生成共用，保证两边一致。

use crate::model::{ApiKeyLocation, AuthConfig, KeyValue, RequestDraft, ScriptSlot, Ulid};

use super::FolderConfig;

/// A single JavaScript unit to run (inherited from a folder when `folder` is `Some`, or the
/// request's own script when `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptUnit {
    pub folder: Option<Ulid>,
    pub code: String,
}

/// 有效请求里哪些部分来自文件夹，供界面显示「继承自 …」。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveSources {
    /// 请求选「继承」且找到了提供鉴权的文件夹。
    pub auth_from: Option<Ulid>,
    /// 拼接了 base URL 时，提供它的文件夹。
    pub base_url_from: Option<Ulid>,
    /// 最终生效的继承请求头（已去掉被更近层或请求自身覆盖的）及其来源文件夹。
    pub inherited_headers: Vec<(Ulid, KeyValue)>,
    pub inherited_pre_ops: usize,
    pub inherited_post_ops: usize,
    /// Active inherited pre-request scripts (root → leaf).
    pub inherited_pre_scripts: Vec<(Ulid, String)>,
    /// Active inherited post-response scripts (root → leaf).
    pub inherited_post_scripts: Vec<(Ulid, String)>,
}

impl EffectiveSources {
    /// Returns all active pre-request script units (inherited root → leaf, then own request script).
    pub fn effective_pre_scripts(&self, own: &ScriptSlot) -> Vec<ScriptUnit> {
        let mut units: Vec<ScriptUnit> = self
            .inherited_pre_scripts
            .iter()
            .map(|(id, code)| ScriptUnit {
                folder: Some(*id),
                code: code.clone(),
            })
            .collect();
        if own.is_active() {
            units.push(ScriptUnit {
                folder: None,
                code: own.code.clone(),
            });
        }
        units
    }

    /// Returns all active post-response script units (inherited root → leaf, then own request script).
    pub fn effective_post_scripts(&self, own: &ScriptSlot) -> Vec<ScriptUnit> {
        let mut units: Vec<ScriptUnit> = self
            .inherited_post_scripts
            .iter()
            .map(|(id, code)| ScriptUnit {
                folder: Some(*id),
                code: code.clone(),
            })
            .collect();
        if own.is_active() {
            units.push(ScriptUnit {
                folder: None,
                code: own.code.clone(),
            });
        }
        units
    }
}

/// 沿祖先链（根 → 叶）找请求「继承」时实际生效的鉴权：从叶往根第一个非继承的配置。
pub fn inherited_auth<'a>(chain: &[(Ulid, &'a FolderConfig)]) -> Option<(Ulid, &'a AuthConfig)> {
    chain
        .iter()
        .rev()
        .find(|(_, c)| !c.auth.is_inherit())
        .map(|(id, c)| (*id, &c.auth))
}

/// 合成有效请求。`chain` 是请求所在文件夹的祖先链（根 → 叶），未归类时为空。
pub fn compose(
    mut draft: RequestDraft,
    chain: &[(Ulid, &FolderConfig)],
) -> (RequestDraft, EffectiveSources) {
    let mut sources = EffectiveSources::default();

    if draft.auth.is_inherit() {
        draft.auth = match inherited_auth(chain) {
            Some((id, auth)) => {
                sources.auth_from = Some(id);
                auth.clone()
            }
            None => AuthConfig::None,
        };
    }

    if needs_base_url(&draft.url)
        && let Some((id, base)) = chain
            .iter()
            .rev()
            .map(|(id, c)| (*id, c.base_url.trim()))
            .find(|(_, b)| !b.is_empty())
    {
        draft.url = format!("{}{}", base.trim_end_matches('/'), draft.url.trim());
        sources.base_url_from = Some(id);
    }

    // 请求头：文件夹从根到叶合并（同名后者覆盖），请求自身启用的同名头再覆盖；
    // 继承的排在请求自己的前面
    let mut inherited: Vec<(Ulid, KeyValue)> = Vec::new();
    for (id, config) in chain {
        for h in config.headers.iter().filter(|h| active(h)) {
            inherited.retain(|(_, e)| !same_name(e, h));
            inherited.push((*id, h.clone()));
        }
    }
    inherited.retain(|(_, e)| !draft.headers.iter().any(|h| active(h) && same_name(h, e)));
    // 生效的鉴权要注入的头，压过继承来的同名头：否则文件夹里手写的 Authorization 会悄悄顶掉
    // 请求（或更近一层文件夹）明确配置的鉴权。只有请求自己手写的头才优先于鉴权（http::prepare）。
    if let Some(target) = auth_header_name(&draft.auth) {
        inherited.retain(|(_, e)| !e.key.trim().eq_ignore_ascii_case(&target));
    }
    if !inherited.is_empty() {
        let own = std::mem::take(&mut draft.headers);
        draft.headers = inherited.iter().map(|(_, h)| h.clone()).collect();
        draft.headers.extend(own);
    }
    sources.inherited_headers = inherited;

    let pre: Vec<_> = chain
        .iter()
        .flat_map(|(_, c)| c.pre_ops.iter().cloned())
        .collect();
    sources.inherited_pre_ops = pre.len();
    if !pre.is_empty() {
        let own = std::mem::take(&mut draft.pre_ops);
        draft.pre_ops = pre;
        draft.pre_ops.extend(own);
    }
    let post: Vec<_> = chain
        .iter()
        .flat_map(|(_, c)| c.post_ops.iter().cloned())
        .collect();
    sources.inherited_post_ops = post.len();
    if !post.is_empty() {
        let own = std::mem::take(&mut draft.post_ops);
        draft.post_ops = post;
        draft.post_ops.extend(own);
    }

    sources.inherited_pre_scripts = chain
        .iter()
        .filter(|(_, c)| c.pre_script.is_active())
        .map(|(id, c)| (*id, c.pre_script.code.clone()))
        .collect();
    sources.inherited_post_scripts = chain
        .iter()
        .filter(|(_, c)| c.post_script.is_active())
        .map(|(id, c)| (*id, c.post_script.code.clone()))
        .collect();

    (draft, sources)
}

/// 鉴权会注入的请求头名；与 `http::prepare` 的注入条件一致（空 token / 空 key 不注入）。
pub fn auth_header_name(auth: &AuthConfig) -> Option<String> {
    match auth {
        AuthConfig::Inherit | AuthConfig::None => None,
        AuthConfig::Bearer { token } => {
            (!token.trim().is_empty()).then(|| "Authorization".to_string())
        }
        AuthConfig::Basic { username, password } | AuthConfig::Digest { username, password } => {
            (!username.is_empty() || !password.is_empty()).then(|| "Authorization".to_string())
        }
        AuthConfig::ApiKey { key, location, .. } => {
            let key = key.trim();
            (*location == ApiKeyLocation::Header && !key.is_empty()).then(|| key.to_string())
        }
        AuthConfig::AwsSigV4 { access_key, .. } => {
            (!access_key.trim().is_empty()).then(|| "Authorization".to_string())
        }
        AuthConfig::OAuth2 { token_url, .. } => {
            (!token_url.trim().is_empty()).then(|| "Authorization".to_string())
        }
    }
}

/// 空 URL 或以 `/` 开头的路径才拼 base URL；带 scheme、以 `{{` 开头（变量自带主机）的不动。
fn needs_base_url(url: &str) -> bool {
    let url = url.trim();
    url.is_empty() || url.starts_with('/')
}

fn active(h: &KeyValue) -> bool {
    h.enabled && !h.key.trim().is_empty()
}

fn same_name(a: &KeyValue, b: &KeyValue) -> bool {
    a.key.trim().eq_ignore_ascii_case(b.key.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AssertOp, PostOp, PostOpKind, PreOp, PreOpKind, ResponseSource, VarScope};

    fn draft(url: &str) -> RequestDraft {
        RequestDraft {
            url: url.into(),
            ..RequestDraft::default()
        }
    }

    fn bearer(t: &str) -> AuthConfig {
        AuthConfig::Bearer { token: t.into() }
    }

    fn set_var(key: &str) -> PreOp {
        PreOp {
            enabled: true,
            kind: PreOpKind::SetVariable {
                scope: VarScope::Global,
                key: key.into(),
                value: "1".into(),
            },
        }
    }

    #[test]
    fn auth_inherits_nearest_non_inherit() {
        let (a, b) = (Ulid::generate(), Ulid::generate());
        let root = FolderConfig {
            auth: bearer("root"),
            ..Default::default()
        };
        let mid = FolderConfig::default();
        let (out, src) = compose(draft("https://x"), &[(a, &root), (b, &mid)]);
        assert_eq!(out.auth, bearer("root"));
        assert_eq!(src.auth_from, Some(a));
        let leaf = FolderConfig {
            auth: bearer("leaf"),
            ..Default::default()
        };
        let (out, src) = compose(draft("https://x"), &[(a, &root), (b, &leaf)]);
        assert_eq!(out.auth, bearer("leaf"));
        assert_eq!(src.auth_from, Some(b));
    }

    #[test]
    fn explicit_none_blocks_inheritance() {
        let a = Ulid::generate();
        let root = FolderConfig {
            auth: bearer("root"),
            ..Default::default()
        };
        let req = RequestDraft {
            auth: AuthConfig::None,
            ..draft("https://x")
        };
        let (out, src) = compose(req, &[(a, &root)]);
        assert_eq!(out.auth, AuthConfig::None);
        assert_eq!(src.auth_from, None);
        // 中间层显式「无鉴权」也会挡住更上层
        let b = Ulid::generate();
        let mid = FolderConfig {
            auth: AuthConfig::None,
            ..Default::default()
        };
        let (out, src) = compose(draft("https://x"), &[(a, &root), (b, &mid)]);
        assert_eq!(out.auth, AuthConfig::None);
        assert_eq!(src.auth_from, Some(b));
    }

    #[test]
    fn headers_merge_root_to_leaf_request_wins_case_insensitive() {
        let (a, b) = (Ulid::generate(), Ulid::generate());
        let root = FolderConfig {
            headers: vec![KeyValue::new("X-Env", "root"), KeyValue::new("X-Root", "r")],
            ..Default::default()
        };
        let leaf = FolderConfig {
            headers: vec![
                KeyValue::new("x-env", "leaf"),
                KeyValue::new("X-Own", "folder"),
            ],
            ..Default::default()
        };
        let req = RequestDraft {
            headers: vec![KeyValue::new("X-OWN", "request")],
            ..draft("https://x")
        };
        let (out, src) = compose(req, &[(a, &root), (b, &leaf)]);
        let pairs: Vec<_> = out
            .headers
            .iter()
            .map(|h| (h.key.as_str(), h.value.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [("X-Root", "r"), ("x-env", "leaf"), ("X-OWN", "request")]
        );
        assert_eq!(
            src.inherited_headers
                .iter()
                .map(|(id, h)| (*id, h.key.as_str()))
                .collect::<Vec<_>>(),
            [(a, "X-Root"), (b, "x-env")]
        );
    }

    #[test]
    fn effective_auth_beats_inherited_header_of_the_same_name() {
        // 文件夹手写的 Authorization 头不能顶掉请求自己（或更近一层）的鉴权；只有请求自己手写的头才优先
        let (a, b) = (Ulid::generate(), Ulid::generate());
        let root = FolderConfig {
            headers: vec![
                KeyValue::new("Authorization", "Bearer folder"),
                KeyValue::new("X-Api-Key", "folder"),
            ],
            ..Default::default()
        };
        let req = RequestDraft {
            auth: bearer("mine"),
            ..draft("https://x")
        };
        let (out, src) = compose(req, &[(a, &root)]);
        assert!(
            out.headers.iter().all(|h| h.key != "Authorization"),
            "{:?}",
            out.headers
        );
        assert!(
            src.inherited_headers
                .iter()
                .all(|(_, h)| h.key != "Authorization")
        );
        // 更近一层的 API Key（Header 位置）同样压过上层同名头
        let leaf = FolderConfig {
            auth: AuthConfig::ApiKey {
                key: "x-api-key".into(),
                value: "leaf".into(),
                location: crate::model::ApiKeyLocation::Header,
            },
            ..Default::default()
        };
        let (out, _) = compose(draft("https://x"), &[(a, &root), (b, &leaf)]);
        assert!(
            out.headers
                .iter()
                .all(|h| !h.key.eq_ignore_ascii_case("x-api-key"))
        );
        assert!(
            out.headers.iter().any(|h| h.key == "Authorization"),
            "无冲突的照常继承"
        );
        // 请求自己手写的头仍然优先于鉴权（由 http::prepare 处理，这里原样保留）
        let req = RequestDraft {
            auth: bearer("mine"),
            headers: vec![KeyValue::new("Authorization", "Manual")],
            ..draft("https://x")
        };
        let (out, _) = compose(req, &[(a, &root)]);
        assert_eq!(
            out.headers,
            vec![
                KeyValue::new("X-Api-Key", "folder"),
                KeyValue::new("Authorization", "Manual")
            ]
        );
    }

    #[test]
    fn disabled_headers_neither_inherit_nor_override() {
        let a = Ulid::generate();
        let mut off = KeyValue::new("X-Off", "1");
        off.enabled = false;
        let root = FolderConfig {
            headers: vec![off, KeyValue::new("X-Keep", "folder")],
            ..Default::default()
        };
        let mut own_off = KeyValue::new("X-Keep", "request");
        own_off.enabled = false;
        let req = RequestDraft {
            headers: vec![own_off.clone()],
            ..draft("https://x")
        };
        let (out, _) = compose(req, &[(a, &root)]);
        assert_eq!(
            out.headers,
            vec![KeyValue::new("X-Keep", "folder"), own_off]
        );
    }

    #[test]
    fn base_url_applies_to_relative_and_empty_urls() {
        let (a, b) = (Ulid::generate(), Ulid::generate());
        let root = FolderConfig {
            base_url: "https://api.test/v1/".into(),
            ..Default::default()
        };
        let mid = FolderConfig::default();
        let (out, src) = compose(draft(" /users?x=1"), &[(a, &root), (b, &mid)]);
        assert_eq!(out.url, "https://api.test/v1/users?x=1");
        assert_eq!(src.base_url_from, Some(a));
        let (out, _) = compose(draft(""), &[(a, &root)]);
        assert_eq!(out.url, "https://api.test/v1");
        let leaf = FolderConfig {
            base_url: "{{host}}".into(),
            ..Default::default()
        };
        let (out, src) = compose(draft("/p"), &[(a, &root), (b, &leaf)]);
        assert_eq!(out.url, "{{host}}/p");
        assert_eq!(src.base_url_from, Some(b));
    }

    #[test]
    fn absolute_and_template_urls_are_untouched() {
        let a = Ulid::generate();
        let root = FolderConfig {
            base_url: "https://api.test".into(),
            ..Default::default()
        };
        for url in ["https://other/p", "{{host}}/p", "example.com/p"] {
            let (out, src) = compose(draft(url), &[(a, &root)]);
            assert_eq!(out.url, url);
            assert_eq!(src.base_url_from, None);
        }
    }

    #[test]
    fn ops_run_folders_first_root_to_leaf() {
        let (a, b) = (Ulid::generate(), Ulid::generate());
        let root = FolderConfig {
            pre_ops: vec![set_var("root")],
            post_ops: vec![PostOp {
                enabled: true,
                kind: PostOpKind::Assert {
                    subject: ResponseSource::Status,
                    op: AssertOp::Equals,
                    expected: "200".into(),
                },
            }],
            ..Default::default()
        };
        let leaf = FolderConfig {
            pre_ops: vec![set_var("leaf")],
            ..Default::default()
        };
        let req = RequestDraft {
            pre_ops: vec![set_var("own")],
            ..draft("https://x")
        };
        let (out, src) = compose(req, &[(a, &root), (b, &leaf)]);
        let keys: Vec<_> = out
            .pre_ops
            .iter()
            .map(|o| match &o.kind {
                PreOpKind::SetVariable { key, .. } => key.as_str(),
            })
            .collect();
        assert_eq!(keys, ["root", "leaf", "own"]);
        assert_eq!(out.post_ops.len(), 1);
        assert_eq!((src.inherited_pre_ops, src.inherited_post_ops), (2, 1));
    }

    #[test]
    fn scripts_inherit_root_to_leaf_skipping_disabled_or_empty() {
        let (a, b, c) = (Ulid::generate(), Ulid::generate(), Ulid::generate());
        let root = FolderConfig {
            pre_script: ScriptSlot {
                enabled: true,
                code: "const r = 1;".into(),
            },
            post_script: ScriptSlot {
                enabled: false,
                code: "ignored".into(),
            },
            ..Default::default()
        };
        let mid = FolderConfig {
            pre_script: ScriptSlot {
                enabled: true,
                code: "   ".into(),
            },
            post_script: ScriptSlot {
                enabled: true,
                code: "const m = 2;".into(),
            },
            ..Default::default()
        };
        let leaf = FolderConfig {
            pre_script: ScriptSlot {
                enabled: true,
                code: "const l = 3;".into(),
            },
            ..Default::default()
        };
        let req = RequestDraft {
            pre_script: ScriptSlot {
                enabled: true,
                code: "const own = 4;".into(),
            },
            ..draft("https://x")
        };
        let (_, src) = compose(req.clone(), &[(a, &root), (b, &mid), (c, &leaf)]);
        let pre_units = src.effective_pre_scripts(&req.pre_script);
        assert_eq!(pre_units.len(), 3);
        assert_eq!(pre_units[0].folder, Some(a));
        assert_eq!(pre_units[1].folder, Some(c));
        assert_eq!(pre_units[2].folder, None);
        let post_units = src.effective_post_scripts(&req.post_script);
        assert_eq!(post_units.len(), 1);
        assert_eq!(post_units[0].folder, Some(b));
    }

    #[test]
    fn no_chain_is_identity_except_inherit_to_none() {
        let req = RequestDraft {
            headers: vec![KeyValue::new("A", "1")],
            ..draft("/p")
        };
        let (out, src) = compose(req.clone(), &[]);
        assert_eq!(out.auth, AuthConfig::None);
        assert_eq!(
            RequestDraft {
                auth: req.auth.clone(),
                ..out
            },
            RequestDraft {
                auth: req.auth.clone(),
                ..req
            }
        );
        assert_eq!(src, EffectiveSources::default());
    }
}
