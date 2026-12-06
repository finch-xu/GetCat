//! Cookie 罐（全局）：一个 [`SharedJar`] 挂在所有 HTTP client 上，按当前环境路由。
//!
//! 罐在 [`crate::bridge::init`] 里就装好（client 第一次构建时就要挂上它），启动读取完成后
//! 由 [`load`] 把 `cookies.json` 的内容灌进去。环境切换由这里订阅变量表自动跟上。
//!
//! 写盘不是每次 Set-Cookie 都写：罐在 tokio 线程上被改，这里只在主线程的几个时机
//! （请求完成、抽屉里编辑）比对修订号，有变化才交给 Store 写入线程。

use getcat_core::cookies::{CookieFile, GLOBAL_SCOPE, SharedJar};
use getcat_core::model::Ulid;
use gpui_kit::{App, Global};

use crate::state::store::store;
use crate::state::variables::{self, VariablesHandle};

pub struct CookieJarHandle {
    jar: SharedJar,
    /// 最近一次落盘（或启动读取）时的修订号。
    saved_revision: u64,
    /// `cookies.json` 在但读不出来时为 false：只改内存，免得覆盖用户的数据。
    persist: bool,
}

impl Global for CookieJarHandle {}

/// 装一个空罐并开始跟随当前环境。可重复调用（测试会多次 init），已装过就不动。
pub fn init(cx: &mut App) {
    if cx.has_global::<CookieJarHandle>() {
        return;
    }
    let jar = SharedJar::default();
    cx.set_global(CookieJarHandle {
        saved_revision: jar.revision(),
        jar,
        persist: true,
    });
    sync_scope(cx);
    cx.observe_global::<VariablesHandle>(sync_scope).detach();
}

/// 启动读取完成后灌入落盘内容。
pub fn load(cx: &mut App, file: Option<CookieFile>, persist: bool) {
    init(cx);
    let handle = cx.global_mut::<CookieJarHandle>();
    handle.jar.load(file.unwrap_or_default());
    handle.saved_revision = handle.jar.revision();
    handle.persist = persist;
    sync_scope(cx);
}

/// 共享罐；没 init 过（不该发生）时返回 None。
pub fn jar(cx: &App) -> Option<SharedJar> {
    cx.try_global::<CookieJarHandle>().map(|h| h.jar.clone())
}

/// 当前环境对应的作用域键。
pub fn active_scope(cx: &App) -> String {
    scope_for_env(variables::variables(cx).active_environment)
}

/// Cookie scope key of an environment (`None` is the global scope).
pub fn scope_for_env(env_id: Option<Ulid>) -> String {
    env_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| GLOBAL_SCOPE.to_string())
}

/// 跟随当前环境；环境被删了就把它的 cookie 一并清掉。
fn sync_scope(cx: &mut App) {
    let Some(jar) = jar(cx) else {
        return;
    };
    jar.set_scope(&active_scope(cx));
    // 变量表没装（测试）或读不出来时它是空表，按它清理会误删所有环境的 cookie
    if cx.has_global::<VariablesHandle>() && variables::persists(cx) {
        let envs: Vec<String> = variables::variables(cx)
            .environments
            .iter()
            .map(|e| e.id.to_string())
            .collect();
        jar.retain_scopes(|scope| scope == GLOBAL_SCOPE || envs.iter().any(|e| e == scope));
    }
    persist_if_changed(cx);
}

/// 罐有变化就落盘一次（经 Store 写入线程合并）。
pub fn persist_if_changed(cx: &mut App) {
    let Some(handle) = cx.try_global::<CookieJarHandle>() else {
        return;
    };
    let revision = handle.jar.revision();
    if revision == handle.saved_revision {
        return;
    }
    if handle.persist
        && let Some(store) = store(cx)
    {
        store.write_cookies(handle.jar.snapshot());
    }
    cx.global_mut::<CookieJarHandle>().saved_revision = revision;
}
