//! OAuth 2.0 令牌缓存（全局）：一个 [`TokenStore`] 交给每次发送使用，`oauth_tokens.json` 落盘。
//!
//! 与 Cookie 罐同款：令牌在 tokio 线程上被取用 / 刷新，主线程在请求完成、用户手动获取 /
//! 清除令牌时比对修订号，有变化才交给 Store 写入线程。

use getcat_core::auth::oauth2::{OAuth2Config, StoredToken, TokenFile, TokenStore};
use gpui_kit::{App, Global};

use crate::state::store::store;

pub struct TokenStoreHandle {
    tokens: TokenStore,
    saved_revision: u64,
    persist: bool,
}

impl Global for TokenStoreHandle {}

/// 装一个空缓存；可重复调用。
pub fn init(cx: &mut App) {
    if cx.has_global::<TokenStoreHandle>() {
        return;
    }
    let tokens = TokenStore::default();
    cx.set_global(TokenStoreHandle {
        saved_revision: tokens.revision(),
        tokens,
        persist: true,
    });
}

/// 启动读取完成后灌入落盘内容。
pub fn load(cx: &mut App, file: Option<TokenFile>, persist: bool) {
    init(cx);
    let handle = cx.global_mut::<TokenStoreHandle>();
    handle.tokens.load(file.unwrap_or_default());
    handle.saved_revision = handle.tokens.revision();
    handle.persist = persist;
}

pub fn tokens(cx: &App) -> Option<TokenStore> {
    cx.try_global::<TokenStoreHandle>()
        .map(|h| h.tokens.clone())
}

/// 某个配置当前缓存的令牌。
pub fn cached(cx: &App, config: &OAuth2Config) -> Option<StoredToken> {
    tokens(cx)?.get(&config.fingerprint())
}

/// 清掉某个配置的令牌（「清除令牌」按钮）。
pub fn clear(cx: &mut App, config: &OAuth2Config) {
    if let Some(tokens) = tokens(cx) {
        tokens.remove(&config.fingerprint());
    }
    persist_if_changed(cx);
}

pub fn persist_if_changed(cx: &mut App) {
    let Some(handle) = cx.try_global::<TokenStoreHandle>() else {
        return;
    };
    let revision = handle.tokens.revision();
    if revision == handle.saved_revision {
        return;
    }
    if handle.persist
        && let Some(store) = store(cx)
    {
        store.write_oauth_tokens(handle.tokens.snapshot());
    }
    cx.global_mut::<TokenStoreHandle>().saved_revision = revision;
}
