//! tokio ⇄ gpui 桥接。
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use getcat_core::client_cert::ClientSet;
use getcat_core::cookies::SharedJar;
use getcat_core::http::{self, BodyStore, HttpRequest, HttpResponse, RequestError, StreamEvent};
use getcat_core::model::{RenderMode, RequestOptions, RequestSettings, Ulid, VariableSets};
use getcat_core::save_name;
use getcat_core::store::{copy_atomic_user, write_atomic_user};
use getcat_core::vars;
use gpui_kit::{App, Global, Task};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::state::{cookies, oauth, variables};

/// 全局共享的 reqwest Client 组；发送流程按 Tab 选的 HTTP 版本从这里取用。
///
/// The second field serves tabs that pin an environment other than the workspace's active one:
/// their client sets carry a cookie jar handle fixed to that environment's scope.
pub struct HttpClient(pub ClientSet, ScopedClients);
impl Global for HttpClient {}

struct ScopedClients {
    settings: RequestSettings,
    /// Client sets by cookie scope key. Dropped wholesale with the global on every rebuild.
    cache: Mutex<HashMap<String, ClientSet>>,
}

/// Initializes the tokio bridge, shared cookie jar, and OAuth token cache without eagerly
/// building an HTTP client set (callers like `main` build the real client set once in
/// `settings::install`).
pub fn init_runtime(cx: &mut App) {
    gpui_tokio::init(cx);
    // 罐要先于 client：client 构建时挂上的就是这一个共享罐
    cookies::init(cx);
    oauth::init(cx);
}

#[cfg(test)]
pub fn init(cx: &mut App) {
    init_runtime(cx);
    rebuild_client(cx, &RequestSettings::default());
}

/// 按请求设置重建全局 client（设置改动后调用）。正在进行的请求继续用旧 client 直到结束。
/// 代理与 DNS 地址里的 `{{var}}` 按全局变量 + 当前环境展开（client 级设置，不看文件夹）。
pub fn rebuild_client(cx: &mut App, settings: &RequestSettings) {
    if cx
        .try_global::<HttpClient>()
        .is_some_and(|c| c.1.settings == *settings && !network_uses_variables(settings))
    {
        return;
    }
    let jar = cookies::jar(cx);
    let clients = build_clients(settings, variables::variables(cx), jar.as_ref());
    cx.set_global(HttpClient(
        clients,
        ScopedClients {
            settings: settings.clone(),
            cache: Mutex::new(HashMap::new()),
        },
    ));
}

/// Clears the in-memory custom DNS cache across the active global and environment-scoped clients.
pub fn clear_dns_cache(cx: &App) {
    let Some(global) = cx.try_global::<HttpClient>() else {
        return;
    };
    global.0.clear_dns_cache();
    let cache = global.1.cache.lock().unwrap_or_else(|e| e.into_inner());
    for set in cache.values() {
        set.clear_dns_cache();
    }
}

/// The client set a request pinned to `env_id` must use.
///
/// The workspace's active environment uses the shared set (whose jar follows the active scope);
/// any other environment, including "none", gets a set whose jar handle is fixed to that
/// environment's cookie scope, so concurrent tabs never mix cookies.
pub fn client_set_for_env(cx: &App, env_id: Option<Ulid>) -> ClientSet {
    let global = cx.global::<HttpClient>();
    let sets = variables::variables(cx);
    if env_id == sets.active_environment {
        return global.0.clone();
    }
    let scope = cookies::scope_for_env(env_id);
    let build = || {
        let jar = cookies::jar(cx).map(|jar| jar.pinned(&scope));
        let mut sets = sets.clone();
        sets.active_environment = env_id;
        build_clients(&global.1.settings, &sets, jar.as_ref())
    };
    // A proxy or DNS server that references variables depends on the environment's values, which
    // can change without a rebuild: build fresh instead of caching.
    if network_uses_variables(&global.1.settings) {
        return build();
    }
    let mut cache = global.1.cache.lock().unwrap_or_else(|e| e.into_inner());
    cache.entry(scope.clone()).or_insert_with(build).clone()
}

/// 按请求设置与给定变量表（展开代理里的 `{{var}}`）建一组 client，挂上 `jar`。
/// 集合运行器用它建一组挂着自己罐的 client（作用域固定在开始运行时的环境）。
pub fn build_clients(
    settings: &RequestSettings,
    sets: &VariableSets,
    jar: Option<&SharedJar>,
) -> ClientSet {
    let mut settings = settings.clone();
    if network_uses_variables(&settings) {
        let ctx = sets.context(&[]);
        let mut resolver = vars::Resolver::new(&ctx);
        resolver.resolve_in(&mut settings.proxy.url);
        resolver.resolve_in(&mut settings.proxy.no_proxy);
        for srv in &mut settings.dns.servers {
            resolver.resolve_in(&mut srv.address);
            resolver.resolve_in(&mut srv.bootstrap_ip);
        }
    }
    http::build_client_set(&settings, jar)
}

/// 当前生效的代理设置（`{{var}}` 已按全局变量 + 当前环境展开，与建 client 时一致）。
pub fn resolved_proxy(cx: &App) -> getcat_core::model::ProxySettings {
    let mut proxy = crate::state::settings::current(cx).request.proxy.clone();
    if proxy.url.contains("{{") || proxy.no_proxy.contains("{{") {
        let ctx = variables::variables(cx).context(&[]);
        let mut resolver = vars::Resolver::new(&ctx);
        resolver.resolve_in(&mut proxy.url);
        resolver.resolve_in(&mut proxy.no_proxy);
    }
    proxy
}

/// 代理或自定义 DNS 设置是否引用了变量：是的话变量一变就得重建 client。
pub fn proxy_uses_variables(settings: &RequestSettings) -> bool {
    network_uses_variables(settings)
}

fn network_uses_variables(settings: &RequestSettings) -> bool {
    settings.proxy.url.contains("{{")
        || settings.proxy.no_proxy.contains("{{")
        || settings.dns.uses_variables()
}

/// Runs an HTTP request on the tokio runtime for a request pinned to `env_id` (see
/// [`client_set_for_env`]). Dropping the returned GPUI task aborts the underlying tokio task.
pub fn send_with_env(
    cx: &App,
    req: HttpRequest,
    options: RequestOptions,
    env_id: Option<Ulid>,
    progress: Option<mpsc::Sender<StreamEvent>>,
) -> Task<anyhow::Result<Result<HttpResponse, RequestError>>> {
    send_since_with_env(
        cx,
        req,
        options,
        env_id,
        progress,
        std::time::Instant::now(),
    )
}

/// Same as [`send_with_env`], with the timeline starting at `origin` (before pre-ops).
pub fn send_since_with_env(
    cx: &App,
    mut req: HttpRequest,
    options: RequestOptions,
    env_id: Option<Ulid>,
    progress: Option<mpsc::Sender<StreamEvent>>,
    origin: std::time::Instant,
) -> Task<anyhow::Result<Result<HttpResponse, RequestError>>> {
    // OAuth 2.0 令牌用全局缓存：取到 / 刷新的令牌留给后续请求
    req.tokens = oauth::tokens(cx);
    // Expand variables in per-request custom DNS server addresses using the target environment.
    let mut resolved_options = options;
    if resolved_options.dns.uses_variables() {
        let mut sets = variables::variables(cx).clone();
        sets.active_environment = env_id;
        let ctx = sets.context(&[]);
        let mut resolver = vars::Resolver::new(&ctx);
        if let getcat_core::model::RequestDnsOverride::Custom { servers, .. } =
            &mut resolved_options.dns
        {
            for srv in servers {
                resolver.resolve_in(&mut srv.address);
                resolver.resolve_in(&mut srv.bootstrap_ip);
            }
        }
    }
    // 按主机挑带客户端证书的 client；匹配到的证书读不出来时直接报错，不会不带证书发出
    let set = client_set_for_env(cx, env_id);
    let client = match set.select(&req.url) {
        Ok(clients) => clients.get(resolved_options.client_key()),
        Err(err) => return Task::ready(Ok(Err(err))),
    };
    let progress_interval = match crate::state::settings::current(cx).render_mode {
        RenderMode::Default => http::PROGRESS_INTERVAL,
        RenderMode::Quality => http::PROGRESS_INTERVAL_QUALITY,
    };
    Tokio::spawn_result(cx, async move {
        Ok(
            http::execute_since_with_interval(&client, req, progress, origin, progress_interval)
                .await,
        )
    })
}

/// 在 tokio 的阻塞线程池上把响应体**原子**写到最终路径：Memory 走 `write_atomic_user`，
/// Spilled 走 `copy_atomic_user`（同目录临时文件 → fsync → rename）。中途失败不会留下半个目标文件；
/// drop 返回的 Task 只是不再等待结果（阻塞任务本身无法打断），目标路径仍然要么完整要么不变。
/// 用 `*_user` 变体：用户显式选择的"另存为"目标按系统 umask 创建（通常 0644），
/// 不继承数据目录内部文件的 0600（见 Ruling P4-3）。
///
/// The final path is resolved here rather than on the UI thread because it stats the file
/// system: a chosen name without an extension gets `suggested`'s (see
/// `save_name::resolve_save_path`). Returns the path actually written.
pub fn save_body(
    cx: &App,
    body: BodyStore,
    chosen: PathBuf,
    suggested: String,
) -> Task<anyhow::Result<PathBuf>> {
    Tokio::spawn_result(cx, async move {
        let dest = tokio::task::spawn_blocking(move || {
            let dest = save_name::resolve_save_path(chosen, &suggested);
            match &body {
                BodyStore::Memory(bytes) => write_atomic_user(&dest, bytes),
                // `body` 持有 Arc<SpillFile>，拷贝期间临时文件不会被删除
                BodyStore::Spilled { file, .. } => copy_atomic_user(file.path(), &dest),
            }
            .map(|()| dest)
        })
        .await??;
        Ok(dest)
    })
}
