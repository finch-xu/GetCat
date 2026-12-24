//! 把运行期间变量表的改动合并回「现在」的变量表。不能整表替换：运行可能持续很久，期间用户
//! 编辑的变量、切换的环境都得保留；只把运行里新写 / 改过的键覆盖过去。

use crate::model::{Variable, VariableSets};

/// `base` 是开始运行时的快照，`after` 是运行结束时的表，`current` 是现在的全局表。
/// 运行器只会新增或改值，不会删除，所以这里也不处理删除。环境 / 文件夹在运行中被删就跳过。
pub fn merge_variable_changes(
    base: &VariableSets,
    after: &VariableSets,
    current: &mut VariableSets,
) {
    merge_list(&base.globals, &after.globals, &mut current.globals);
    for env in &after.environments {
        let Some(target) = current.environments.iter_mut().find(|e| e.id == env.id) else {
            continue;
        };
        let before = base
            .environments
            .iter()
            .find(|e| e.id == env.id)
            .map(|e| e.variables.as_slice())
            .unwrap_or(&[]);
        merge_list(before, &env.variables, &mut target.variables);
    }
    for (id, vars) in &after.folders {
        let before = base.folders.get(id).map(Vec::as_slice).unwrap_or(&[]);
        if before == vars.as_slice() {
            continue;
        }
        let target = current.folders.entry(*id).or_default();
        merge_list(before, vars, target);
    }
}

fn merge_list(before: &[Variable], after: &[Variable], current: &mut Vec<Variable>) {
    for v in after {
        if before.iter().any(|b| b == v) {
            continue;
        }
        match current.iter_mut().find(|c| c.key == v.key) {
            Some(c) => *c = v.clone(),
            None => current.push(v.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Environment, Ulid};

    #[test]
    fn merge_keeps_concurrent_edits_and_applies_run_changes() {
        let env_id = Ulid::generate();
        let folder = Ulid::generate();
        let base = VariableSets {
            globals: vec![Variable::new("token", "old"), Variable::new("a", "1")],
            environments: vec![Environment {
                id: env_id,
                name: "dev".into(),
                variables: vec![Variable::new("x", "1")],
                color: None,
                protected: false,
                parent_id: None,
            }],
            active_environment: Some(env_id),
            ..Default::default()
        };
        let mut after = base.clone();
        after.globals[0].value = "new".into();
        after.environments[0]
            .variables
            .push(Variable::new("y", "2"));
        after.folders.insert(folder, vec![Variable::new("f", "3")]);
        // 运行期间用户改了 a、切掉了环境
        let mut current = base.clone();
        current.globals[1].value = "edited".into();
        current.active_environment = None;
        merge_variable_changes(&base, &after, &mut current);
        assert_eq!(current.globals[0].value, "new");
        assert_eq!(current.globals[1].value, "edited");
        assert_eq!(current.active_environment, None);
        assert_eq!(current.environments[0].variables.len(), 2);
        assert_eq!(current.folders[&folder][0].value, "3");
        // 环境在运行中被删：跳过
        let mut gone = VariableSets::default();
        merge_variable_changes(&base, &after, &mut gone);
        assert!(gone.environments.is_empty());
        assert_eq!(gone.globals.len(), 1);
    }
}
