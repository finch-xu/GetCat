//! 一次发送的准备流程，app 的单请求发送、集合运行器与 CLI 共用。
//!
//! 顺序：文件夹合成（[`crate::folders::effective::compose`]，调用方先做）→ 前置操作在变量表
//! **副本**上执行 → 按副本替换草稿 →（若有）前置 JS 脚本 → 若脚本改动了变量再补做一次替换。
//! 副本只在请求确定能发出后由调用方提交。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::folders::effective::ScriptUnit;
use crate::model::{PreOp, RequestDraft, Ulid, Variable, VariableSets};
use crate::ops::{self, OpOutcome};
use crate::script::{self, ScriptRunOutcome};
use crate::vars::{self, Resolved};

/// [`prepare_send`] 的结果。
pub struct PreparedSend {
    /// 执行过前置操作 / 前置脚本的变量表副本；都没有时为 None，或前置脚本失败时也为 None（不提交）。
    /// 调用方要等请求真正能发出（`http::prepare` 成功）后再提交——发不出去就丢掉。
    pub next: Option<VariableSets>,
    /// 每条启用的前置操作一行。
    pub pre_results: Vec<(PreOp, OpOutcome)>,
    /// Pre-request JS script execution outcomes (root → leaf → request).
    pub pre_scripts: Vec<ScriptRunOutcome>,
    /// First pre-request script runtime/syntax error, if any.
    pub pre_script_error: Option<String>,
    /// 按副本替换后的草稿；`unresolved` 已并入前置操作值里的未解析名。
    pub resolved: Resolved,
}

/// 发送前的变量处理。`chain` 是请求所在文件夹的祖先链（根 → 叶）；`overlay` 是盖过一切的
/// 最高层变量（运行器的数据行，单请求发送时为空）。不改 `sets`。
pub fn prepare_send(
    draft: RequestDraft,
    sets: &VariableSets,
    chain: &[Ulid],
    overlay: &[Variable],
) -> PreparedSend {
    prepare_send_with_env(draft, sets, chain, sets.active_environment, overlay)
}

/// Same as [`prepare_send`], but variables resolve (and pre-ops write) against `env_id` instead of
/// the workspace's active environment, so a tab can pin its own environment.
///
/// The returned `next` keeps the original `active_environment`: committing it must never change
/// which environment the rest of the workspace follows.
pub fn prepare_send_with_env(
    draft: RequestDraft,
    sets: &VariableSets,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    overlay: &[Variable],
) -> PreparedSend {
    let own_script = draft.pre_script.is_active().then(|| ScriptUnit {
        folder: None,
        code: draft.pre_script.code.clone(),
    });
    let units: &[ScriptUnit] = own_script.as_slice();
    prepare_send_with_scripts(draft, units, sets, chain, env_id, overlay, None)
}

/// Full pre-send pipeline taking composed pre-request JS units (inherited root → leaf + request).
pub fn prepare_send_with_scripts(
    draft: RequestDraft,
    pre_scripts: &[ScriptUnit],
    sets: &VariableSets,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    overlay: &[Variable],
    cancel: Option<Arc<AtomicBool>>,
) -> PreparedSend {
    let has_pre_ops = draft.pre_ops.iter().any(|o| o.enabled);
    if !has_pre_ops && pre_scripts.is_empty() {
        return PreparedSend {
            next: None,
            pre_results: Vec::new(),
            pre_scripts: Vec::new(),
            pre_script_error: None,
            resolved: vars::resolve_draft(
                draft,
                &sets.context_for_env(chain, env_id).with_overlay(overlay),
            ),
        };
    }
    let mut next = sets.clone();
    // Pre-ops address "the active environment"; point it at the tab's environment while they run.
    next.active_environment = env_id;
    let pre = if has_pre_ops {
        ops::run_pre_ops_with(&draft.pre_ops, &mut next, chain, overlay)
    } else {
        ops::PreReport::default()
    };
    let mut resolved = vars::resolve_draft(
        draft,
        &next.context_for_env(chain, env_id).with_overlay(overlay),
    );
    resolved.unresolved.extend(pre.unresolved);

    let mut script_outcomes = Vec::new();
    let mut script_error = None;
    if !pre_scripts.is_empty() {
        let report = script::run_pre_scripts(
            pre_scripts,
            &mut resolved.draft,
            &mut next,
            chain,
            env_id,
            overlay,
            cancel,
        );
        script_outcomes = report.outcomes;
        script_error = report.failed;
        if script_error.is_none() && report.vars_modified {
            // Re-resolve any `{{var}}` placeholders whose values were set or updated by the script.
            let second = vars::resolve_draft(
                resolved.draft,
                &next.context_for_env(chain, env_id).with_overlay(overlay),
            );
            resolved.draft = second.draft;
            resolved.unresolved = second.unresolved;
        }
    }

    next.active_environment = sets.active_environment;
    let next = if script_error.is_some() {
        None
    } else {
        Some(next)
    };
    PreparedSend {
        next,
        pre_results: pre.results,
        pre_scripts: script_outcomes,
        pre_script_error: script_error,
        resolved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Environment, PreOpKind, VarScope};

    fn sets() -> VariableSets {
        let env = Environment {
            id: Ulid::generate(),
            name: "dev".into(),
            variables: vec![Variable::new("host", "env.example")],
            color: None,
            protected: false,
        };
        VariableSets {
            globals: vec![Variable::new("host", "global.example")],
            active_environment: Some(env.id),
            environments: vec![env],
            ..Default::default()
        }
    }

    fn draft(url: &str) -> RequestDraft {
        RequestDraft {
            url: url.into(),
            ..Default::default()
        }
    }

    /// 数据行变量在前置操作的值里也要能用（用行里的账号拼出鉴权值是常见写法）。
    #[test]
    fn pre_ops_see_the_overlay() {
        let mut d = draft("https://h/{{basic}}");
        d.pre_ops.push(PreOp {
            enabled: true,
            kind: PreOpKind::SetVariable {
                scope: VarScope::Global,
                key: "basic".into(),
                value: "{{user}}:{{pass}}".into(),
            },
        });
        let row = [Variable::new("user", "u"), Variable::new("pass", "p")];
        let p = prepare_send(d, &sets(), &[], &row);
        assert_eq!(p.resolved.draft.url, "https://h/u:p");
        assert!(
            p.resolved.unresolved.is_empty(),
            "{:?}",
            p.resolved.unresolved
        );
    }

    #[test]
    fn prepare_send_without_pre_ops_does_not_clone() {
        let p = prepare_send(draft("https://{{host}}/{{nope}}"), &sets(), &[], &[]);
        assert!(p.next.is_none());
        assert!(p.pre_results.is_empty());
        assert_eq!(p.resolved.draft.url, "https://env.example/{{nope}}");
        assert!(p.resolved.unresolved.contains("nope"));
    }

    #[test]
    fn prepare_send_runs_pre_ops_on_copy() {
        let base = sets();
        let mut d = draft("https://{{host}}/{{token}}");
        d.pre_ops.push(PreOp {
            enabled: true,
            kind: PreOpKind::SetVariable {
                scope: VarScope::Global,
                key: "token".into(),
                value: "t-1".into(),
            },
        });
        let p = prepare_send(d, &base, &[], &[]);
        assert_eq!(p.resolved.draft.url, "https://env.example/t-1");
        let next = p.next.expect("有前置操作就有副本");
        assert!(next.globals.iter().any(|v| v.key == "token"));
        assert!(!base.globals.iter().any(|v| v.key == "token"), "原表不变");
        assert_eq!(p.pre_results.len(), 1);
    }

    #[test]
    fn overlay_beats_environment() {
        let row = vec![Variable::new("host", "data.example")];
        let p = prepare_send(draft("https://{{host}}/"), &sets(), &[], &row);
        assert_eq!(p.resolved.draft.url, "https://data.example/");
    }

    #[test]
    fn prepare_send_with_env_resolves_against_the_chosen_environment() {
        let mut base = sets();
        let other = Environment {
            id: Ulid::generate(),
            name: "prod".into(),
            variables: vec![Variable::new("host", "prod.example")],
            color: None,
            protected: false,
        };
        let other_id = other.id;
        base.environments.push(other);
        let global_env = base.active_environment;

        let p = prepare_send_with_env(draft("https://{{host}}/"), &base, &[], Some(other_id), &[]);
        assert_eq!(p.resolved.draft.url, "https://prod.example/");
        let p = prepare_send_with_env(draft("https://{{host}}/"), &base, &[], None, &[]);
        assert_eq!(p.resolved.draft.url, "https://global.example/");
        assert_eq!(base.active_environment, global_env);
    }

    #[test]
    fn pre_ops_write_the_tab_environment_without_touching_the_global_one() {
        let mut base = sets();
        let other = Environment {
            id: Ulid::generate(),
            name: "prod".into(),
            variables: Vec::new(),
            color: None,
            protected: false,
        };
        let other_id = other.id;
        base.environments.push(other);
        let global_env = base.active_environment;

        let mut d = draft("https://h/{{token}}");
        d.pre_ops.push(PreOp {
            enabled: true,
            kind: PreOpKind::SetVariable {
                scope: VarScope::Environment,
                key: "token".into(),
                value: "t-prod".into(),
            },
        });
        let p = prepare_send_with_env(d, &base, &[], Some(other_id), &[]);
        assert_eq!(p.resolved.draft.url, "https://h/t-prod");
        let next = p.next.expect("pre-ops produce a copy");
        assert_eq!(
            next.active_environment, global_env,
            "committing the copy must not move the global environment"
        );
        assert!(
            next.env(Some(other_id))
                .unwrap()
                .variables
                .iter()
                .any(|v| v.key == "token" && v.value == "t-prod")
        );
        assert!(
            !next
                .active_env()
                .unwrap()
                .variables
                .iter()
                .any(|v| v.key == "token"),
            "the globally active environment is untouched"
        );
    }

    #[test]
    fn pre_script_modifies_vars_and_re_resolves_placeholders() {
        let mut base = sets();
        base.globals.push(Variable::new("secret", "topsecret"));
        let mut d = draft("https://{{host}}/items");
        d.headers
            .push(crate::model::KeyValue::new("X-Signed", "{{computed_sig}}"));
        d.pre_script = crate::model::ScriptSlot {
            enabled: true,
            code: "env.set('computed_sig', crypto.sha256(vars.get('secret')));".into(),
        };
        let p = prepare_send_with_env(d, &base, &[], base.active_environment, &[]);
        assert_eq!(p.pre_script_error, None);
        assert!(
            p.resolved.unresolved.is_empty(),
            "{:?}",
            p.resolved.unresolved
        );
        let expected = crate::script::crypto::sha256_digest(
            b"topsecret",
            crate::script::crypto::DigestEncoding::Hex,
        );
        assert_eq!(p.resolved.draft.headers[0].value, expected);
        assert!(p.next.is_some());

        // Failing pre-script discards `next` so partial variable mutations are not committed.
        let mut bad = draft("https://{{host}}/items");
        bad.pre_script = crate::model::ScriptSlot {
            enabled: true,
            code: "env.set('partial', '1'); throw new Error('boom');".into(),
        };
        let failed = prepare_send_with_env(bad, &base, &[], base.active_environment, &[]);
        assert!(failed.pre_script_error.as_deref().unwrap().contains("boom"));
        assert!(failed.next.is_none());
    }
}
