// Windows 的 release 构建不要附带控制台窗口（debug 构建保留，方便看 tracing 输出）
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod accessibility;
mod assets;
/// 品牌标识：应用名、作者、仓库地址、协议。
///
/// 这些字符串会出现在标题栏、侧栏 tooltip、「关于」页与 Windows 的 exe 版本资源里，
/// 集中在一处才不会改一个漏三个。GitHub API 的参数（owner / repo）留在
/// [`crate::state::update`]，那是更新器的配置而不是展示文案。
mod brand;
mod bridge;
#[cfg(test)]
mod guardrails_tests;
mod header_presets;
mod i18n;
#[cfg(target_os = "macos")]
mod macos_menu;
mod mem;
mod script_snippets;
mod shortcuts;
mod state;
mod templates;
mod theme;
mod ui;
mod window_bounds;

// UI localization: crates/getcat-app/locales/<locale>.yml; falls back to English when a key is missing
rust_i18n::i18n!("locales", fallback = "en");

use std::ffi::OsString;
use std::process::ExitCode;

use getcat_core::mcp_server::{McpCliAction, parse_mcp_cli_args, run_stdio_blocking};
use getcat_core::store::{Layout, Loaded, load_all};
use gpui_kit::component::TitleBar;
use gpui_kit::*;

use crate::assets::AppAssets;
use crate::state::settings;
use crate::state::store::{flush_on_exit, install};
use crate::state::update;
use crate::state::workspace::Workspace;

actions!(
    getcat,
    [
        SendRequest,
        NewTab,
        CloseTab,
        ToggleSidebar,
        SaveRequest,
        DuplicateTab,
        DiagnoseActiveTab,
        FindInResponse,
        CopyResponse,
        ToggleResponseWrap,
        ToggleResponsePretty,
        OpenSettings,
        OpenGlobalHeaders,
        OpenEnvironments,
        OpenImportCurl,
        OpenTemplates,
        OpenCommandPalette,
        OpenHistory,
        OpenClearHistory,
        #[cfg(target_os = "macos")]
        Quit,
        #[cfg(target_os = "macos")]
        CloseWindow,
        #[cfg(target_os = "macos")]
        OpenAbout,
        #[cfg(target_os = "macos")]
        CheckForUpdates,
        #[cfg(target_os = "macos")]
        Hide,
        #[cfg(target_os = "macos")]
        HideOthers,
        #[cfg(target_os = "macos")]
        ShowAll,
        #[cfg(target_os = "macos")]
        Minimize,
        #[cfg(target_os = "macos")]
        Zoom,
        #[cfg(target_os = "macos")]
        ToggleFullScreen,
        #[cfg(target_os = "macos")]
        OpenDocs,
        #[cfg(target_os = "macos")]
        OpenReleaseNotes,
        #[cfg(target_os = "macos")]
        ReportIssue
    ]
);

/// X11 的窗口图标：解码内嵌 logo。解码失败（不该发生，资源是编译期嵌入的）就没图标，不影响启动。
#[cfg(target_os = "linux")]
fn linux_window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    match image::load_from_memory(crate::assets::LOGO_PNG) {
        Ok(img) => Some(std::sync::Arc::new(img.into_rgba8())),
        Err(e) => {
            tracing::warn!("窗口图标解码失败: {e}");
            None
        }
    }
}

/// Dispatches `getcat mcp [OPTIONS]` in headless stdio mode before initializing GPUI or logging.
///
/// Returns `Some(exit_code)` when the `mcp` subcommand was invoked so the desktop binary can act
/// directly as a local MCP server without opening a window, bouncing the macOS Dock icon, or
/// emitting log lines onto JSON-RPC stdout. Returns `None` for normal GUI launches (including
/// macOS LaunchServices `-psn_*` arguments).
fn maybe_run_headless_mcp<I>(args: I) -> Option<ExitCode>
where
    I: IntoIterator<Item = OsString>,
{
    let mut iter = args.into_iter();
    let _program = iter.next();
    let first = iter.next()?;
    if first != "mcp" {
        return None;
    }

    match parse_mcp_cli_args("getcat", iter) {
        Ok(McpCliAction::Help(text)) => {
            print!("{text}");
            Some(ExitCode::SUCCESS)
        }
        Ok(McpCliAction::Version(text)) => {
            println!("{text}");
            Some(ExitCode::SUCCESS)
        }
        Ok(McpCliAction::Run(config)) => match run_stdio_blocking(config) {
            Ok(()) => Some(ExitCode::SUCCESS),
            Err(msg) => {
                eprintln!("error: {msg}");
                Some(ExitCode::from(2))
            }
        },
        Err(msg) => {
            eprintln!("error: {msg}");
            Some(ExitCode::from(2))
        }
    }
}

fn main() -> ExitCode {
    if let Some(code) = maybe_run_headless_mcp(std::env::args_os()) {
        return code;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let app = gpui_kit::platform::application().with_assets(AppAssets);
    // macOS 关掉最后一个窗口进程照常活着（gpui 默认 QuitMode::Explicit）；之后点 Dock 图标
    // 由系统回调到这里，重新开一个主窗口。其它平台关完窗口就退出，不会走到这条路
    app.on_reopen(reopen_main_window);
    app.run(|cx| {
        i18n::init();
        theme::pre_init(cx);
        gpui_kit::init(cx);
        cx.set_app_identity(brand::APP_ID, brand::APP_NAME);
        shortcuts::init(cx);
        theme::install(cx);
        accessibility::init(cx);
        bridge::init_runtime(cx);

        // 上次崩溃 / 被 kill 时来不及清理的落盘目录：后台清扫 24 h 以上的 getcat-<pid>（不碰本进程的）；
        // 顺便清掉上次更新留下的安装包与旧可执行文件
        cx.background_spawn(async {
            let removed = getcat_core::body::spill::sweep_stale_session_dirs(
                getcat_core::body::spill::STALE_SESSION_AGE,
            );
            if removed > 0 {
                tracing::info!(removed, "stale spill directories removed");
            }
            update::cleanup_leftovers();
        })
        .detach();

        // 落盘响应的临时目录随进程退出一起清理（守卫已逐个删除，这里兜底异常路径）
        cx.on_app_quit(|_cx| async {
            getcat_core::body::spill::cleanup_session_dir();
        })
        .detach();

        #[cfg(target_os = "macos")]
        {
            register_macos_menu_actions(cx);
            macos_menu::install(cx);
        }

        // 退出前把当前主窗口的草稿落盘。只注册这一次、只认 MainWindow 里登记的那个工作区：
        // 若每次开窗各注册一个并强持有 Workspace，关掉再重开后，旧窗口的钩子会在退出时
        // 把过期草稿再写一遍，盖掉新窗口里的改动。
        // `flush_on_exit` 必须留在闭包的**同步**部分：gpui 的 SHUTDOWN_TIMEOUT 只有
        // 200 ms，而写入器 flush 最多等 2 s——只有在返回 future 之前执行完，
        // 退出前的最后一次落盘才来得及。
        cx.on_app_quit(|cx| {
            if let Some(workspace) = current_workspace(cx) {
                flush_on_exit(&workspace, cx);
            }
            async {}
        })
        .detach();

        // 首个窗口还在读盘时就点了 Dock：别让 reopen 再开一个
        cx.set_global(MainWindow {
            opening: true,
            ..Default::default()
        });
        cx.spawn(async move |cx| {
            // 启动读取在后台线程完成（spec §9.4）；数据目录不可写时仍以只读方式恢复已有数据，只显示横幅
            let (directory, workspaces_handle, opened, mut loaded, app_settings) = cx
                .background_spawn(async move { state::data_directory::open_with_workspaces() })
                .await;
            let loaded = cx.update(|cx| {
                cx.set_global(directory);
                if let Some(ws_handle) = workspaces_handle {
                    cx.set_global(ws_handle);
                }
                install(cx, opened);
                // Apply UI preferences (editor font, UI locale) before the first frame; defer
                // HTTP client / client-cert initialization until after the window opens and
                // variables are loaded.
                settings::install_without_client(
                    cx,
                    app_settings.or_else(|| loaded.settings.take()),
                );
                // 变量在开窗前装好：首帧的环境切换器与第一次发送都要读它
                // variables.json 在但读不出来（例如权限问题）时只改内存，免得覆盖用户的环境与 secret
                let persist = state::store::store(cx).is_none_or(|store| {
                    state::variables::should_persist(
                        &store.layout().variables_path(),
                        &loaded.errors,
                    )
                });
                state::variables::install(cx, loaded.variables.take(), persist);
                // 文件夹树同理；装好后把旧版分类迁移成文件夹（幂等，见 collections::migrate_loaded）
                let persist_tree = state::store::store(cx).is_none_or(|store| {
                    state::variables::should_persist(
                        &store.layout().collections_path(),
                        &loaded.errors,
                    )
                });
                state::collections::install(cx, loaded.collections.take(), persist_tree);
                state::collections::migrate_loaded(cx, &mut loaded);
                // Cookie 罐在 bridge::init 时已挂到 client 上，这里灌入落盘内容；
                // 放在变量之后：作用域跟随的是当前环境
                let persist_cookies = state::store::store(cx).is_none_or(|store| {
                    state::variables::should_persist(&store.layout().cookies_path(), &loaded.errors)
                });
                state::cookies::load(cx, loaded.cookies.take(), persist_cookies);
                let persist_tokens = state::store::store(cx).is_none_or(|store| {
                    state::variables::should_persist(
                        &store.layout().oauth_tokens_path(),
                        &loaded.errors,
                    )
                });
                state::oauth::load(cx, loaded.oauth_tokens.take(), persist_tokens);
                // 更新器在开窗前安装：Workspace 构造时要订阅它
                update::install(cx);
                #[cfg(target_os = "linux")]
                state::desktop_entry::init(cx);
                loaded
            });
            let opened_window = open_main_window(loaded, cx).await;
            cx.update(|cx| cx.global_mut::<MainWindow>().opening = false);
            // AsyncApp::update 在本版本直接返回闭包结果（不再包一层 Result）
            match opened_window {
                Ok(_) => cx.update(|cx| {
                    cx.activate(true);
                    settings::install_client(cx);
                    // 启动后延迟几秒检查一次新版本（设置可关；开发构建默认不查）
                    update::schedule_launch_check(cx);
                }),
                // 开窗失败没有任何可交互的界面，只记日志会留下一个无窗僵尸进程：显式退出
                Err(e) => {
                    tracing::error!("failed to open window: {e}");
                    cx.update(|cx| cx.quit());
                }
            }
        })
        .detach();
    });

    ExitCode::SUCCESS
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingMainWindowAction {
    OpenSettings(ui::settings_dialog::SettingsPage),
    CheckForUpdates,
    NewTab,
}

/// 主窗口登记处（全局）。macOS 上窗口可以关掉再从 Dock 重开，所以退出钩子与重开逻辑
/// 都要知道「现在开着的是哪个工作区」，而不是捕获某一次开窗时的实体。
#[derive(Default)]
struct MainWindow {
    /// 当前主窗口的工作区；关窗时清空（关窗那一刻已经落过盘，退出时不该再写旧窗口的草稿）
    workspace: Option<WeakEntity<Workspace>>,
    /// Currently registered main window ID, used to distinguish main window close from auxiliary windows.
    window_id: Option<WindowId>,
    /// 正在后台读盘、窗口还没开出来：这期间再点 Dock 不重复开窗
    opening: bool,
    #[cfg(target_os = "macos")]
    pending_action: Option<PendingMainWindowAction>,
}

impl Global for MainWindow {}

fn current_workspace(cx: &App) -> Option<Entity<Workspace>> {
    cx.try_global::<MainWindow>()?.workspace.as_ref()?.upgrade()
}

#[cfg(target_os = "macos")]
fn run_pending_main_window_action(
    action: PendingMainWindowAction,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    match action {
        PendingMainWindowAction::OpenSettings(page) => {
            ui::settings_dialog::open_settings_page(workspace.clone(), page, window, cx);
        }
        PendingMainWindowAction::CheckForUpdates => {
            update::check(cx);
            ui::settings_dialog::open_settings_page(
                workspace.clone(),
                ui::settings_dialog::SettingsPage::Updates,
                window,
                cx,
            );
        }
        PendingMainWindowAction::NewTab => {
            workspace.update(cx, |ws, cx| ws.new_tab(window, cx));
        }
    }
}

#[cfg(target_os = "macos")]
fn register_macos_menu_actions(cx: &mut App) {
    cx.on_action(|_: &Quit, cx: &mut App| cx.quit());
    cx.on_action(|_: &Hide, cx: &mut App| cx.hide());
    cx.on_action(|_: &HideOthers, cx: &mut App| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx: &mut App| cx.unhide_other_apps());
    cx.on_action(|_: &OpenAbout, cx: &mut App| {
        ensure_main_window_then(
            cx,
            PendingMainWindowAction::OpenSettings(ui::settings_dialog::SettingsPage::About),
        );
    });
    cx.on_action(|_: &CheckForUpdates, cx: &mut App| {
        ensure_main_window_then(cx, PendingMainWindowAction::CheckForUpdates);
    });
    cx.on_action(|_: &OpenSettings, cx: &mut App| {
        ensure_main_window_then(
            cx,
            PendingMainWindowAction::OpenSettings(ui::settings_dialog::SettingsPage::General),
        );
    });
    cx.on_action(|_: &NewTab, cx: &mut App| {
        ensure_main_window_then(cx, PendingMainWindowAction::NewTab);
    });
    cx.on_action(|_: &OpenDocs, cx: &mut App| cx.open_url(&i18n::docs_url("", cx)));
    cx.on_action(|_: &OpenReleaseNotes, cx: &mut App| {
        cx.open_url(&update::release_page_url(cx));
    });
    cx.on_action(|_: &ReportIssue, cx: &mut App| {
        cx.open_url(&format!("{}/issues", brand::REPO_URL));
    });
}

#[cfg(target_os = "macos")]
fn ensure_main_window_then(cx: &mut App, action: PendingMainWindowAction) {
    let main_window_id = cx.try_global::<MainWindow>().and_then(|m| m.window_id);
    if let Some(window_id) = main_window_id
        && let Some(workspace) = current_workspace(cx)
        && let Some(handle) = cx
            .windows()
            .into_iter()
            .find(|w| w.window_id() == window_id)
    {
        // Defer until the current window update (e.g. menu dispatch_action_on_node) returns the
        // window to `App::windows`; updating re-entrantly would otherwise fail with "window not found".
        cx.defer(move |cx| {
            if let Err(err) = handle.update(cx, |_, window, cx| {
                window.activate_window();
                run_pending_main_window_action(action, &workspace, window, cx);
            }) {
                tracing::warn!("failed to run menu action on main window: {err:#}");
            }
            cx.activate(true);
        });
        return;
    }
    cx.default_global::<MainWindow>().pending_action = Some(action);
    reopen_main_window(cx);
}

/// 客户端自绘标题栏（spec §7.2）：TitleBar::window_options() 提供透明 titlebar、红绿灯位置与
/// app_owns_titlebar_drag；Linux 额外申请客户端装饰（与 gpui-component story 同款），
/// 得不到时 gpui 回退到服务端装饰、TitleBar 自动不画控制按钮。
fn window_options(cx: &App) -> WindowOptions {
    // Size from the primary display's work area so the title bar never opens off-screen
    // on small displays (see window_bounds.rs). Without display info (headless / early
    // Wayland) fall back to gpui's centering.
    let initial = cx
        .primary_display()
        .map(|display| window_bounds::initial_window(display.visible_bounds()));
    WindowOptions {
        window_bounds: Some(
            initial
                .map(|w| w.bounds)
                .unwrap_or_else(|| WindowBounds::centered(None, window_bounds::PREFERRED_SIZE, cx)),
        ),
        window_min_size: Some(initial.map_or(window_bounds::MIN_SIZE, |w| w.min_size)),
        #[cfg(target_os = "linux")]
        window_background: WindowBackgroundAppearance::Transparent,
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        // Linux 桌面靠 app_id 把窗口和 .desktop 对上（Wayland 的图标只能来自那里，见
        // state/desktop_entry.rs）；X11 没有这条路，图标由 _NET_WM_ICON 直接给
        #[cfg(target_os = "linux")]
        app_id: Some(crate::brand::APP_ID.to_string()),
        #[cfg(target_os = "linux")]
        icon: linux_window_icon(),
        ..TitleBar::window_options()
    }
}

/// 开主窗口：恢复工作区、登记到 [`MainWindow`]、关窗前落盘。启动与 Dock 重开共用。
async fn open_main_window(loaded: Loaded, cx: &mut AsyncApp) -> anyhow::Result<AnyWindowHandle> {
    let task = cx.update(|cx| {
        let options = window_options(cx);
        // gpui_kit::open_window 替我们把内容包进窗口根 Root（Dialog / Sheet / 通知层由它托管）
        gpui_kit::open_window(options, cx, move |window, cx| {
            // TitlebarOptions.title 为 None（标题由 TitleBar 自绘）；OS 层的窗口标题给 Dock / 任务栏 / 屏幕阅读器
            window.set_window_title(crate::brand::APP_NAME);
            let workspace = cx.new(|cx| Workspace::restore(loaded, window, cx));
            state::workspaces::start_external_watcher(workspace.clone(), window, cx);
            // 关窗先把每个 Tab 的草稿快照投递出去，再等待写入线程清空队列（≤ 2 s）；
            // 之后注销登记，Dock 重开时从磁盘恢复出来的就是刚落盘的这份
            window.on_window_should_close(cx, {
                let workspace = workspace.clone();
                move |window, cx| {
                    prepare_window_close_for(window.window_handle().window_id(), &workspace, cx);
                    true
                }
            });
            workspace
        })
    });
    let (window, workspace) = task.await?;
    cx.update(|cx| {
        let main = cx.default_global::<MainWindow>();
        main.workspace = Some(workspace.downgrade());
        main.window_id = Some(window.window_id());
        #[cfg(target_os = "macos")]
        if let Some(action) = main.pending_action.take() {
            let _ = window.update(cx, |_, window, cx| {
                run_pending_main_window_action(action, &workspace, window, cx);
            });
        }
    });
    Ok(window)
}

/// Flushes drafts and clears the main-window registry only when `closing_id` is the registered
/// main window, so auxiliary windows never wipe live workspace state.
fn prepare_window_close_for(closing_id: WindowId, workspace: &Entity<Workspace>, cx: &mut App) {
    let is_main = cx
        .try_global::<MainWindow>()
        .is_some_and(|main| main.window_id == Some(closing_id));
    if !is_main {
        return;
    }
    flush_on_exit(workspace, cx);
    let main = cx.default_global::<MainWindow>();
    main.workspace = None;
    main.window_id = None;
}

/// Closes `window` programmatically and flushes/unregisters if it is the registered main window.
/// Programmatic `remove_window()` bypasses `on_window_should_close`.
#[cfg(target_os = "macos")]
pub(crate) fn close_window_if_main(window: &mut Window, cx: &mut App) {
    let closing_id = window.window_handle().window_id();
    if let Some(workspace) = current_workspace(cx) {
        prepare_window_close_for(closing_id, &workspace, cx);
    }
    window.remove_window();
}

/// Dock 图标被点击且没有可见窗口时（macOS `applicationShouldHandleReopen`）。
fn reopen_main_window(cx: &mut App) {
    // 窗口还在（例如最小化了）：拉回前台即可，不开第二个
    if let Some(window) = cx.windows().into_iter().next() {
        window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
        return;
    }
    let main = cx.default_global::<MainWindow>();
    if main.opening {
        return;
    }
    main.opening = true;
    // 与冷启动一样从磁盘恢复：关窗时草稿与布局已经落盘，重开的效果等同于退出后再启动
    cx.spawn(async move |cx| {
        let layout = cx.update(|cx| {
            state::workspaces::active_layout(cx).or_else(|| {
                state::data_directory::state(cx)
                    .and_then(|state| state.active.clone())
                    .map(Layout::new)
            })
        });
        let loaded = cx
            .background_spawn(
                async move { layout.map(|layout| load_all(&layout)).unwrap_or_default() },
            )
            .await;
        let loaded = cx.update(|cx| {
            // 关窗前未落盘的迁移写入可能让重读到的请求仍带旧分类：再按已安装的树迁移一次（幂等）
            let mut loaded = loaded;
            state::collections::migrate_loaded(cx, &mut loaded);
            loaded
        });
        let opened = open_main_window(loaded, cx).await;
        cx.update(|cx| {
            cx.global_mut::<MainWindow>().opening = false;
            match opened {
                Ok(_) => cx.activate(true),
                Err(e) => tracing::error!("failed to reopen window: {e}"),
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{
        MainWindow, Workspace, bridge, current_workspace, i18n, maybe_run_headless_mcp,
        prepare_window_close_for, theme,
    };
    use gpui_kit::{AppContext as _, TestAppContext};
    use std::ffi::OsString;
    use std::process::ExitCode;

    #[test]
    fn maybe_run_headless_mcp_only_intercepts_mcp_subcommand() {
        let to_os =
            |items: &[&str]| -> Vec<OsString> { items.iter().map(OsString::from).collect() };

        assert!(maybe_run_headless_mcp(to_os(&["getcat"])).is_none());
        assert!(maybe_run_headless_mcp(to_os(&["getcat", "-psn_0_12345"])).is_none());
        assert_eq!(
            maybe_run_headless_mcp(to_os(&["getcat", "mcp", "--help"])),
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            maybe_run_headless_mcp(to_os(&["getcat", "mcp", "--version"])),
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            maybe_run_headless_mcp(to_os(&["getcat", "mcp", "--invalid-flag"])),
            Some(ExitCode::from(2))
        );
    }

    #[gpui_kit::test]
    fn prepare_window_close_ignores_auxiliary_windows(cx: &mut TestAppContext) {
        cx.update(|cx| {
            i18n::init();
            gpui_kit::init(cx);
            theme::install(cx);
            bridge::init(cx);
        });
        let win1 = cx.add_empty_window();
        let ws = win1.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
        let main_id = win1.update(|window, _| window.window_handle().window_id());
        let win2 = cx.add_empty_window();
        let aux_id = win2.update(|window, _| window.window_handle().window_id());
        assert_ne!(main_id, aux_id);

        cx.update(|cx| {
            cx.set_global(MainWindow {
                workspace: Some(ws.downgrade()),
                window_id: Some(main_id),
                ..Default::default()
            });
            prepare_window_close_for(aux_id, &ws, cx);
            assert!(current_workspace(cx).is_some());
            assert_eq!(cx.global::<MainWindow>().window_id, Some(main_id));

            prepare_window_close_for(main_id, &ws, cx);
            assert!(current_workspace(cx).is_none());
            assert_eq!(cx.global::<MainWindow>().window_id, None);
        });
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn macos_menu_about_and_check_updates_open_settings_when_window_is_active(
        cx: &mut TestAppContext,
    ) {
        use super::{CheckForUpdates, OpenAbout, register_macos_menu_actions, ui};
        use gpui_kit::Entity;
        use gpui_kit::component::{Root, WindowExt as _};
        use std::cell::RefCell;
        use std::rc::Rc;

        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            i18n::init();
            gpui_kit::init(cx);
            theme::install(cx);
            bridge::init(cx);
            register_macos_menu_actions(cx);
        });

        let ws_slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
        let ws_slot_clone = ws_slot.clone();
        let (_, vcx) = cx.add_window_view(|window, cx| {
            let ws = cx.new(|cx| Workspace::new(window, cx));
            *ws_slot_clone.borrow_mut() = Some(ws.clone());
            Root::new(ws, window, cx)
        });
        let ws = ws_slot.borrow_mut().take().unwrap();
        vcx.update(|window, cx| {
            window.activate_window();
            cx.set_global(MainWindow {
                workspace: Some(ws.downgrade()),
                window_id: Some(window.window_handle().window_id()),
                ..Default::default()
            });
        });

        // Dispatch through `App::dispatch_action` just like macOS `on_app_menu_action`
        // (with no window currently leased on the stack).
        TestAppContext::update(vcx, |cx| cx.dispatch_action(&OpenAbout));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(window.has_active_dialog(cx), "About dialog must open");
            assert_eq!(
                ui::settings_dialog::active_settings_page(cx),
                Some(ui::settings_dialog::SettingsPage::About)
            );
        });

        TestAppContext::update(vcx, |cx| cx.dispatch_action(&CheckForUpdates));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(window.has_active_dialog(cx));
            assert_eq!(
                ui::settings_dialog::active_settings_page(cx),
                Some(ui::settings_dialog::SettingsPage::Updates)
            );
        });
    }
}
