//! 旧版单层分类（`SavedRequest.group` + `VariableSets.groups`）到文件夹树的迁移。
//!
//! 纯函数、幂等：同名分类总是映射到**根级**同名文件夹（已存在就复用），所以中途崩溃后
//! 拿部分写入的结果重跑，不会多出重复文件夹。调用方按 collections → variables → 请求的顺序落盘。

use std::collections::BTreeSet;

use crate::model::{SavedRequest, Ulid, VariableSets};

use super::{Collections, Folder, MAX_FOLDER_NAME_LEN, normalize_folder_name, truncate_name};

/// 一次迁移改了什么；调用方只需写回有改动的部分。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GroupMigration {
    pub collections_changed: bool,
    pub variables_changed: bool,
    pub requests_changed: Vec<Ulid>,
}

impl GroupMigration {
    pub fn is_noop(&self) -> bool {
        !self.collections_changed && !self.variables_changed && self.requests_changed.is_empty()
    }
}

pub fn migrate_groups(
    collections: &mut Collections,
    requests: &mut [SavedRequest],
    vars: &mut VariableSets,
) -> GroupMigration {
    let mut out = GroupMigration::default();
    // 需要文件夹的名字：请求上的分类（未归入文件夹的）+ 分类变量（含没有请求的"孤儿"分类）
    let mut names: BTreeSet<String> = requests
        .iter()
        .filter(|r| r.folder.is_none())
        .filter_map(|r| r.group.as_deref().and_then(legacy_folder_name))
        .collect();
    names.extend(vars.groups.keys().filter_map(|g| legacy_folder_name(g)));
    for name in &names {
        root_folder(collections, name, &mut out);
    }

    for request in requests.iter_mut() {
        let Some(group) = request.group.take() else {
            continue;
        };
        if request.folder.is_none() {
            request.folder =
                legacy_folder_name(&group).map(|n| root_folder(collections, &n, &mut out));
        }
        out.requests_changed.push(request.id);
    }

    for (group, moved) in std::mem::take(&mut vars.groups) {
        out.variables_changed = true;
        let Some(name) = legacy_folder_name(&group) else {
            continue;
        };
        let id = root_folder(collections, &name, &mut out);
        let target = vars.folders.entry(id).or_default();
        for v in moved {
            if !target.iter().any(|t| t.key == v.key) {
                target.push(v);
            }
        }
    }
    out
}

/// 旧分类名 → 文件夹名。旧版不限长度，超长的按字符边界截断而不是丢弃，
/// 否则请求会变成未归类、分类变量会随 `groups` 清空而永久丢失。
/// 只有空白名（旧版本身不会产生）才映射为未归类。
fn legacy_folder_name(group: &str) -> Option<String> {
    normalize_folder_name(truncate_name(group.trim(), MAX_FOLDER_NAME_LEN))
}

/// 根级同名文件夹的 id；没有就新建，排在现有根文件夹之后。
/// 先找精确同名，再找忽略大小写同名：文件夹在同级内不区分大小写唯一，
/// 旧分类 "API" / "api" 只能落进同一个文件夹，否则会出现无法再移动的冲突兄弟。
fn root_folder(collections: &mut Collections, name: &str, out: &mut GroupMigration) -> Ulid {
    let roots = || collections.folders.iter().filter(|f| f.parent.is_none());
    let lower = name.to_lowercase();
    if let Some(f) = roots()
        .find(|f| f.name == name)
        .or_else(|| roots().find(|f| f.name.to_lowercase() == lower))
    {
        return f.id;
    }
    let order = collections
        .folders
        .iter()
        .filter(|f| f.parent.is_none())
        .map(|f| f.order + 1)
        .max()
        .unwrap_or(0);
    let folder = Folder {
        order,
        ..Folder::new(name, None)
    };
    let id = folder.id;
    collections.folders.push(folder);
    out.collections_changed = true;
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RequestDraft, Variable};

    fn req(name: &str, group: Option<&str>) -> SavedRequest {
        SavedRequest {
            group: group.map(str::to_string),
            ..SavedRequest::new(name, RequestDraft::default())
        }
    }

    fn root_named<'a>(c: &'a Collections, name: &str) -> &'a Folder {
        c.folders
            .iter()
            .find(|f| f.parent.is_none() && f.name == name)
            .unwrap_or_else(|| panic!("没有根文件夹 {name}"))
    }

    #[test]
    fn groups_become_root_folders() {
        let mut c = Collections::default();
        let mut reqs = vec![
            req("a", Some("订单")),
            req("b", Some(" 订单 ")),
            req("c", Some("用户")),
            req("d", None),
        ];
        let mut vars = VariableSets::default();
        let out = migrate_groups(&mut c, &mut reqs, &mut vars);
        assert!(out.collections_changed);
        assert_eq!(out.requests_changed.len(), 3);
        assert_eq!(c.folders.len(), 2);
        let orders = root_named(&c, "订单").id;
        assert_eq!(reqs[0].folder, Some(orders));
        assert_eq!(reqs[1].folder, Some(orders));
        assert_eq!(reqs[2].folder, Some(root_named(&c, "用户").id));
        assert_eq!(reqs[3].folder, None);
        assert!(reqs.iter().all(|r| r.group.is_none()));
    }

    #[test]
    fn group_variables_move_with_the_folder() {
        let mut c = Collections::default();
        let mut reqs = vec![req("a", Some("订单"))];
        let mut vars = VariableSets::default();
        vars.groups
            .insert("订单".into(), vec![Variable::new("k", "v")]);
        let out = migrate_groups(&mut c, &mut reqs, &mut vars);
        assert!(out.variables_changed);
        let id = root_named(&c, "订单").id;
        assert_eq!(vars.folder_vars(id), [Variable::new("k", "v")]);
        assert!(vars.groups.is_empty());
    }

    #[test]
    fn existing_folder_vars_win_on_merge() {
        let mut c = Collections::default();
        let existing = Folder::new("订单", None);
        let id = existing.id;
        c.folders.push(existing);
        let mut vars = VariableSets::default();
        vars.folders.insert(id, vec![Variable::new("k", "keep")]);
        vars.groups.insert(
            "订单".into(),
            vec![Variable::new("k", "old"), Variable::new("extra", "1")],
        );
        migrate_groups(&mut c, &mut [], &mut vars);
        assert_eq!(
            vars.folder_vars(id),
            [Variable::new("k", "keep"), Variable::new("extra", "1")]
        );
    }

    #[test]
    fn orphan_group_vars_get_a_folder() {
        let mut c = Collections::default();
        let mut vars = VariableSets::default();
        vars.groups
            .insert("孤儿".into(), vec![Variable::new("k", "v")]);
        migrate_groups(&mut c, &mut [], &mut vars);
        let id = root_named(&c, "孤儿").id;
        assert_eq!(vars.folder_vars(id).len(), 1);
    }

    #[test]
    fn migration_is_idempotent_after_partial_write() {
        let original = vec![req("a", Some("订单")), req("b", Some("用户"))];
        let mut c = Collections::default();
        let mut first = original.clone();
        migrate_groups(&mut c, &mut first, &mut VariableSets::default());
        // 模拟：collections.json 已写，请求文件没写（磁盘上仍是带 group 的旧请求）
        let mut again = original.clone();
        let mut c2 = c.clone();
        let out = migrate_groups(&mut c2, &mut again, &mut VariableSets::default());
        assert!(!out.collections_changed);
        assert_eq!(c2, c);
        assert_eq!(again[0].folder, first[0].folder);
        assert_eq!(again[1].folder, first[1].folder);
    }

    #[test]
    fn second_run_is_a_no_op() {
        let mut c = Collections::default();
        let mut reqs = vec![req("a", Some("订单"))];
        let mut vars = VariableSets::default();
        vars.groups
            .insert("订单".into(), vec![Variable::new("k", "v")]);
        migrate_groups(&mut c, &mut reqs, &mut vars);
        assert!(migrate_groups(&mut c, &mut reqs, &mut vars).is_noop());
    }

    #[test]
    fn request_already_in_a_folder_only_drops_the_stale_group() {
        let folder = Folder::new("新", None);
        let mut c = Collections {
            folders: vec![folder.clone()],
        };
        let mut r = req("a", Some("旧"));
        r.folder = Some(folder.id);
        let mut reqs = vec![r];
        let out = migrate_groups(&mut c, &mut reqs, &mut VariableSets::default());
        assert_eq!(reqs[0].folder, Some(folder.id));
        assert!(reqs[0].group.is_none());
        assert_eq!(c.folders.len(), 1, "不应为过期的 group 新建文件夹");
        assert_eq!(out.requests_changed, vec![reqs[0].id]);
    }

    #[test]
    fn blank_group_is_treated_as_uncategorized() {
        let mut c = Collections::default();
        let mut reqs = vec![req("a", Some("   "))];
        let out = migrate_groups(&mut c, &mut reqs, &mut VariableSets::default());
        assert!(c.folders.is_empty());
        assert!(reqs[0].folder.is_none() && reqs[0].group.is_none());
        assert_eq!(out.requests_changed.len(), 1);
    }

    #[test]
    fn overlong_group_names_are_truncated_not_dropped() {
        // 旧版分类名没有长度上限：60 个汉字 = 180 字节，超过 MAX_FOLDER_NAME_LEN
        let long = "订".repeat(60);
        let mut c = Collections::default();
        let mut reqs = vec![req("a", Some(&long))];
        let mut vars = VariableSets::default();
        vars.groups
            .insert(long.clone(), vec![Variable::new("token", "s3cret")]);
        migrate_groups(&mut c, &mut reqs, &mut vars);
        assert_eq!(c.folders.len(), 1);
        let folder = &c.folders[0];
        assert!(folder.name.len() <= crate::folders::MAX_FOLDER_NAME_LEN);
        assert!(long.starts_with(&folder.name), "按字符边界截断");
        assert_eq!(reqs[0].folder, Some(folder.id));
        assert_eq!(
            vars.folder_vars(folder.id),
            [Variable::new("token", "s3cret")]
        );
        // 再跑一次不多建文件夹
        let again = migrate_groups(&mut c, &mut reqs, &mut vars);
        assert!(again.is_noop());
    }

    #[test]
    fn groups_differing_only_in_case_share_one_folder() {
        // 文件夹在同级内不区分大小写地唯一；旧分类 "API" / "api" 不能变成两个冲突的同名文件夹
        let mut c = Collections::default();
        let existing = Folder::new("Orders", None);
        let orders = existing.id;
        c.folders.push(existing);
        let mut reqs = vec![
            req("a", Some("API")),
            req("b", Some("api")),
            req("c", Some("orders")),
        ];
        let mut vars = VariableSets::default();
        vars.groups
            .insert("Api".into(), vec![Variable::new("k", "v")]);
        migrate_groups(&mut c, &mut reqs, &mut vars);
        assert_eq!(c.folders.len(), 2);
        assert_eq!(reqs[0].folder, reqs[1].folder);
        assert_eq!(reqs[2].folder, Some(orders));
        assert_eq!(
            vars.folder_vars(reqs[0].folder.unwrap()),
            [Variable::new("k", "v")]
        );
    }
}
