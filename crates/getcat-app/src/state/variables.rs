//! 变量（全局）：内存里一份 [`VariableSets`]，改动后同步写 `variables.json`。
//! 与 [`crate::state::settings`] 同款：`update` 在副本上改、比对、落盘、`set_global`；
//! 只读模式下 `store(cx)` 为 None，写盘自动变 no-op；`variables.json` 在但读不出来时
//! 以 `persist == false` 安装，同样只改内存（见 [`should_persist`]）。

use std::collections::BTreeMap;
use std::path::Path;

use getcat_core::model::{RequestDraft, SecretHostRules, Ulid, VariableSets};
use getcat_core::ops::{self, PostReport};
use getcat_core::store::LoadError;
use getcat_core::vars::{self, Resolved};
use gpui_kit::{App, Global};

use crate::state::store::store;
use crate::state::workspaces;

pub struct VariablesHandle {
    sets: VariableSets,
    /// 改动是否落盘。
    persist: bool,
}

impl Global for VariablesHandle {}

/// 全局未安装（只有测试会这样）时 `variables()` 返回它。
static EMPTY: VariableSets = VariableSets {
    globals: Vec::new(),
    environments: Vec::new(),
    active_environment: None,
    folders: BTreeMap::new(),
    groups: BTreeMap::new(),
    secret_host_rules: SecretHostRules::new(),
};

/// 启动时安装：`loaded` 为 `variables.json` 的内容（没有文件则为空）；
/// `persist` 为 false 时之后的改动只留在内存里，不写盘（由 [`should_persist`] 决定）。
pub fn install(cx: &mut App, loaded: Option<VariableSets>, persist: bool) {
    cx.set_global(VariablesHandle {
        sets: loaded.unwrap_or_default(),
        persist,
    });
}

/// 启动时判断变量改动能否落盘：`variables.json` 读取失败、但文件还在原处（例如权限问题）时
/// 返回 false——这时装上的是空表，第一次前置操作 / 提取就会把用户的环境与 secret 覆盖掉。
/// 解析失败的文件已被改名隔离、不在原处，照常可写。拿不准文件在不在（`try_exists` 出错）时按在处理。
pub fn should_persist(path: &Path, errors: &[LoadError]) -> bool {
    let unreadable =
        errors.iter().any(|e| e.path == path) && !matches!(path.try_exists(), Ok(false));
    if unreadable {
        tracing::warn!(
            path = %path.display(),
            "variables file exists but couldn't be read; variable changes will not be saved this session"
        );
    }
    !unreadable
}

/// 变量改动当前会不会落盘（没安装全局时按会处理）。
pub fn persists(cx: &App) -> bool {
    cx.try_global::<VariablesHandle>().is_none_or(|h| h.persist)
}

pub fn variables(cx: &App) -> &VariableSets {
    cx.try_global::<VariablesHandle>()
        .map(|h| &h.sets)
        .unwrap_or(&EMPTY)
}

/// 修改变量：`f` 在副本上改；没变化则什么都不做，否则落盘（`persist` 为 false 时跳过）+ 装回全局。
pub fn update(cx: &mut App, f: impl FnOnce(&mut VariableSets)) {
    let before = variables(cx);
    let mut next = before.clone();
    f(&mut next);
    // Runtime-only team-secret host rules belong to effective snapshots, never the raw global store.
    next.secret_host_rules = SecretHostRules::new();
    if next == *before {
        return;
    }
    // 没安装全局（只有测试会这样）时按可写处理
    let persist = cx.try_global::<VariablesHandle>().is_none_or(|h| h.persist);
    let maybe_store = if persist { store(cx).cloned() } else { None };
    if let Some(store) = maybe_store {
        if store.layout().is_split() {
            let strip = workspaces::should_strip_shared_secrets(cx);
            if strip {
                workspaces::sync_local_secrets_from_sets(cx, &next);
            }
            if !workspaces::is_read_only(cx) {
                workspaces::suppress_watcher(cx);
                store.write_variables_split(next.clone(), strip);
            }
        } else if !workspaces::is_read_only(cx) {
            workspaces::suppress_watcher(cx);
            store.write_variables(next.clone());
        }
    }
    cx.set_global(VariablesHandle {
        sets: next,
        persist,
    });
}

/// 切换激活环境（None = 不用环境）。
pub fn set_active_environment(cx: &mut App, id: Option<Ulid>) {
    update(cx, |s| s.active_environment = id);
}

/// Sets the inherited base environment (`parent_id`) for `env_id`, rejecting assignments that
/// would introduce a self, direct, or transitive inheritance cycle.
///
/// Returns `true` when `env_id` exists and `parent_id` is cycle-free (persisting via [`update`]),
/// or `false` when rejected.
pub fn set_environment_parent(cx: &mut App, env_id: Ulid, parent_id: Option<Ulid>) -> bool {
    let sets = variables(cx);
    if sets.env(Some(env_id)).is_none() {
        return false;
    }
    if let Some(pid) = parent_id
        && (sets.env(Some(pid)).is_none() || sets.would_create_env_cycle(env_id, pid))
    {
        return false;
    }
    update(cx, |s| {
        if let Some(env) = s.env_mut(Some(env_id)) {
            env.parent_id = parent_id;
        }
    });
    true
}

/// 按当前变量表替换一份草稿；`chain` 是请求所在文件夹的祖先链（根 → 叶，未归类为空），
/// 见 [`crate::state::collections::chain`]。
/// 按值接收：调用方手里都是刚取出、用完即丢的草稿，省掉一次多 MB body 的克隆。
#[cfg(test)]
pub fn resolve(cx: &App, chain: &[Ulid], draft: RequestDraft) -> Resolved {
    vars::resolve_draft(draft, &variables(cx).context(chain))
}

/// Same as [`resolve`], but variables come from `env_id` instead of the workspace's active
/// environment (a tab can pin its own environment).
pub fn resolve_for_env(
    cx: &App,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    draft: RequestDraft,
) -> Resolved {
    let eff = workspaces::effective_variables(cx, None);
    let scoped = if eff.sets.secret_host_rules.is_empty() {
        eff.sets
    } else {
        let unrestricted = eff.sets.without_host_restricted_secrets();
        let prelim_ctx = unrestricted.context_for_env(chain, env_id);
        let prelim_url = vars::Resolver::new(&prelim_ctx)
            .resolve(&draft.url)
            .into_owned();
        eff.sets
            .filter_for_target_url(&prelim_url, chain, env_id)
            .sets
    };
    vars::resolve_draft(draft, &scoped.context_for_env(chain, env_id))
}

pub use getcat_core::pipeline::PreparedSend;

/// 发送前的变量处理（逻辑在 core，见 [`getcat_core::pipeline::prepare_send_with_env`]）：在全局变量表的
/// **副本**上执行前置操作再替换，变量与环境作用域取 `env_id`（Tab 可以固定自己的环境）。
/// 本函数不改全局、不写盘；提交返回的 `next` 也不会改变工作区的当前环境。
pub fn prepare_send_for_env(
    cx: &App,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    draft: RequestDraft,
) -> PreparedSend {
    let eff = workspaces::effective_variables(cx, None);
    getcat_core::pipeline::prepare_send_with_env(draft, &eff.sets, chain, env_id, &[])
}

/// Snapshot of effective variables (globals + overrides + team secrets) for background scripts.
pub fn effective_sets(cx: &App, url: Option<&str>) -> VariableSets {
    workspaces::effective_variables(cx, url).sets
}

/// 把后置提取的值写进变量表（环境作用域写进 `env_id`），并把写不进去的提取行改写为「跳过」。
/// 调用方负责先做 generation 校验；渲染「操作」页签之前必须先调它。
pub fn apply_extracted_for_env(
    cx: &mut App,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    report: &mut PostReport,
) {
    if report.extracted.is_empty() && report.script_mutations.is_empty() {
        return;
    }
    update(cx, |sets| {
        ops::apply_extracted_with_env(report, sets, chain, env_id)
    });
}
