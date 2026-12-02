//! 侧栏「已保存」树的可见行与文件夹选择器的选项：纯函数，不碰 gpui 实体，便于单测。

use std::collections::{HashMap, HashSet};

use getcat_core::folders::Collections;
use getcat_core::model::{SavedRequest, Ulid};

/// 树的一行。`depth` 从 0 开始，渲染时按它缩进。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeRow {
    Folder {
        id: Ulid,
        depth: usize,
        expanded: bool,
        /// 子孙里的请求总数（折叠时也能看出里面有多少）。
        count: usize,
    },
    /// `index` 是请求在 `saved` 切片里的下标。
    Request { index: usize, depth: usize },
}

/// 请求实际归属的文件夹：`folder` 指向不存在的文件夹时视为未归类。
pub fn effective_folder(c: &Collections, request: &SavedRequest) -> Option<Ulid> {
    request.folder.filter(|id| c.get(*id).is_some())
}

/// 当前展开状态下的可见行：每层先文件夹（按 `Collections::children` 的顺序）、后请求（按名字），
/// 未归类的请求放在最后、depth 0。折叠的文件夹不输出子孙。
pub fn visible_rows(
    c: &Collections,
    saved: &[SavedRequest],
    expanded: &HashSet<Ulid>,
) -> Vec<TreeRow> {
    let mut by_folder: HashMap<Option<Ulid>, Vec<usize>> = HashMap::new();
    for (ix, r) in saved.iter().enumerate() {
        by_folder
            .entry(effective_folder(c, r))
            .or_default()
            .push(ix);
    }
    for list in by_folder.values_mut() {
        list.sort_by(|&a, &b| {
            saved[a]
                .name
                .to_lowercase()
                .cmp(&saved[b].name.to_lowercase())
                .then(a.cmp(&b))
        });
    }
    let counts = subtree_counts(c, &by_folder);
    let mut rows = Vec::new();
    let mut visited = HashSet::new();
    push_level(
        c,
        None,
        0,
        expanded,
        &by_folder,
        &counts,
        &mut visited,
        &mut rows,
    );
    rows
}

#[allow(clippy::too_many_arguments)]
fn push_level(
    c: &Collections,
    parent: Option<Ulid>,
    depth: usize,
    expanded: &HashSet<Ulid>,
    by_folder: &HashMap<Option<Ulid>, Vec<usize>>,
    counts: &HashMap<Ulid, usize>,
    visited: &mut HashSet<Ulid>,
    rows: &mut Vec<TreeRow>,
) {
    for folder in c.children(parent) {
        // repair 过的树不会成环；这里再防一次，坏数据也不至于无限递归
        if !visited.insert(folder.id) {
            continue;
        }
        let open = expanded.contains(&folder.id);
        rows.push(TreeRow::Folder {
            id: folder.id,
            depth,
            expanded: open,
            count: counts.get(&folder.id).copied().unwrap_or(0),
        });
        if open {
            push_level(
                c,
                Some(folder.id),
                depth + 1,
                expanded,
                by_folder,
                counts,
                visited,
                rows,
            );
        }
    }
    if let Some(requests) = by_folder.get(&parent) {
        rows.extend(
            requests
                .iter()
                .map(|&index| TreeRow::Request { index, depth }),
        );
    }
}

/// 每个文件夹子孙里的请求总数。
fn subtree_counts(
    c: &Collections,
    by_folder: &HashMap<Option<Ulid>, Vec<usize>>,
) -> HashMap<Ulid, usize> {
    let mut counts = HashMap::new();
    for (folder, list) in by_folder {
        for id in c.chain(*folder) {
            *counts.entry(id).or_insert(0) += list.len();
        }
    }
    counts
}

/// 全部文件夹按树的先序遍历排列，每项带 `A / B / C` 形式的路径标签。
/// 保存对话框、「移动到…」与变量面板的文件夹下拉共用。
pub fn folder_options(c: &Collections) -> Vec<(Ulid, String)> {
    let mut out = Vec::new();
    let mut stack: Vec<Ulid> = c.children(None).iter().rev().map(|f| f.id).collect();
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        out.push((id, c.path_label(id)));
        stack.extend(c.children(Some(id)).iter().rev().map(|f| f.id));
    }
    out
}

#[cfg(test)]
mod tests {
    use getcat_core::folders::Folder;
    use getcat_core::model::RequestDraft;

    use super::*;

    fn req(name: &str, folder: Option<Ulid>) -> SavedRequest {
        SavedRequest {
            folder,
            ..SavedRequest::new(name, RequestDraft::default())
        }
    }

    /// A ⊃ B；请求：a1∈A，b1∈B，root1 未归类
    fn fixture() -> (Collections, Vec<SavedRequest>, Ulid, Ulid) {
        let a = Folder::new("A", None);
        let b = Folder::new("B", Some(a.id));
        let (aid, bid) = (a.id, b.id);
        let saved = vec![
            req("root1", None),
            req("b1", Some(bid)),
            req("a1", Some(aid)),
        ];
        (
            Collections {
                folders: vec![b, a],
            },
            saved,
            aid,
            bid,
        )
    }

    #[test]
    fn collapsed_folder_hides_descendants() {
        let (c, saved, aid, _) = fixture();
        let rows = visible_rows(&c, &saved, &HashSet::new());
        assert_eq!(
            rows,
            vec![
                TreeRow::Folder {
                    id: aid,
                    depth: 0,
                    expanded: false,
                    count: 2
                },
                TreeRow::Request { index: 0, depth: 0 },
            ]
        );
    }

    #[test]
    fn expanded_tree_lists_folders_before_requests_with_depth() {
        let (c, saved, aid, bid) = fixture();
        let rows = visible_rows(&c, &saved, &HashSet::from([aid, bid]));
        assert_eq!(
            rows,
            vec![
                TreeRow::Folder {
                    id: aid,
                    depth: 0,
                    expanded: true,
                    count: 2
                },
                TreeRow::Folder {
                    id: bid,
                    depth: 1,
                    expanded: true,
                    count: 1
                },
                TreeRow::Request { index: 1, depth: 2 },
                TreeRow::Request { index: 2, depth: 1 },
                TreeRow::Request { index: 0, depth: 0 },
            ]
        );
    }

    #[test]
    fn counts_include_nested_requests() {
        let (c, saved, aid, _) = fixture();
        let rows = visible_rows(&c, &saved, &HashSet::new());
        assert!(matches!(rows[0], TreeRow::Folder { id, count: 2, .. } if id == aid));
    }

    #[test]
    fn dangling_folder_requests_fall_to_root() {
        let (c, mut saved, _, _) = fixture();
        saved.push(req("lost", Some(Ulid::generate())));
        let rows = visible_rows(&c, &saved, &HashSet::new());
        assert!(rows.contains(&TreeRow::Request { index: 3, depth: 0 }));
        assert!(effective_folder(&c, &saved[3]).is_none());
    }

    #[test]
    fn folder_options_are_preorder_with_path_labels() {
        let (mut c, _, aid, bid) = fixture();
        let z = Folder::new("Z", None);
        let zid = z.id;
        c.folders.push(z);
        assert_eq!(
            folder_options(&c),
            vec![
                (aid, "A".to_string()),
                (bid, "A / B".to_string()),
                (zid, "Z".to_string()),
            ]
        );
    }
}
