//! 文件夹树（全局）：内存里一份 [`Collections`]，改动后写 `collections.json`。
//! 与 [`crate::state::variables`] 同款：`update` 在副本上改、比对、落盘、`set_global`。
//!
//! 做成全局而不是挂在 Workspace 上：Tab 发送时要算文件夹祖先链（文件夹变量），而 ⌘⏎ 的
//! listener 在 `Workspace::update` 内部更新 Tab，回读 Workspace 会重入 panic。

use getcat_core::folders::Collections;
use getcat_core::folders::effective::{self, EffectiveSources};
use getcat_core::folders::migrate::{GroupMigration, migrate_groups};
use getcat_core::model::{RequestDraft, Ulid};
use getcat_core::store::codec::decode;
use getcat_core::store::{Loaded, Store};
use gpui_kit::{App, Global};

use crate::state::{store::store, variables, workspaces};

pub struct CollectionsHandle {
    collections: Collections,
    /// 改动是否落盘（`collections.json` 在但读不出来时为 false，免得覆盖用户的树）。
    persist: bool,
}

impl Global for CollectionsHandle {}

static EMPTY: Collections = Collections {
    folders: Vec::new(),
};

/// 启动时安装；`persist` 的判定与变量相同（见 [`variables::should_persist`]）。
pub fn install(cx: &mut App, loaded: Option<Collections>, persist: bool) {
    cx.set_global(CollectionsHandle {
        collections: loaded.unwrap_or_default(),
        persist,
    });
}

pub fn collections(cx: &App) -> &Collections {
    cx.try_global::<CollectionsHandle>()
        .map(|h| &h.collections)
        .unwrap_or(&EMPTY)
}

fn persist(cx: &App) -> bool {
    cx.try_global::<CollectionsHandle>()
        .is_none_or(|h| h.persist)
}

/// 修改文件夹树：`f` 在副本上改；没变化则什么都不做，否则落盘 + 装回全局。
pub fn update(cx: &mut App, f: impl FnOnce(&mut Collections)) {
    let before = collections(cx);
    let mut next = before.clone();
    f(&mut next);
    if next == *before {
        return;
    }
    let persist = persist(cx);
    if persist
        && !workspaces::is_read_only(cx)
        && let Some(store) = store(cx)
    {
        workspaces::suppress_watcher(cx);
        if store.layout().is_split() {
            let strip = workspaces::should_strip_shared_secrets(cx);
            let fvars = variables::variables(cx).folders.clone();
            store.write_collections_split(next.clone(), &fvars, strip);
        } else {
            store.write_collections(next.clone());
        }
    }
    cx.set_global(CollectionsHandle {
        collections: next,
        persist,
    });
}

/// 请求所在文件夹的祖先链（根 → 叶）；未归类或文件夹已不存在时为空。
pub fn chain(cx: &App, folder: Option<Ulid>) -> Vec<Ulid> {
    collections(cx).chain(folder)
}

/// 合成发送 / 代码生成用的有效请求：按工作区全局请求头 + 祖先链继承文件夹配置（base URL、鉴权、请求头与前后置操作）。
pub fn effective_draft(
    cx: &App,
    folder: Option<Ulid>,
    draft: RequestDraft,
) -> (RequestDraft, EffectiveSources) {
    effective::compose_with_globals(
        draft,
        workspaces::global_headers(cx),
        &collections(cx).config_chain(folder),
    )
}

/// 把旧版分类迁移成文件夹（启动与重开窗口都调；幂等）。
///
/// 要求文件夹树与变量都已安装。任一方不可落盘（文件在但读不出来）时跳过：迁移会新建文件夹、
/// 改写请求，而读不出来的那份文件里可能已经有迁移结果，贸然再做会产生重复文件夹。
/// 落盘顺序 collections → variables → 请求：中途崩溃时重跑能复用已写下的文件夹（见 `migrate_groups`）。
///
/// 请求文件一旦写回就不再带旧分类名，所以写请求之前先确认 `collections.json` 真的落了盘
/// （在写入队列里读回校验）；写失败就保持请求原样，旧分类留到下次启动再迁移。
pub fn migrate_loaded(cx: &mut App, loaded: &mut Loaded) -> GroupMigration {
    let vars_persist = variables::persists(cx);
    if !persist(cx) || !vars_persist {
        return GroupMigration::default();
    }
    if !loaded.requests.iter().any(|r| r.group.is_some())
        && variables::variables(cx).groups.is_empty()
    {
        return GroupMigration::default();
    }
    let mut tree = collections(cx).clone();
    let mut sets = variables::variables(cx).clone();
    let original = loaded.requests.clone();
    let mut out = migrate_groups(&mut tree, &mut loaded.requests, &mut sets);
    if out.is_noop() {
        return out;
    }
    if out.collections_changed {
        update(cx, |c| *c = tree.clone());
    }
    if out.variables_changed {
        variables::update(cx, |s| *s = sets);
    }
    if let Some(store) = store(cx) {
        if out.collections_changed && !persisted(store, &tree) {
            tracing::warn!("collections.json was not written; legacy categories stay on requests");
            loaded.requests = original;
            out.requests_changed.clear();
            return out;
        }
        for request in loaded
            .requests
            .iter()
            .filter(|r| out.requests_changed.contains(&r.id))
        {
            store.write_request(request.clone());
        }
    }
    out
}

/// 写入队列里读回 `collections.json`，确认迁移新建的文件夹都已落盘。
fn persisted(store: &Store, expected: &Collections) -> bool {
    let path = store.layout().collections_path();
    let on_disk = store.read_snapshot(move || {
        std::fs::read(&path)
            .ok()
            .and_then(|bytes| decode::<Collections>(&bytes).ok())
    });
    matches!(on_disk, Ok(Some(disk)) if expected.folders.iter().all(|f| disk.get(f.id).is_some()))
}
