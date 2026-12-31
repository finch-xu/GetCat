//! gpui TestAppContext 测试：Tab 增删激活、发送状态流转、取消与 generation 丢弃、实时耗时。
//!
//! 约定：凡会触发真实 tokio 任务（发请求、写文件）的测试，开头必须 `cx.executor().allow_parking()`，
//! 否则 gpui 测试调度器会因为 tokio 线程唤醒任务而判定"测试不确定"并 panic。
//! gpui 测试时钟是虚拟的：只有 `advance_clock` 会推进，`wait_until` 每轮推进 10 ms 让计时器也能触发。

use std::{
    cell::{Cell, RefCell},
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use getcat_core::body::spill::SpillFile;
use getcat_core::body::tier::{EDITOR_MAX_LINES, ViewTier};
use getcat_core::codegen::{CodeTarget, PLACEHOLDER_URL};
use getcat_core::folders::{Folder, FolderConfig};
use getcat_core::http::{BodyStore, RequestError};
use getcat_core::model::{
    AppSettings, AssertOp, AuthConfig, BodyKind, Environment, FormField, FormValue,
    HttpVersionPref, KeyValue, Method, PostOp, PostOpKind, PreOp, PreOpKind, RawFormat,
    RequestDraft, RequestKind, ResponseMeta, ResponseSource, SavedRequest, SplitDirection,
    TabDraft, TabId, ThemePref, Ulid, VarScope, Variable, WorkspaceState,
};
use getcat_core::ops::{OpFailure, OpOutcome, OpSkip};
use getcat_core::store::{Store, codec::decode};
use getcat_core::tls::{CertWarning, CertificateInfo};
use gpui_kit::base::TextSelection;
use gpui_kit::component::{
    ActiveTheme, IndexPath, Root, Theme, WindowExt,
    input::{InputEvent, InputState},
    select::{SelectEvent, SelectState},
};
use gpui_kit::{
    AppContext, Entity, Focusable, IntoElement, Modifiers, MouseButton, Pixels, Point,
    SharedString, TestAppContext, VisualTestContext, point, px, size,
};
use tempfile::TempDir;

use crate::i18n::Locale;
use crate::state::collections;
use crate::state::folder_tree::TreeRow;
use crate::state::request_tab::{
    BODY_HINT_BYTES, BodyHint, BodyMode, DRAFT_DEBOUNCE, Notice, ProbeState, RequestSection,
    RequestTab, ResponseSection, SseBodyMode,
};
use crate::state::response::{OpsReport, ResponseState, ResponseView};
use crate::state::settings;
use crate::state::store;
use crate::state::update::{self, InstallKind};
use crate::state::variables;
use crate::state::workspace::{
    DeleteFolderMode, FolderError, SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH,
    SidebarSection, ToolSection, Workspace, save_dialog_default_name,
};
use crate::ui::body_view::{code_gutter_width, code_row_height};
use crate::ui::kv_table::{KvPlaceholder, KvTable, RowKind};
use crate::ui::ops_table::{OpsMode, OpsTable, OpsTableEvent, PostRowKind};
use crate::ui::sidebar::SAVED_ROW_HEIGHT;
use crate::ui::tab_strip::{page_count, tabs_per_page};
use crate::ui::variables_sheet::{SheetScope, VariablesSheet};
use getcat_core::model::{LanguagePref, MAX_TAB_ROWS};

pub(crate) fn init(cx: &mut TestAppContext) -> &mut VisualTestContext {
    init_globals(cx);
    cx.add_empty_window()
}

/// 只装全局（组件库、主题、bridge），窗口由调用方决定怎么开。
pub(crate) fn init_globals(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::i18n::init();
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
    });
}

/// 把一个 Tab 装进带 `Root` 的窗口并画一帧：`Root` 挂着窗口级文本选择层，
/// 鼠标拖选 / 复制这类 UI 集成测试要在这样的窗口里跑。返回 Tab 与它所在窗口的上下文。
pub(crate) fn tab_in_root_window(
    cx: &mut TestAppContext,
) -> (Entity<RequestTab>, &mut VisualTestContext) {
    init_globals(cx);
    let slot: Rc<RefCell<Option<Entity<RequestTab>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let tab = cx.new(|cx| RequestTab::new(Ulid::generate(), window, cx));
        *slot_for_root.borrow_mut() = Some(tab.clone());
        Root::new(tab, window, cx)
    });
    let tab = slot
        .borrow_mut()
        .take()
        .expect("tab created inside the root view");
    (tab, cx)
}

/// B 档纯文本响应：20 万零 1 行 `line <i>`。
fn virtual_tier_lines() -> String {
    (0..EDITOR_MAX_LINES + 1)
        .map(|i| format!("line {i}\n"))
        .collect()
}

#[gpui_kit::test]
fn dragging_across_virtual_rows_selects_their_text(cx: &mut TestAppContext) {
    let (tab, cx) = tab_in_root_window(cx);
    let text = virtual_tier_lines();
    install_done_with(
        &tab,
        "text/plain",
        BodyStore::in_memory(text.into_bytes()),
        cx,
    );
    drag_across_first_two_virtual_rows(&tab, cx);
}

fn drag_across_first_two_virtual_rows(tab: &Entity<RequestTab>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let bounds = tab
        .read_with(cx, |t, _| t.lines_selection.bounds())
        .expect("the lines region was painted");
    // 行文本从行号栏之后开始；从第 0 行文字左侧一点按下，拖到第 1 行行尾之外抬起
    let (gutter, row_height) = cx.read(|app| {
        (
            code_gutter_width(EDITOR_MAX_LINES + 1, app),
            code_row_height(app),
        )
    });
    let start = point(
        bounds.left() + gutter - px(2.),
        bounds.top() + row_height / 2.,
    );
    let end = point(
        bounds.left() + gutter + px(300.),
        bounds.top() + row_height * 1.5,
    );
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            TextSelection::selected_text(window, cx),
            "line 0\nline 1",
            "两行被整行选中，复制文本按原文行尾拼接"
        );
    });
}

#[gpui_kit::test]
fn large_editor_text_increases_virtual_response_row_height(cx: &mut TestAppContext) {
    let (tab, cx) = tab_in_root_window(cx);
    cx.update(|_, cx| Theme::update(cx, |theme| theme.mono_font_size = px(24.)));
    install_done_with(
        &tab,
        "text/plain",
        BodyStore::in_memory(virtual_tier_lines().into_bytes()),
        cx,
    );
    draw_tab(&tab, cx);

    cx.read(|app| {
        let list = tab.read(app).body_scroll.0.borrow();
        let layout = list.last_item_size.expect("body list was laid out");
        assert!(layout.contents.height > px(24. * (EDITOR_MAX_LINES + 1) as f32));
    });
    drag_across_first_two_virtual_rows(&tab, cx);
}

#[gpui_kit::test]
fn copy_target_follows_the_response_section(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.read(|app| {
        assert!(
            tab.read(app).copy_target_text().is_none(),
            "没有响应就没东西可复制"
        )
    });

    let body = BodyStore::in_memory(br#"{"a":1}"#.to_vec());
    let mut meta = meta("application/json", body.len());
    meta.headers = vec![
        ("content-type".into(), "application/json".into()),
        ("x-trace".into(), "abc".into()),
    ];
    let view = ResponseView::prepare(meta, &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            // Body：跟随 Pretty / Raw
            assert_eq!(t.copy_target_text().as_deref(), Some("{\n  \"a\": 1\n}"));
            t.set_pretty(false, window, cx);
            assert_eq!(t.copy_target_text().as_deref(), Some(r#"{"a":1}"#));
            // Headers：一行一个 `Name: value`
            t.response_section = ResponseSection::Headers;
            assert_eq!(
                t.copy_target_text().as_deref(),
                Some("content-type: application/json\nx-trace: abc")
            );
            // 证书页没有可复制的文本
            t.response_section = ResponseSection::Advanced;
            assert!(t.copy_target_text().is_none());
        })
    });
}

#[gpui_kit::test]
fn select_all_on_the_lines_region_copies_the_whole_body(cx: &mut TestAppContext) {
    let (tab, cx) = tab_in_root_window(cx);
    let text = virtual_tier_lines();
    install_done_with(
        &tab,
        "text/plain",
        BodyStore::in_memory(text.clone().into_bytes()),
        cx,
    );
    cx.update(|window, cx| {
        let _ = window.draw(cx);
        tab.update(cx, |t, cx| t.select_all_response_lines(window, cx));
        let selected = TextSelection::selected_text(window, cx);
        // 20 万行的全文，断言失败时别把整篇打出来
        assert_eq!(selected.len(), text.len());
        assert!(selected == text, "全选后复制的必须是整份原文");
    });
}

pub(crate) fn new_tab(cx: &mut VisualTestContext) -> Entity<RequestTab> {
    cx.update(|window, cx| cx.new(|cx| RequestTab::new(Ulid::generate(), window, cx)))
}

/// 带独立临时数据目录的基座：写入线程是独立 std 线程、`flush` 会阻塞测试线程，
/// 必须 `allow_parking`；合并窗口取 0，让 `flush` 后立刻能读到文件。
pub(crate) fn init_with_store(cx: &mut TestAppContext) -> (&mut VisualTestContext, Store, TempDir) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with_delay(dir.path().to_path_buf(), Duration::ZERO).unwrap();
    cx.update(|cx| store::install(cx, Ok(store.clone())));
    (init(cx), store, dir)
}

/// 模拟用户在 URL 栏键入：`set_value` 不发 Change 事件，所以再直接驱动一次事件处理器。
pub(crate) fn change_url(tab: &Entity<RequestTab>, url: &str, cx: &mut VisualTestContext) {
    let url = url.to_string();
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let input = t.url.clone();
            input.update(cx, |u, cx| u.set_value(url, window, cx));
            t.on_url_event(&input, &InputEvent::Change, window, cx);
        })
    });
}

pub(crate) fn read_draft(store: &Store, id: TabId) -> Option<TabDraft> {
    let bytes = std::fs::read(store.layout().draft_path(id)).ok()?;
    decode(&bytes).ok()
}

pub(crate) fn read_workspace(store: &Store) -> Option<WorkspaceState> {
    let bytes = std::fs::read(store.layout().workspace_path()).ok()?;
    decode(&bytes).ok()
}

pub(crate) fn read_settings(store: &Store) -> Option<AppSettings> {
    let bytes = std::fs::read(store.layout().settings_path()).ok()?;
    decode(&bytes).ok()
}

pub(crate) fn read_request(store: &Store, id: Ulid) -> Option<SavedRequest> {
    let bytes = std::fs::read(store.layout().request_path(id)).ok()?;
    decode(&bytes).ok()
}

/// requests/ 目录下 .json 文件数。
pub(crate) fn request_files(store: &Store) -> usize {
    std::fs::read_dir(store.layout().requests_dir())
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
                .count()
        })
        .unwrap_or(0)
}

pub(crate) fn set_url_and_send(tab: &Entity<RequestTab>, url: &str, cx: &mut VisualTestContext) {
    let url = url.to_string();
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.url.update(cx, |u, cx| u.set_value(url, window, cx));
            t.send(window, cx);
        })
    });
}

/// 轮询直到条件成立（最多 5 s）：每轮先把 gpui 调度器跑到空闲，推进虚拟时钟 10 ms，再让出真实时间给 tokio 线程。
pub(crate) fn wait_until(
    cx: &mut VisualTestContext,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..500 {
        cx.run_until_parked();
        if pred(cx) {
            return;
        }
        cx.executor().advance_clock(Duration::from_millis(10));
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("condition not met within 5 s");
}

/// 只回一次固定响应的本地 HTTP 服务（std 线程，不依赖 tokio）。
pub(crate) fn fake_json_server(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://{addr}/")
}

/// 接受连接但永不回应，直到客户端断开。
pub(crate) fn hanging_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
        }
    });
    format!("http://{addr}/")
}

/// 分两段滴流的 SSE 服务：先发 `first`，收到信号后再发 `rest` 并结束。
/// 两段之间连接保持打开，让测试能在"在途"状态下断言实时视图。
pub(crate) fn sse_drip_server(
    first: &'static str,
    rest: &'static str,
) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let chunk = |s: &str| format!("{:x}\r\n{s}\r\n", s.len());
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(chunk(first).as_bytes());
            let _ = stream.flush();
            // 客户端断开（取消 / 测试失败）时 recv 出错，直接收尾
            let _ = gate.recv();
            let _ = stream.write_all(chunk(rest).as_bytes());
            let _ = stream.write_all(b"0\r\n\r\n");
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/"), release)
}

pub(crate) fn refused_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}/")
}

#[gpui_kit::test]
fn workspace_tabs_add_close_activate(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            assert_eq!(ws.tab_count(), 1);
            let first = ws.active_tab();
            ws.new_tab(window, cx);
            let second = ws.active_tab();
            ws.new_tab(window, cx);
            assert_eq!((ws.tab_count(), ws.active_index()), (3, 2));
            ws.activate(0, window, cx);
            assert_eq!(ws.active_index(), 0);
            assert_eq!(ws.active_tab(), first);
            ws.close_tab(0, window, cx);
            assert_eq!((ws.tab_count(), ws.active_index()), (2, 0));
            assert_eq!(ws.active_tab(), second);
            ws.close_tab(1, window, cx);
            ws.close_tab(0, window, cx);
            // 关掉最后一个 Tab 会自动新建一个空 Tab
            assert_eq!((ws.tab_count(), ws.active_index()), (1, 0));
            assert_ne!(ws.active_tab(), second);
        });
    });
}

#[gpui_kit::test]
fn send_to_refused_port_ends_in_failed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    set_url_and_send(&tab, &refused_url(), cx);
    cx.read(|app| assert!(tab.read(app).response.is_in_flight()));
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        assert!(
            matches!(
                tab.read(app).response.error(),
                Some(RequestError::ConnectionRefused(_))
            ),
            "{:?}",
            tab.read(app).response.error()
        );
    });
}

/// 侧栏 logo 靠 `SendPulse` 知道「刚发出了一个请求」：真正发出去才加一，
/// 发送前校验失败（这里是不支持的 scheme）不算，logo 不该为没发出去的请求晃。
#[gpui_kit::test]
fn send_pulse_counts_only_requests_that_actually_go_out(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    let pulse = |cx: &mut VisualTestContext| {
        cx.read(|app| {
            app.try_global::<crate::state::request_tab::SendPulse>()
                .map_or(0, |p| p.0)
        })
    };
    set_url_and_send(&tab, "ftp://example.com/", cx);
    cx.read(|app| assert!(tab.read(app).prepare_error.is_some()));
    assert_eq!(pulse(cx), 0);
    set_url_and_send(&tab, &refused_url(), cx);
    assert_eq!(pulse(cx), 1);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
}

#[gpui_kit::test]
fn send_to_json_server_ends_in_done(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    set_url_and_send(&tab, &fake_json_server(r#"{"a":1}"#), cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        let tab = tab.read(app);
        assert!(tab.response.is_done(), "{:?}", tab.response.error());
        // 响应编辑器已被写入美化后的文本
        assert_eq!(
            tab.response_editor().unwrap().read(app).value().as_ref(),
            "{\n  \"a\": 1\n}"
        );
    });
}

/// SSE 端到端：请求在途时拼装文本就已可见（"收到就展示"），完成后
/// Done 视图带事件列表、拼装文本、usage 与 TTFT，编辑器写入的是拼装文本。
#[gpui_kit::test]
fn sse_stream_displays_incrementally_and_builds_view(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    let first = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n";
    let rest = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n",
    );
    let (url, release) = sse_drip_server(first, rest);
    set_url_and_send(&tab, &url, cx);

    // 第一段送达后：仍在途，但实时视图已经拼出文本
    wait_until(cx, |cx| {
        cx.read(|app| match &tab.read(app).response {
            ResponseState::InFlight { live: Some(l), .. } => l.stream.has_text(),
            _ => false,
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        let ResponseState::InFlight {
            received,
            live: Some(l),
            ..
        } = &t.response
        else {
            panic!("expected live SSE state");
        };
        assert_eq!(l.display_text().as_ref(), "Hel");
        assert_eq!(l.event_count, 1);
        assert!(
            *received >= first.len() as u64,
            "首块到达即应更新已收字节数"
        );
        assert!(l.first_delta.is_some(), "TTFT 在第一个 delta 时就该定格");
    });
    // 真实渲染一帧：实时视图（render_sse_live）必须有可见尺寸且不 panic
    draw_tab(&tab, cx);
    let live_bounds = cx
        .debug_bounds("sse-live-body")
        .expect("在途 SSE 正文区域应当画了出来");
    assert!(
        live_bounds.size.width > px(0.) && live_bounds.size.height > px(0.),
        "在途 SSE 正文区域尺寸不能塌陷：{:?}",
        live_bounds.size
    );

    // 放行剩余事件并等待完成
    release.send(()).unwrap();
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        let t = tab.read(app);
        let ResponseState::Done { view, .. } = &t.response else {
            panic!("expected Done, got error {:?}", t.response.error());
        };
        let sse = view.sse.as_ref().expect("SSE 响应必须有事件视图");
        assert_eq!(sse.events.len(), 4);
        assert_eq!(sse.text.as_ref().unwrap().doc.text(), "Hello");
        assert_eq!(sse.usage.input_tokens, Some(3));
        assert_eq!(sse.usage.output_tokens, Some(2));
        assert!(sse.first_delta.is_some(), "TTFT 必须从在途状态合并进来");
        // Default view is assembled text in Markdown preview: skip eager response_editor
        // allocation until the user switches to Raw text or triggers Find.
        assert_eq!(t.sse_mode, SseBodyMode::Text);
        assert!(t.is_http_markdown_active());
        assert!(t.response_editor().is_none());
        assert_eq!(t.current_doc(view).unwrap().doc.text(), "Hello");
    });

    // Three views render cleanly: Markdown preview -> Raw text editor -> Events -> Raw SSE wire.
    draw_tab(&tab, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_done_sse_markdown(false, window, cx)));
    cx.read(|app| {
        assert_eq!(
            tab.read(app)
                .response_editor()
                .unwrap()
                .read(app)
                .value()
                .as_ref(),
            "Hello"
        );
    });
    draw_tab(&tab, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_sse_mode(SseBodyMode::Events, window, cx)));
    draw_tab(&tab, cx);

    // 切到"原始"视图：编辑器换成完整事件流原文
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_sse_mode(SseBodyMode::Raw, window, cx)));
    draw_tab(&tab, cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            t.response_editor()
                .unwrap()
                .read(app)
                .value()
                .starts_with("data: {\"choices\""),
            "原始视图应显示 SSE 原文"
        );
    });
}

#[gpui_kit::test]
fn cancel_marks_cancelled_and_bumps_generation(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    set_url_and_send(&tab, &hanging_server(), cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            assert!(t.response.is_in_flight());
            let g = t.generation;
            // 在途时再次 send 不重发（Plan 1 Ruling 15）
            t.send(window, cx);
            assert_eq!(t.generation, g);
            t.cancel(cx);
            assert_eq!(t.generation, g + 1);
            assert!(matches!(t.response.error(), Some(RequestError::Cancelled)));
            // 未在途时再次取消不改变任何状态
            t.cancel(cx);
            assert_eq!(t.generation, g + 1);
        })
    });
    // 被 drop 的任务完成清理后，状态不得被旧任务改写
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    cx.read(|app| {
        assert!(matches!(
            tab.read(app).response.error(),
            Some(RequestError::Cancelled)
        ))
    });
}

#[gpui_kit::test]
fn stale_generation_outcome_is_discarded(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.generation = 5;
            t.apply_outcome(4, Err(RequestError::Other("stale".into())), window, cx);
            assert!(matches!(t.response, ResponseState::Idle));
            t.apply_outcome(5, Err(RequestError::Timeout), window, cx);
            assert!(matches!(t.response.error(), Some(RequestError::Timeout)));
        })
    });
}

#[gpui_kit::test]
fn elapsed_ticker_notifies_while_in_flight_and_stops_after_cancel(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    let ticks = Rc::new(Cell::new(0usize));
    let counter = ticks.clone();
    let _sub = cx.update(|_, cx| cx.observe(&tab, move |_, _| counter.set(counter.get() + 1)));
    set_url_and_send(&tab, &hanging_server(), cx);
    cx.run_until_parked();
    let baseline = ticks.get();
    // wait_until 每轮推进虚拟时钟 10 ms；100 ms 的计时器应在 ≤ 1 s 虚拟时间内至少触发 3 次
    wait_until(cx, |_| ticks.get() >= baseline + 3);
    cx.update(|_, cx| tab.update(cx, |t, cx| t.cancel(cx)));
    cx.run_until_parked();
    let after_cancel = ticks.get();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        ticks.get(),
        after_cancel,
        "ticker must stop once the request is cancelled"
    );
}

#[gpui_kit::test]
fn elapsed_ticker_relaxes_to_1hz_after_ten_seconds(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    let ticks = Rc::new(Cell::new(0usize));
    let counter = ticks.clone();
    let _sub = cx.update(|_, cx| cx.observe(&tab, move |_, _| counter.set(counter.get() + 1)));
    set_url_and_send(&tab, &hanging_server(), cx);
    cx.run_until_parked();

    // Under 10 s: ticks at 100 ms (10 Hz).
    let before_fast = ticks.get();
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
    let fast_ticks = ticks.get() - before_fast;
    assert!(
        fast_ticks >= 4,
        "expected ~5 fast 100 ms ticks under 10 s, got {fast_ticks}"
    );

    // Advance past the 10 s threshold in 100 ms steps so the ticker transitions to 1 Hz.
    for _ in 0..100 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
    let before_slow = ticks.get();
    for _ in 0..20 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
    let slow_ticks = ticks.get() - before_slow;
    assert!(
        (1..=3).contains(&slow_ticks),
        "expected ~2 slow 1 Hz ticks over 2 s after 10 s, got {slow_ticks}"
    );

    cx.update(|_, cx| tab.update(cx, |t, cx| t.cancel(cx)));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn sse_burst_coalesces_notifications_and_flushes_trailing_chunk(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    let notifies = Rc::new(Cell::new(0usize));
    let counter = notifies.clone();
    let _sub = cx.update(|_, cx| cx.observe(&tab, move |_, _| counter.set(counter.get() + 1)));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx_burst, rx_burst) = std::sync::mpsc::channel::<()>();
    let (tx_close, rx_close) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let chunk = |s: &str| format!("{:x}\r\n{s}\r\n", s.len());
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(
                chunk("data: {\"choices\":[{\"delta\":{\"content\":\"A\"}}]}\n\n").as_bytes(),
            );
            let _ = stream.flush();
            let _ = rx_burst.recv();
            for ch in ["B", "C", "D"] {
                let frame =
                    format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{ch}\"}}}}]}}\n\n");
                let _ = stream.write_all(chunk(&frame).as_bytes());
                let _ = stream.flush();
            }
            let _ = rx_close.recv();
            let _ = stream.write_all(b"0\r\n\r\n");
            let _ = stream.flush();
        }
    });

    set_url_and_send(&tab, &format!("http://{addr}/"), cx);
    wait_until(cx, |cx| {
        cx.read(|app| match &tab.read(app).response {
            ResponseState::InFlight {
                live: Some(l),
                live_view: Some(_),
                ..
            } => l.event_count >= 1,
            _ => false,
        })
    });
    let live_view = cx.read(|app| match &tab.read(app).response {
        ResponseState::InFlight {
            live_view: Some(view),
            ..
        } => view.clone(),
        _ => panic!("expected SseLiveView"),
    });
    let live_notifies = Rc::new(Cell::new(0usize));
    let live_counter = live_notifies.clone();
    let _live_sub = cx.update(|_, cx| {
        cx.observe(&live_view, move |_, _| {
            live_counter.set(live_counter.get() + 1)
        })
    });
    let after_first_tab = notifies.get();
    let after_first_live = live_notifies.get();
    cx.read(|app| {
        assert!(live_view.read(app).has_text_view());
        assert_eq!(live_view.read(app).pushed_len(), 1);
    });

    // Send a burst of 3 chunks without advancing GPUI's virtual clock: all chunks are parsed
    // into `live` immediately, while UI updates are coalesced until the 50 ms flush timer.
    tx_burst.send(()).unwrap();
    for _ in 0..200 {
        cx.run_until_parked();
        let reached = cx.read(|app| match &tab.read(app).response {
            ResponseState::InFlight { live: Some(l), .. } => l.event_count >= 4,
            _ => false,
        });
        if reached {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.read(|app| match &tab.read(app).response {
        ResponseState::InFlight { live: Some(l), .. } => {
            assert_eq!(l.display_text().as_ref(), "ABCD");
            assert_eq!(l.event_count, 4);
        }
        _ => panic!("expected live SSE state after burst"),
    });
    assert_eq!(
        notifies.get(),
        after_first_tab,
        "rapid SSE burst must not trigger RequestTab::render()"
    );
    assert_eq!(
        live_notifies.get(),
        after_first_live,
        "rapid SSE burst within 50 ms window should coalesce SseLiveView updates"
    );
    cx.read(|app| assert_eq!(live_view.read(app).pushed_len(), 1));

    // Advancing the virtual clock by 55 ms fires the trailing flush timer on SseLiveView only.
    cx.executor().advance_clock(Duration::from_millis(55));
    cx.run_until_parked();
    assert_eq!(
        notifies.get(),
        after_first_tab,
        "SSE trailing flush updates isolated SseLiveView without full RequestTab redraw"
    );
    assert!(
        live_notifies.get() > after_first_live,
        "trailing SSE flush timer must notify SseLiveView after 50 ms"
    );
    cx.read(|app| assert_eq!(live_view.read(app).pushed_len(), 4));

    tx_close.send(()).unwrap();
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        assert_eq!(
            view.sse.as_ref().unwrap().text.as_ref().unwrap().doc.text(),
            "ABCD"
        );
    });
}

/// B 档端到端（无 GUI）：超过 EDITOR_MAX_LINES 的 text/plain 响应不写编辑器、没有 Pretty 切换，
/// 并且行视图与 Headers 列表都能真正绘制一帧（uniform_list + Scrollbar 的运行时路径）。
#[gpui_kit::test]
fn large_text_body_renders_as_virtual_rows(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);

    let text: String = (0..EDITOR_MAX_LINES + 1)
        .map(|i| format!("line {i}\n"))
        .collect();
    let body = BodyStore::in_memory(text.as_bytes().to_vec());
    let meta = ResponseMeta {
        status: 200,
        status_text: "OK".into(),
        headers: vec![("content-type".into(), "text/plain".into())],
        duration: Duration::from_millis(1),
        ttfb: None,
        body_len: text.len() as u64,
        content_type: Some("text/plain".into()),
        http_version: None,
        certificate: None,
        ..Default::default()
    };
    let view = ResponseView::prepare(meta, &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body.clone(), view, None)), window, cx);
        })
    });

    cx.read(|app| {
        let t = tab.read(app);
        let ResponseState::Done { view, .. } = &t.response else {
            panic!("expected Done");
        };
        // text/plain 没有美化文本 → 面板隐藏 Pretty/Raw 切换
        assert!(!view.has_pretty());
        assert!(!view.is_preview());
        let doc = view.doc(true).expect("text body has a doc");
        assert_eq!(doc.tier, ViewTier::Virtual);
        assert_eq!(doc.doc.line_count(), EDITOR_MAX_LINES + 1);
        // B-tier does not allocate the read-only response editor.
        assert!(t.response_editor().is_none());
    });

    // 真正绘制整个 Tab（Body 页签 → B 档行视图，再切到 Headers 页签 → Headers 列表）。
    // Body 渲染闭包只对可见区间切片，20 万行必须在瞬间完成（每帧 O(n) 的实现会慢上几个数量级）。
    let started = Instant::now();
    draw_tab(&tab, cx);
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.response_section = ResponseSection::Headers;
            cx.notify();
        })
    });
    draw_tab(&tab, cx);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "rendering must be O(visible lines), took {elapsed:?}"
    );

    // uniform_list 真的完成了布局：`contents` 是「行高 × 总行数」，`item` 是视口。
    // 视口远小于内容 → 这一帧只渲染了可见的那几十行。
    cx.read(|app| {
        let t = tab.read(app);
        let body = t
            .body_scroll
            .0
            .borrow()
            .last_item_size
            .expect("body list was laid out");
        assert_eq!(
            body.contents.height,
            code_row_height(app) * (EDITOR_MAX_LINES + 1)
        );
        assert!(body.item.height < body.contents.height / 100.);
        if let ResponseState::Done { view, .. } = &t.response {
            assert_eq!(view.header_rows.len(), 1);
        } else {
            panic!("expected Done response");
        }
    });
}

/// SSE 事件列表的长 data 不截断在视口内：内容宽度按最长事件测量，
/// 超出视口时可横向滚动（与 B/C 档行视图同一套机制）。
#[gpui_kit::test]
fn sse_events_view_scrolls_horizontally(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let body = format!(
        "data: {{\"note\":\"{}\"}}\n\ndata: short\n\n",
        "x".repeat(500)
    )
    .into_bytes();
    let view = ResponseView::prepare(
        meta("text/event-stream", body.len() as u64),
        &BodyStore::in_memory(body.clone()),
    );
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((BodyStore::in_memory(body), view, None)), window, cx);
            // 该流拼不出 delta：Text 模式自动回落到事件列表
            assert_eq!(t.sse_mode, SseBodyMode::Text);
        })
    });
    draw_tab(&tab, cx);
    cx.read(|app| {
        let t = tab.read(app);
        let laid_out = t
            .body_scroll
            .0
            .borrow()
            .last_item_size
            .expect("events list was laid out");
        assert!(
            laid_out.contents.width > laid_out.item.width,
            "长事件应超出视口宽度、可横向滚动：contents={:?} viewport={:?}",
            laid_out.contents.width,
            laid_out.item.width
        );
    });
}

/// Headers 的长值折行展示（不截断、不横滚）：整页滚动布局后，
/// 长值行的实际高度必须远高于短值行，且不产生横向溢出。
#[gpui_kit::test]
fn long_header_values_wrap_instead_of_truncating(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let mut m = meta("text/plain", 2);
    m.headers = vec![
        ("x-short".into(), "1".into()),
        // 带空格的长值：按词折行
        ("x-words".into(), "word ".repeat(400)),
        // 2000 个无空格字符（base64 场景）：只有字符级硬断才装得下
        ("x-solid".into(), "x".repeat(2000)),
    ];
    let view = ResponseView::prepare(m, &BodyStore::in_memory(b"ok".to_vec()));
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(
                g,
                Ok((BodyStore::in_memory(b"ok".to_vec()), view, None)),
                window,
                cx,
            );
            t.response_section = ResponseSection::Headers;
            cx.notify();
        })
    });
    draw_tab(&tab, cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(
            t.headers_scroll.max_offset().x,
            px(0.),
            "Headers 页不应横向溢出"
        );
        let short = t
            .headers_scroll
            .bounds_for_item(0)
            .expect("short row laid out")
            .size
            .height;
        let words = t
            .headers_scroll
            .bounds_for_item(1)
            .expect("words row laid out")
            .size
            .height;
        let solid = t
            .headers_scroll
            .bounds_for_item(2)
            .expect("solid row laid out")
            .size
            .height;
        assert!(
            words > short * 3.,
            "带空格长值应折成多行：short={short:?} words={words:?}"
        );
        assert!(
            solid > short * 3.,
            "无空格长值应按字符硬断折行：short={short:?} solid={solid:?}"
        );
    });
}

fn draw_tab(tab: &Entity<RequestTab>, cx: &mut VisualTestContext) {
    let tab = tab.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1000.), px(800.)), |_, _| {
        tab.into_any_element()
    });
}

pub(crate) fn meta(content_type: &str, body_len: u64) -> ResponseMeta {
    ResponseMeta {
        status: 200,
        status_text: "OK".into(),
        headers: vec![],
        duration: Duration::from_millis(3),
        ttfb: None,
        body_len,
        content_type: Some(content_type.into()),
        http_version: None,
        certificate: None,
        ..Default::default()
    }
}

/// 一张自签名测试证书的解析结果；`warnings` 由调用方决定要试哪条分支。
pub(crate) fn cert_info(warnings: Vec<CertWarning>) -> CertificateInfo {
    CertificateInfo {
        subject: "CN=localhost, O=GetCat Local Debug".into(),
        issuer: "CN=localhost, O=GetCat Local Debug".into(),
        not_before: "Jan  1 00:00:00 2020 +00:00".into(),
        not_after: "Jan  1 00:00:00 2100 +00:00".into(),
        san: vec!["localhost".into(), "*.example.com".into()],
        serial: "4A:2B:1C".into(),
        signature_algorithm: "ecdsa-with-SHA256".into(),
        sha256_fingerprint: "69:0A:78:ED".into(),
        warnings,
    }
}

/// 直接把一份准备好的响应灌进 Tab（绕过网络），generation 对齐。
pub(crate) fn install_done(tab: &Entity<RequestTab>, body: BodyStore, cx: &mut VisualTestContext) {
    install_done_with(tab, "application/json", body, cx);
}

/// `install_done` 的带 content-type 版本（二进制 / 纯文本响应的分档由它决定）。
pub(crate) fn install_done_with(
    tab: &Entity<RequestTab>,
    content_type: &str,
    body: BodyStore,
    cx: &mut VisualTestContext,
) {
    let view = ResponseView::prepare(meta(content_type, body.len()), &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.generation += 1;
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
        })
    });
}

#[gpui_kit::test]
fn save_body_writes_memory_body_to_chosen_path(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    set_url_and_send(&tab, &fake_json_server(r#"{"a":1}"#), cx);
    wait_until(cx, |cx| cx.read(|app| tab.read(app).response.is_done()));
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("save-mem.json");

    cx.update(|window, cx| tab.update(cx, |t, cx| t.save_body(window, cx)));
    assert!(cx.did_prompt_for_new_path());
    let chosen = dest.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    wait_until(cx, |cx| cx.read(|app| tab.read(app).notice.is_some()));
    cx.read(|app| {
        let notice = tab.read(app).notice.clone().unwrap();
        assert!(matches!(notice, Notice::SavedTo(_)), "{notice:?}");
    });
    assert_eq!(std::fs::read(&dest).unwrap(), br#"{"a":1}"#);
    let _ = std::fs::remove_file(&dest);
}

#[gpui_kit::test]
fn save_body_copies_spilled_file(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    let (guard, mut file) = SpillFile::create().unwrap();
    std::io::Write::write_all(&mut file, b"0123456789").unwrap();
    drop(file);
    let body = BodyStore::Spilled {
        file: Arc::new(guard),
        len: 10,
        head: Arc::from(&b"0123456789"[..]),
    };
    install_done(&tab, body, cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.response.is_done());
        let ResponseState::Done { view, .. } = &t.response else {
            unreachable!()
        };
        assert!(view.is_preview());
    });
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("save-spill.bin");

    cx.update(|window, cx| tab.update(cx, |t, cx| t.save_body(window, cx)));
    let chosen = dest.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    wait_until(cx, |cx| cx.read(|app| tab.read(app).notice.is_some()));
    assert_eq!(std::fs::read(&dest).unwrap(), b"0123456789");
    let _ = std::fs::remove_file(&dest);
}

#[gpui_kit::test]
fn save_body_appends_missing_extension(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    install_done_with(
        &tab,
        "image/png",
        BodyStore::in_memory(&b"\x89PNG\r\n\x1a\n"[..]),
        cx,
    );
    let dir = tempfile::tempdir().unwrap();
    // The user typed a bare name in the dialog, dropping the suggested extension
    let chosen = dir.path().join("logo");

    cx.update(|window, cx| tab.update(cx, |t, cx| t.save_body(window, cx)));
    cx.simulate_new_path_selection(move |_| Some(chosen));
    wait_until(cx, |cx| cx.read(|app| tab.read(app).notice.is_some()));

    let expected = dir.path().join("logo.png");
    cx.read(|app| {
        let notice = tab.read(app).notice.clone().unwrap();
        assert!(
            matches!(&notice, Notice::SavedTo(p) if *p == expected),
            "{notice:?}"
        );
    });
    assert_eq!(std::fs::read(&expected).unwrap(), b"\x89PNG\r\n\x1a\n");
    assert!(!dir.path().join("logo").exists());
}

#[gpui_kit::test]
fn cancelled_save_dialog_leaves_no_notice(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    install_done(&tab, BodyStore::in_memory(&b"{}"[..]), cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.save_body(window, cx)));
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    cx.read(|app| assert!(tab.read(app).notice.is_none()));
}

#[gpui_kit::test]
fn save_body_does_nothing_when_not_done(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.save_body(window, cx)));
    assert!(!cx.did_prompt_for_new_path());
}

#[gpui_kit::test]
fn save_body_is_atomic_and_remembers_the_directory(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    install_done(&tab, BodyStore::in_memory(&br#"{"v":2}"#[..]), cx);
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("response.json");
    std::fs::write(&dest, b"old content").unwrap();

    // 第一次：对话框从默认目录打开（不是我们的临时目录）
    cx.update(|window, cx| tab.update(cx, |t, cx| t.save_body(window, cx)));
    let chosen = dest.clone();
    let expected_dir = dir.path().to_path_buf();
    cx.simulate_new_path_selection(move |opened_in| {
        assert_ne!(opened_in, expected_dir.as_path());
        Some(chosen)
    });
    wait_until(cx, |cx| cx.read(|app| tab.read(app).notice.is_some()));
    assert_eq!(std::fs::read(&dest).unwrap(), br#"{"v":2}"#);
    // 原子写：目录里只有目标文件，没有 .tmp* 残留
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["response.json"]);

    // 第二次：对话框从上次保存的目录打开
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.notice = None;
            cx.notify();
        })
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.save_body(window, cx)));
    let second = dir.path().join("again.json");
    let chosen = second.clone();
    let expected_dir = dir.path().to_path_buf();
    cx.simulate_new_path_selection(move |opened_in| {
        assert_eq!(opened_in, expected_dir.as_path());
        Some(chosen)
    });
    wait_until(cx, |cx| cx.read(|app| tab.read(app).notice.is_some()));
    assert_eq!(std::fs::read(&second).unwrap(), br#"{"v":2}"#);
    // 用户"另存为"目标按系统 umask 创建，不继承数据目录内部文件的 0600（Ruling P4-3）。
    // 与同目录里 File::create 出来的探针文件比较，断言就与当前 umask 无关。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let probe = dir.path().join("umask-probe");
        std::fs::File::create(&probe).unwrap();
        let expected = std::fs::metadata(&probe).unwrap().permissions().mode() & 0o777;
        std::fs::remove_file(&probe).unwrap();
        let mode = std::fs::metadata(&second).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, expected, "{mode:o} != {expected:o}");
    }
}

#[gpui_kit::test]
fn choose_file_sets_file_body_and_clear_resets_it(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("choose.json");
    std::fs::write(&path, b"{}").unwrap();

    cx.update(|window, cx| tab.update(cx, |t, cx| t.choose_file(window, cx)));
    assert!(cx.did_prompt_for_paths());
    let chosen = path.clone();
    cx.simulate_path_prompt_response(move |opts| {
        assert!(opts.files && !opts.directories && !opts.multiple);
        Some(vec![chosen])
    });
    // metadata 在 gpui 后台执行器上读取，跑到空闲即可
    cx.run_until_parked();
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.body_mode, BodyMode::Binary);
        assert_eq!(t.file_size, Some(2));
        assert_eq!(
            t.draft(app).body,
            BodyKind::Binary {
                path: path.clone(),
                content_type: Some("application/json".into()),
            }
        );
    });

    cx.update(|_, cx| tab.update(cx, |t, cx| t.clear_file(cx)));
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.file_size, None);
        assert_eq!(
            t.draft(app).body,
            BodyKind::Binary {
                path: PathBuf::new(),
                content_type: None,
            }
        );
    });
    let _ = std::fs::remove_file(&path);
}

#[gpui_kit::test]
fn cancelled_file_dialog_keeps_previous_state(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.choose_file(window, cx)));
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.body_mode, BodyMode::None);
        assert!(t.file_path.is_none());
    });
}

#[gpui_kit::test]
fn oversized_raw_body_shows_file_hint(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let big = "a".repeat(BODY_HINT_BYTES + 1);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.body_mode = BodyMode::Raw;
            let editor = t.ensure_body_editor(window, cx);
            // set_value 不发 Change 事件（gpui-component 如此设计），这里直接驱动事件处理器模拟一次粘贴
            editor.update(cx, |e, cx| e.set_value(big, window, cx));
            t.on_body_editor_event(&editor, &InputEvent::Change, window, cx);
            assert!(t.body_hint.unwrap().text().contains("10 MB"));
            editor.update(cx, |e, cx| e.set_value("{}", window, cx));
            t.on_body_editor_event(&editor, &InputEvent::Change, window, cx);
            assert!(t.body_hint.is_none());
        })
    });
}

/// Switching raw_format keeps content via `set_highlighter`; leaving BodyMode::Raw clears the hint.
#[gpui_kit::test]
fn switching_raw_format_or_body_mode_recomputes_hint(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let big = "a".repeat(BODY_HINT_BYTES + 1);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.body_mode = BodyMode::Raw;
            let editor = t.ensure_body_editor(window, cx);
            editor.update(cx, |e, cx| e.set_value(big, window, cx));
            t.refresh_body_hint(cx);
            assert!(t.body_hint.unwrap().text().contains("10 MB"));

            // Switching format preserves content and re-highlights in place, so the size hint stays.
            t.set_raw_format(RawFormat::Text, cx);
            assert!(t.body_hint.unwrap().text().contains("10 MB"));
            assert_eq!(editor.read(cx).text().len(), BODY_HINT_BYTES + 1);

            // Switching back to JSON keeps the content and hint.
            t.set_raw_format(RawFormat::Json, cx);
            assert!(t.body_hint.unwrap().text().contains("10 MB"));

            // Leaving raw mode clears the hint.
            t.body_mode = BodyMode::None;
            t.refresh_body_hint(cx);
            assert!(t.body_hint.is_none());
        })
    });
}

/// 格式化必须保住字段顺序：这正是用 core 的单遍美化器、而不是 serde 的
/// `to_string_pretty`（默认 BTreeMap，会按字母序重排 key）的理由，值得钉死。
#[gpui_kit::test]
fn format_body_reindents_without_reordering_keys(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.body_mode = BodyMode::Raw;
            t.raw_format = RawFormat::Json;
            let editor = t.ensure_body_editor(window, cx);
            // 字母序会把 model 排到 messages 后面；这里刻意反着写
            editor.update(cx, |e, cx| {
                e.set_value(
                    r#"{"model":"gpt-5.6","messages":[{"role":"user"}],"a":1}"#,
                    window,
                    cx,
                )
            });
            t.dirty = false;

            t.format_body(window, cx);

            let out = editor.read(cx).text().to_string();
            assert!(out.contains('\n'), "格式化后应该有换行：{out}");
            assert!(out.contains("  \"model\""), "应该是 2 空格缩进：{out}");
            let model_at = out.find("\"model\"").expect("model 还在");
            let messages_at = out.find("\"messages\"").expect("messages 还在");
            let a_at = out.find("\"a\"").expect("a 还在");
            assert!(
                model_at < messages_at && messages_at < a_at,
                "字段顺序被重排了：{out}"
            );
        })
    });
    // 置脏走的是 replace_all 发出的 Change 事件 → on_body_editor_event 订阅，
    // 而 gpui 的事件要等 effect 派发，所以断言必须在 update 闭包之外
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.dirty, "格式化算一次用户改动");
        assert!(t.body_hint.is_none());
    });
}

#[gpui_kit::test]
fn format_body_rejects_invalid_json(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.body_mode = BodyMode::Raw;
            t.raw_format = RawFormat::Json;
            let editor = t.ensure_body_editor(window, cx);
            let broken = r#"{"a": 1,}"#;
            editor.update(cx, |e, cx| e.set_value(broken, window, cx));
            t.dirty = false;

            t.format_body(window, cx);

            assert_eq!(editor.read(cx).text().to_string(), broken, "内容一字未改");
            assert_eq!(t.body_hint, Some(BodyHint::InvalidJson));
            assert!(!t.dirty, "失败不该置脏");

            // 用户一动手改，提示就该消失
            editor.update(cx, |e, cx| e.set_value(r#"{"a": 1}"#, window, cx));
            t.on_body_editor_event(&editor, &InputEvent::Change, window, cx);
            assert!(t.body_hint.is_none());
        })
    });
}

#[gpui_kit::test]
fn format_body_is_idempotent_and_scoped_to_json(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.body_mode = BodyMode::Raw;
            t.raw_format = RawFormat::Json;
            let editor = t.ensure_body_editor(window, cx);
            editor.update(cx, |e, cx| e.set_value(r#"{"a":1}"#, window, cx));
            t.format_body(window, cx);
            let once = editor.read(cx).text().to_string();

            // 再格式化一次：内容不变，也不再置脏
            t.dirty = false;
            t.format_body(window, cx);
            assert_eq!(editor.read(cx).text().to_string(), once);
            assert!(!t.dirty, "已经格式化好的不该再产生一次改动");

            // 空请求体：no-op，也不报「非法 JSON」
            editor.update(cx, |e, cx| e.set_value("   ", window, cx));
            t.body_hint = None;
            t.format_body(window, cx);
            assert!(t.body_hint.is_none(), "空请求体不该报错");

            // 非 JSON 格式 / 非 raw 模式：no-op
            editor.update(cx, |e, cx| e.set_value(r#"{"a":1}"#, window, cx));
            t.set_raw_format(RawFormat::Text, cx);
            t.format_body(window, cx);
            assert_eq!(editor.read(cx).text().to_string(), r#"{"a":1}"#);

            t.set_raw_format(RawFormat::Json, cx);
            t.body_mode = BodyMode::None;
            editor.update(cx, |e, cx| e.set_value(r#"{"a":1}"#, window, cx));
            t.format_body(window, cx);
            assert_eq!(editor.read(cx).text().to_string(), r#"{"a":1}"#);
        })
    });
}

#[gpui_kit::test]
fn format_body_formats_jsonc_while_preserving_comments(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.body_mode = BodyMode::Raw;
            t.raw_format = RawFormat::Json;
            let editor = t.ensure_body_editor(window, cx);
            editor.update(cx, |e, cx| {
                e.set_value("{\n// keep comment\n\"z\":1,\"a\":2,\n}", window, cx)
            });
            t.dirty = false;

            t.format_body(window, cx);

            let out = editor.read(cx).text().to_string();
            assert!(out.contains("// keep comment"), "{out}");
            assert!(out.contains("  \"z\": 1,"), "{out}");
            assert!(
                out.find("\"z\"").unwrap() < out.find("\"a\"").unwrap(),
                "{out}"
            );
            assert!(t.body_hint.is_none());
        })
    });
}

/// F1：draft() 的 Raw 分支直接从编辑器的 Rope 拷贝一次文本，不经过 `value()`（SharedString）
/// 这道额外的中间拷贝；这里只断言最终结果，实现细节由 request_tab.rs 里的调用决定。
#[gpui_kit::test]
fn raw_body_draft_reads_editor_text_directly(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.body_mode = BodyMode::Raw;
            t.raw_format = RawFormat::Json;
            let editor = t.ensure_body_editor(window, cx);
            editor.update(cx, |e, cx| e.set_value(r#"{"a":1}"#, window, cx));
            assert_eq!(
                t.draft(cx).body,
                BodyKind::Raw {
                    format: RawFormat::Json,
                    text: r#"{"a":1}"#.into(),
                }
            );
        })
    });
}

#[gpui_kit::test]
fn kv_table_set_values_roundtrip(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| cx.new(|cx| KvTable::new(KvPlaceholder::Param, window, cx)));
    let values = vec![
        KeyValue {
            description: "查询词".into(),
            ..KeyValue::new("a", "1")
        },
        KeyValue {
            enabled: false,
            ..KeyValue::new("b", "")
        },
        // 只有描述也是一行有效数据，不能被当成空行丢掉
        KeyValue {
            description: "占位".into(),
            ..KeyValue::new("", "")
        },
    ];
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_values(&values, window, cx);
            assert_eq!(t.values(cx), values);
            // 末尾保留一个空行用于新增
            assert_eq!(t.row_count(), 4);
            t.set_values(&[], window, cx);
            assert!(t.values(cx).is_empty());
            assert_eq!(t.row_count(), 1);
        })
    });
    // Path 参数表（锁定 key）：不补空行
    let locked = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Param, window, cx).locked_keys(true))
    });
    cx.update(|window, cx| {
        locked.update(cx, |t, cx| {
            t.set_values(&values, window, cx);
            assert_eq!(t.row_count(), 3);
            assert_eq!(t.values(cx), values);
        })
    });
}

#[gpui_kit::test]
fn kv_table_sync_keys_keeps_description(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Param, window, cx).locked_keys(true))
    });
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_values(
                &[KeyValue {
                    description: "用户 ID".into(),
                    ..KeyValue::new("id", "7")
                }],
                window,
                cx,
            );
            t.sync_keys(&["tenant".into(), "id".into()], window, cx);
            let v = t.values(cx);
            assert_eq!(v.len(), 2);
            assert_eq!(v[0].key, "tenant");
            assert_eq!(
                v[1],
                KeyValue {
                    description: "用户 ID".into(),
                    ..KeyValue::new("id", "7")
                }
            );
        })
    });
}

#[gpui_kit::test]
fn load_draft_restores_every_body_kind_without_dirtying(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("load.json");
    let drafts = vec![
        RequestDraft {
            method: Method::Post,
            url: "https://x.test/{id}?a=1".into(),
            path_params: vec![KeyValue::new("id", "7")],
            params: vec![KeyValue {
                enabled: false,
                ..KeyValue::new("q", "v")
            }],
            headers: vec![KeyValue::new("X-Token", "t")],
            disabled_global_headers: Vec::new(),
            auth: getcat_core::model::AuthConfig::Bearer {
                token: "tok-42".into(),
            },
            body: BodyKind::Raw {
                format: RawFormat::Xml,
                text: "<a/>".into(),
            },
            pre_ops: Vec::new(),
            post_ops: Vec::new(),
            pre_script: Default::default(),
            post_script: Default::default(),
            kind: Default::default(),
            mcp: Default::default(),
            diag: Default::default(),
            grpc: Default::default(),
            socketio: Default::default(),
            mqtt: Default::default(),
            stun_turn: Default::default(),
            webrtc: Default::default(),
            s3: Default::default(),
            webdav: Default::default(),
            ws_messages: vec![getcat_core::model::WsTemplate {
                name: "hi".into(),
                text: "hello".into(),
            }],
            // 请求选项随草稿恢复（同样不置脏）
            options: getcat_core::model::RequestOptions {
                tls_version: getcat_core::model::TlsVersionPref::Tls13,
                fresh_connection: true,
                ..Default::default()
            },
            description: String::new(),
        },
        RequestDraft {
            method: Method::Put,
            url: "https://x.test/form".into(),
            body: BodyKind::FormUrlEncoded {
                fields: vec![KeyValue::new("a", "1")],
            },
            ..Default::default()
        },
        RequestDraft {
            method: Method::Delete,
            url: "https://x.test/file".into(),
            body: BodyKind::Binary {
                path: file.clone(),
                content_type: Some("application/json".into()),
            },
            ..Default::default()
        },
        RequestDraft {
            method: Method::Post,
            url: "https://x.test/upload".into(),
            body: BodyKind::FormData {
                fields: vec![
                    FormField {
                        description: "说明".into(),
                        ..FormField::text("note", "hi")
                    },
                    FormField::file("doc", file.clone()),
                    FormField::file("pending", PathBuf::new()),
                ],
            },
            ..Default::default()
        },
        RequestDraft {
            method: Method::Post,
            url: "https://x.test/graphql".into(),
            body: BodyKind::GraphQl {
                query: "{ me { id } }".into(),
                variables: "{\"a\": 1}".into(),
                operation_name: String::new(),
            },
            ..Default::default()
        },
        RequestDraft::default(),
    ];
    for draft in drafts {
        cx.update(|window, cx| {
            tab.update(cx, |t, cx| {
                t.load_draft(&draft, window, cx);
                assert_eq!(t.draft(cx), draft);
            })
        });
        // 置脏可能来自订阅回调，在事件循环跑空之后再看才靠得住，
        // 而不是在同一个 cx.update 闭包里立刻读 t.dirty。
        cx.run_until_parked();
        assert!(
            !cx.read(|app| tab.read(app).dirty),
            "programmatic load must not dirty the tab"
        );
    }
}

#[gpui_kit::test]
fn form_data_mode_warns_when_user_sets_content_type(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.body_mode = BodyMode::FormData;
            t.refresh_body_hint(cx);
            assert_eq!(t.body_hint, None);
            let headers = t.headers.clone();
            headers.update(cx, |h, cx| {
                h.set_values(&[KeyValue::new("content-type", "text/plain")], window, cx)
            });
            t.refresh_body_hint(cx);
            assert_eq!(t.body_hint, Some(BodyHint::FormDataContentType));
            // 禁用那一行：提示消失
            headers.update(cx, |h, cx| {
                h.set_values(
                    &[KeyValue {
                        enabled: false,
                        ..KeyValue::new("content-type", "text/plain")
                    }],
                    window,
                    cx,
                )
            });
            t.refresh_body_hint(cx);
            assert_eq!(t.body_hint, None);
            // 其他模式不提示
            headers.update(cx, |h, cx| {
                h.set_values(&[KeyValue::new("Content-Type", "text/plain")], window, cx)
            });
            t.body_mode = BodyMode::Raw;
            t.refresh_body_hint(cx);
            assert_eq!(t.body_hint, None);
        })
    });
}

#[gpui_kit::test]
fn form_data_and_urlencoded_tables_are_independent(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.load_draft(
                &RequestDraft {
                    body: BodyKind::FormUrlEncoded {
                        fields: vec![KeyValue::new("a", "1")],
                    },
                    ..Default::default()
                },
                window,
                cx,
            );
            t.body_mode = BodyMode::FormData;
            assert_eq!(t.draft(cx).body, BodyKind::FormData { fields: vec![] });
            t.body_mode = BodyMode::FormUrlEncoded;
            assert_eq!(
                t.draft(cx).body,
                BodyKind::FormUrlEncoded {
                    fields: vec![KeyValue::new("a", "1")]
                }
            );
        })
    });
}

#[gpui_kit::test]
fn edits_mark_tab_dirty_and_title_prefers_saved_name(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.read(|app| assert!(!tab.read(app).dirty));
    change_url(&tab, "https://api.test/users/1", cx);
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            assert!(t.dirty);
            assert_eq!(t.title(cx).as_ref(), "/users/1");
            t.saved_name = Some("用户详情".into());
            assert_eq!(t.title(cx).as_ref(), "用户详情");
            t.mark_clean(cx);
            assert!(!t.dirty);
        })
    });
}

#[gpui_kit::test]
fn draft_autosaves_after_debounce(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let tab = new_tab(cx);
    let id = cx.read(|app| tab.read(app).id);
    change_url(&tab, "https://api.test/a", cx);
    change_url(&tab, "https://api.test/ab", cx);
    // 去抖窗口未到：还没有任何草稿写入
    cx.run_until_parked();
    assert!(store.flush());
    assert!(read_draft(&store, id).is_none());

    cx.executor().advance_clock(DRAFT_DEBOUNCE);
    cx.run_until_parked();
    assert!(store.flush());
    let draft = read_draft(&store, id).expect("draft file written after debounce");
    assert_eq!(draft.draft.url, "https://api.test/ab");
    assert!(draft.dirty);
    assert_eq!(draft.saved_id, None);
    // 快照只做一次：两次键入只产生一个草稿写入
    assert_eq!(store.write_count(), 1);
}

#[gpui_kit::test]
fn new_tab_writes_draft_and_close_deletes_it(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (first, second) = cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            let first = ws.active_tab().read(cx).id;
            ws.new_tab(window, cx);
            (first, ws.active_tab().read(cx).id)
        })
    });
    assert!(store.flush());
    assert!(read_draft(&store, first).is_some());
    assert!(read_draft(&store, second).is_some());

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(1, window, cx)));
    assert!(store.flush());
    assert!(read_draft(&store, first).is_some());
    assert!(read_draft(&store, second).is_none());

    // 关掉最后一个：旧草稿删除，新空 Tab 的草稿出现
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(0, window, cx)));
    let third = cx.read(|app| ws.read(app).active_tab().read(app).id);
    assert!(store.flush());
    assert!(read_draft(&store, first).is_none());
    assert!(read_draft(&store, third).is_some());
}

#[gpui_kit::test]
fn without_store_edits_are_harmless(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/x", cx);
    cx.executor().advance_clock(DRAFT_DEBOUNCE);
    cx.run_until_parked();
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(0, window, cx)));
    cx.read(|app| assert_eq!(ws.read(app).tab_count(), 1));
}

#[gpui_kit::test]
fn restore_rebuilds_tabs_from_prepared_root(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ids: Vec<Ulid> = (0..3).map(|_| Ulid::generate()).collect();
    for (i, id) in ids.iter().enumerate() {
        store.write_draft(TabDraft {
            id: *id,
            draft: RequestDraft {
                url: format!("https://api.test/{i}"),
                ..Default::default()
            },
            saved_id: None,
            dirty: i == 1,
            folder: None,
            environment: getcat_core::model::TabEnvironment::Inherit,
        });
    }
    store.write_workspace(WorkspaceState {
        tab_order: vec![ids[2], ids[0], ids[1]],
        active: Some(ids[0]),
        sidebar_width: Some(300.),
        sidebar_collapsed: false,
        theme: ThemePref::Dark,
        split: SplitDirection::Horizontal,
        tab_rows: 1,
        expanded_folders: Vec::new(),
        dock_layout: None,
        active_environment: None,
        pinned_tabs: Vec::new(),
    });
    assert!(store.flush());
    let loaded = store.load_all();
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);

    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        let urls: Vec<String> = (0..ws.tab_count())
            .map(|i| ws.tab_at(i).read(app).url.read(app).value().to_string())
            .collect();
        assert_eq!(
            urls,
            [
                "https://api.test/2",
                "https://api.test/0",
                "https://api.test/1"
            ]
        );
        assert_eq!(ws.active_index(), 1);
        assert_eq!(ws.tab_at(1).read(app).id, ids[0]);
        assert!(ws.tab_at(2).read(app).dirty);
        assert!(!ws.tab_at(1).read(app).dirty);
        // 文件里写的是展开（与默认值相反），证明读的是文件而不是默认
        assert!(!ws.sidebar_collapsed());
        assert_eq!(ws.sidebar_width(), Some(300.));
        assert_eq!(ws.theme(), ThemePref::Dark);
        assert_eq!(ws.split(), SplitDirection::Horizontal);
        assert_eq!(ws.tab_at(0).read(app).split, SplitDirection::Horizontal);
        assert!(app.theme().mode.is_dark());
    });
}

#[gpui_kit::test]
fn restore_without_files_creates_one_tab(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let loaded = store.load_all();
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 1);
        assert_eq!(ws.theme(), ThemePref::System);
        // 首次启动侧栏收成图标栏
        assert!(ws.sidebar_collapsed());
    });
    // 新建的空 Tab 已经有草稿文件
    let id = cx.read(|app| ws.read(app).active_tab().read(app).id);
    assert!(store.flush());
    assert!(read_draft(&store, id).is_some());
}

#[gpui_kit::test]
fn restore_clears_orphan_saved_id(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let id = Ulid::generate();
    store.write_draft(TabDraft {
        id,
        draft: RequestDraft {
            url: "https://api.test/x".into(),
            ..Default::default()
        },
        saved_id: Some(Ulid::generate()),
        dirty: false,
        folder: None,
        environment: getcat_core::model::TabEnvironment::Inherit,
    });
    assert!(store.flush());
    let loaded = store.load_all();
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.read(|app| {
        let tab = ws.read(app).active_tab();
        let tab = tab.read(app);
        assert_eq!(tab.id, id);
        assert_eq!(tab.saved_id, None);
        assert!(tab.saved_name.is_none());
        assert!(tab.dirty, "orphaned tab must show as unsaved");
    });
}

#[gpui_kit::test]
fn flush_drafts_writes_every_tab_immediately(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/unflushed", cx);
    // 不推进虚拟时钟：去抖任务还没触发，由 flush_on_exit 兜底
    cx.update(|_, cx| store::flush_on_exit(&ws, cx));
    let id = cx.read(|app| tab.read(app).id);
    assert_eq!(
        read_draft(&store, id).unwrap().draft.url,
        "https://api.test/unflushed"
    );
}

#[gpui_kit::test]
fn workspace_changes_are_persisted(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.new_tab(window, cx);
            ws.activate(0, window, cx);
            ws.toggle_sidebar(cx);
            ws.set_theme(ThemePref::Dark, window, cx);
        })
    });
    assert!(store.flush());
    let state = read_workspace(&store).expect("workspace.json written");
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(
            state.tab_order,
            vec![ws.tab_at(0).read(app).id, ws.tab_at(1).read(app).id]
        );
        assert_eq!(state.active, Some(ws.tab_at(0).read(app).id));
        assert!(app.theme().mode.is_dark());
    });
    // 默认收起，toggle 一次后是展开
    assert!(!state.sidebar_collapsed);
    assert_eq!(state.theme, ThemePref::Dark);
    assert_eq!(state.sidebar_width, None);

    // 关闭 Tab 后顺序与激活项随之更新
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(0, window, cx)));
    assert!(store.flush());
    let state = read_workspace(&store).unwrap();
    let remaining = cx.read(|app| ws.read(app).tab_at(0).read(app).id);
    assert_eq!(state.tab_order, vec![remaining]);
    assert_eq!(state.active, Some(remaining));
}

#[gpui_kit::test]
fn cycle_theme_walks_system_light_dark(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            assert_eq!(ws.theme(), ThemePref::System);
            ws.cycle_theme(window, cx);
            assert_eq!(ws.theme(), ThemePref::Light);
            assert!(!cx.theme().mode.is_dark());
            ws.cycle_theme(window, cx);
            assert_eq!(ws.theme(), ThemePref::Dark);
            assert!(cx.theme().mode.is_dark());
            ws.cycle_theme(window, cx);
            assert_eq!(ws.theme(), ThemePref::System);
        })
    });
}

/// 主题偏好在 System / Light / Dark 之间循环时，每一档都必须还是 GetCat 的配色。
/// `Theme::change` 会整套重刷 ThemeColor，若配色只是切换后打的补丁就会在这里丢掉。
#[gpui_kit::test]
fn cycling_theme_keeps_the_getcat_palette(cx: &mut TestAppContext) {
    fn hex(color: gpui_kit::Hsla) -> u32 {
        let rgba = gpui_kit::Rgba::from(color);
        let to8 = |v: f32| (v * 255.0).round() as u32;
        (to8(rgba.r) << 16) | (to8(rgba.g) << 8) | to8(rgba.b)
    }

    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            for _ in 0..4 {
                ws.cycle_theme(window, cx);
                let expected = if cx.theme().mode.is_dark() {
                    0xdcdad4
                } else {
                    0x3b3c3c
                };
                assert_eq!(
                    hex(cx.theme().primary),
                    expected,
                    "主题切到 {:?} 后丢失了 GetCat 配色",
                    ws.theme()
                );
            }
        })
    });
}

#[gpui_kit::test]
fn finish_save_writes_request_file_and_marks_tab_clean(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/users", cx);
    cx.read(|app| assert!(tab.read(app).dirty));

    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "  用户列表 ".into(), None, cx)
            })
        })
        .expect("tab still open");
    assert!(store.flush());
    let req = read_request(&store, id).expect("requests/<ulid>.json written");
    assert_eq!(req.name, "用户列表");
    assert_eq!(req.draft.url, "https://api.test/users");
    assert_eq!(req.draft.method, Method::Get);
    assert_eq!(req.created_at, req.updated_at);
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.saved().len(), 1);
        let t = tab.read(app);
        assert_eq!(t.saved_id, Some(id));
        assert!(!t.dirty);
        assert_eq!(t.title(app).as_ref(), "用户列表");
    });
    // 草稿文件也记录了来源与干净状态
    let tab_id = cx.read(|app| tab.read(app).id);
    let draft = read_draft(&store, tab_id).unwrap();
    assert_eq!((draft.saved_id, draft.dirty), (Some(id), false));
}

/// 在标题行里改名：点标题进入编辑、填入 `name`、回车 / 失焦提交。
fn edit_title(ws: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) {
    let name = name.to_string();
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.start_title_edit(window, cx);
            ws.title_editor
                .update(cx, |input, cx| input.set_value(name, window, cx));
            ws.commit_title_edit(cx);
        })
    });
}

/// 已保存的请求在标题行改名：写回请求文件，同步 Tab 标题与侧栏列表；
/// 改名是整理操作——`updated_at` 不变，Tab 原本有未保存的改动也照旧是脏的，
/// 文件里的草稿仍是上次保存的内容。
#[gpui_kit::test]
fn renaming_a_saved_request_writes_the_file_but_keeps_updated_at_and_dirty(
    cx: &mut TestAppContext,
) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/users", cx);
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "原名".into(), None, cx)
            })
        })
        .unwrap();
    assert!(store.flush());
    let before = read_request(&store, id).unwrap();
    // 保存之后又改了内容：Tab 是脏的
    change_url(&tab, "https://api.test/users?page=2", cx);
    cx.read(|app| assert!(tab.read(app).dirty));
    // 隔开至少一毫秒，改名若误碰 updated_at 就一定看得出来
    std::thread::sleep(Duration::from_millis(5));

    edit_title(&ws, "  用户列表  ", cx);

    assert!(store.flush());
    let after = read_request(&store, id).unwrap();
    assert_eq!(after.name, "用户列表");
    assert_eq!(after.updated_at, before.updated_at);
    assert_eq!(after.draft.url, "https://api.test/users");
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.editing_title, None);
        assert_eq!(ws.saved()[0].name, "用户列表");
        let t = tab.read(app);
        assert!(t.dirty, "改名不该把 Tab 洗干净");
        assert_eq!(t.title(app).as_ref(), "用户列表");
    });
}

/// 去掉首尾空白后为空：不提交，标题恢复原名。
#[gpui_kit::test]
fn blank_title_edit_keeps_the_old_name(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/users", cx);
    edit_title(&ws, "   ", cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.pending_name, None);
        assert_eq!(t.title(app).as_ref(), "/users");
    });

    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "原名".into(), None, cx)
            })
        })
        .unwrap();
    edit_title(&ws, "", cx);
    assert!(store.flush());
    assert_eq!(read_request(&store, id).unwrap().name, "原名");
    cx.read(|app| assert_eq!(tab.read(app).title(app).as_ref(), "原名"));
}

/// Esc 取消：输入框里改了什么都不算；之后输入框失焦触发的提交也不会再生效。
#[gpui_kit::test]
fn escape_cancels_the_title_edit(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/users", cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.start_title_edit(window, cx);
            // 进入编辑：预填当前标题并全选，直接打字就是替换
            let input = ws.title_editor.read(cx);
            assert_eq!(input.value().as_ref(), "/users");
            assert_eq!(input.selected_range(), 0.."/users".len());
            ws.title_editor
                .update(cx, |input, cx| input.set_value("不要了", window, cx));
            ws.cancel_title_edit(cx);
            // 输入框随之消失、失焦：订阅里会再调一次提交，必须是空操作
            ws.commit_title_edit(cx);
        })
    });
    cx.read(|app| {
        assert_eq!(ws.read(app).editing_title, None);
        let t = tab.read(app);
        assert_eq!(t.pending_name, None);
        assert_eq!(t.title(app).as_ref(), "/users");
    });
}

/// 未保存的请求：名字只记在 Tab 上，标签显示它；首次保存时是名字对话框的默认值，
/// 名字留空确认也按它保存；保存后这个临时名字清掉（此后以已保存请求名为准）。
#[gpui_kit::test]
fn pending_name_becomes_the_save_dialog_default(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/users", cx);
    edit_title(&ws, "我的请求", cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.saved_id, None);
        assert_eq!(t.pending_name.as_deref(), Some("我的请求"));
        assert_eq!(save_dialog_default_name(&tab, app).as_ref(), "我的请求");
        let titles: Vec<_> = ws
            .read(app)
            .tabs_meta(app)
            .into_iter()
            .map(|m| m.2)
            .collect();
        assert!(titles.iter().any(|t| t.as_ref() == "我的请求"));
    });
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), String::new(), None, cx)
            })
        })
        .unwrap();
    assert!(store.flush());
    assert_eq!(read_request(&store, id).unwrap().name, "我的请求");
    cx.read(|app| assert_eq!(tab.read(app).pending_name, None));
}

/// 侧栏「重命名…」走 `rename_saved`：已经在 Tab 里打开着的同一条请求跟着改标题。
#[gpui_kit::test]
fn renaming_from_the_sidebar_syncs_the_open_tab(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/users", cx);
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "原名".into(), None, cx)
            })
        })
        .unwrap();
    // 再开一个 Tab 并切过去：被改名的那条不在当前 Tab 里也要同步
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.rename_saved(id, "新名字", cx)));
    assert!(store.flush());
    assert_eq!(read_request(&store, id).unwrap().name, "新名字");
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.saved_name.as_deref(), Some("新名字"));
        assert!(!t.dirty);
        assert_eq!(ws.read(app).saved()[0].name, "新名字");
    });
}

/// 保存进文件夹：finish_save 的 folder 参数进文件；存进折叠的子文件夹时祖先自动展开。
#[gpui_kit::test]
fn saving_into_a_folder_persists_it(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (root, sub) = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let root = ws.create_folder(None, "订单", cx).unwrap();
            let sub = ws.create_folder(Some(root), "退款", cx).unwrap();
            (root, sub)
        })
    });
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.toggle_folder(root, cx)));
    cx.read(|app| assert!(!ws.read(app).is_folder_expanded(root)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/a", cx);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "甲".into(), Some(sub), cx)
        })
    })
    .unwrap();
    cx.read(|app| assert!(ws.read(app).is_folder_expanded(root)));
    assert!(store.flush());
    let loaded = store.load_all();
    assert_eq!(loaded.requests[0].folder, Some(sub));
    assert_eq!(loaded.collections.unwrap().folders.len(), 2);
    // ⌘S 覆盖：文件夹不变（overwrite_saved 路径不碰 folder）
    change_url(&tab, "https://api.test/a2", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.save_active(window, cx)));
    assert!(store.flush());
    let loaded = store.load_all();
    assert_eq!(loaded.requests[0].folder, Some(sub));
    assert_eq!(loaded.requests[0].draft.url, "https://api.test/a2");
}

/// F3：保存对话框在用户关闭 Tab 之后才确认——`finish_save` 必须是 no-op，
/// 不能凭空写出请求文件，也不能复活已随 close_tab 删除的草稿文件。
#[gpui_kit::test]
fn finish_save_on_closed_tab_is_noop(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    let tab = cx.read(|app| ws.read(app).tab_at(1));
    let tab_id = cx.read(|app| tab.read(app).id);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(1, window, cx)));

    let result = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "x".into(), None, cx)
        })
    });
    assert!(result.is_none());
    assert!(store.flush());
    assert_eq!(request_files(&store), 0);
    assert!(read_draft(&store, tab_id).is_none());
}

#[gpui_kit::test]
fn save_active_overwrites_existing_without_prompt(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/v1", cx);
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "接口".into(), None, cx)
            })
        })
        .unwrap();
    // 真实时钟前进，让 updated_at 可区分
    std::thread::sleep(Duration::from_millis(2));
    change_url(&tab, "https://api.test/v2", cx);
    cx.read(|app| assert!(tab.read(app).dirty));

    // 已有 saved_id：直接覆盖，不弹对话框（测试窗口没有 Root，若弹窗会 panic）
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.save_active(window, cx)));
    assert!(store.flush());
    assert_eq!(request_files(&store), 1);
    let req = read_request(&store, id).unwrap();
    assert_eq!(req.name, "接口");
    assert_eq!(req.draft.url, "https://api.test/v2");
    assert!(req.updated_at > req.created_at);
    cx.read(|app| {
        assert!(!tab.read(app).dirty);
        assert_eq!(ws.read(app).saved()[0].id, id);
    });
}

#[gpui_kit::test]
fn empty_name_falls_back_to_tab_title(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/users/42", cx);
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "   ".into(), None, cx)
            })
        })
        .unwrap();
    assert!(store.flush());
    assert_eq!(read_request(&store, id).unwrap().name, "/users/42");
}

#[gpui_kit::test]
fn open_saved_opens_tab_then_focuses_existing(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/items/7", cx);
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "条目".into(), None, cx)
            })
        })
        .unwrap();
    // 关掉这个 Tab（自动补一个空 Tab），再从侧栏打开
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(0, window, cx)));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_saved(id, window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 2);
        assert_eq!(ws.active_index(), 1);
        let t = ws.active_tab();
        let t = t.read(app);
        assert_eq!(t.saved_id, Some(id));
        assert_eq!(t.title(app).as_ref(), "条目");
        assert_eq!(t.url.read(app).value().as_ref(), "https://api.test/items/7");
        assert!(!t.dirty);
    });
    // 再次打开同一条：聚焦已有 Tab，不新建
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.activate(0, window, cx);
            ws.open_saved(id, window, cx);
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 2);
        assert_eq!(ws.active_index(), 1);
    });
    // 打开的 Tab 的草稿记录了来源
    let opened = cx.read(|app| ws.read(app).active_tab().read(app).id);
    assert!(store.flush());
    assert_eq!(read_draft(&store, opened).unwrap().saved_id, Some(id));
    // 不存在的 id：no-op
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_saved(Ulid::generate(), window, cx)));
    cx.read(|app| assert_eq!(ws.read(app).tab_count(), 2));
}

#[gpui_kit::test]
fn open_template_prefills_a_new_tab(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let template = crate::templates::find("openai-chat-vision").unwrap();
    let expected = template.draft();

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_template("openai-chat-vision", window, cx)
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 2, "模板开在新 Tab 里，不覆盖原有的");
        let t = ws.active_tab();
        let t = t.read(app);
        let draft = t.draft(app);
        assert_eq!(draft.method, Method::Post);
        assert_eq!(draft.url, expected.url);
        assert_eq!(draft.headers.len(), expected.headers.len());
        assert!(
            draft
                .headers
                .iter()
                .any(|h| h.key == "Authorization" && h.value == "Bearer YOUR_API_KEY")
        );
        match (&draft.body, &expected.body) {
            (
                BodyKind::Raw { format, text },
                BodyKind::Raw {
                    text: expected_text,
                    ..
                },
            ) => {
                assert_eq!(*format, RawFormat::Json);
                assert_eq!(text, expected_text, "请求体应原样进编辑器");
            }
            (other, _) => panic!("期望 Raw JSON，实际 {other:?}"),
        }
        // 模板产出的是全新未保存请求；标题走 URL 末段，saved_name 只属于真保存过的
        assert!(t.saved_id.is_none());
        assert!(t.saved_name.is_none());
        assert!(t.dirty);
        assert_eq!(t.title(app).as_ref(), "/v1/chat/completions");
    });

    // 同一个模板允许再开一份（不像 open_saved 那样聚焦已有 Tab）
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_template("openai-chat-vision", window, cx)
        })
    });
    cx.read(|app| assert_eq!(ws.read(app).tab_count(), 3));

    // 不存在的 id：no-op
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_template("nope", window, cx)));
    cx.read(|app| assert_eq!(ws.read(app).tab_count(), 3));
}

#[gpui_kit::test]
fn open_feature_and_protocol_templates_focus_section_and_kind(cx: &mut TestAppContext) {
    use getcat_core::model::RequestKind;

    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    let open = |ws: &Entity<Workspace>, id: &'static str, cx: &mut VisualTestContext| {
        cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_template(id, window, cx)));
        cx.read(|app| {
            let tab = ws.read(app).active_tab().clone();
            let t = tab.read(app);
            (t.request_section, t.draft(app))
        })
    };

    let (sec, draft) = open(&ws, "feature-jsonc-body", cx);
    assert_eq!(sec, RequestSection::Body);
    match draft.body {
        BodyKind::Raw { format, text } => {
            assert_eq!(format, RawFormat::Json);
            assert!(text.contains("//"));
            assert!(text.contains('#'));
        }
        other => panic!("expected Raw JSONC body, got {other:?}"),
    }

    let (sec, draft) = open(&ws, "feature-js-scripts", cx);
    assert_eq!(sec, RequestSection::Scripts);
    assert!(draft.pre_script.is_active());
    assert!(draft.post_script.is_active());

    let (sec, draft) = open(&ws, "feature-pre-post-ops", cx);
    assert_eq!(sec, RequestSection::Ops);
    assert!(!draft.pre_ops.is_empty());
    assert!(!draft.post_ops.is_empty());

    let (sec, draft) = open(&ws, "feature-auth-bearer", cx);
    assert_eq!(sec, RequestSection::Auth);
    assert!(matches!(draft.auth, AuthConfig::Bearer { .. }));

    let (_, draft) = open(&ws, "mcp-native-streamable", cx);
    assert_eq!(draft.resolved_kind(), RequestKind::Mcp);

    let (_, draft) = open(&ws, "rt-websocket-echo", cx);
    assert_eq!(draft.resolved_kind(), RequestKind::WebSocket);
    assert_eq!(draft.ws_messages.len(), 4);

    let (_, draft) = open(&ws, "api-grpc-unary", cx);
    assert_eq!(draft.resolved_kind(), RequestKind::Grpc);
    assert_eq!(draft.grpc.service, "helloworld.Greeter");

    let (_, draft) = open(&ws, "rt-mqtt-pubsub", cx);
    assert_eq!(draft.resolved_kind(), RequestKind::Mqtt);
    assert!(!draft.mqtt.subscriptions.is_empty());

    let (_, draft) = open(&ws, "net-diagnostics", cx);
    assert_eq!(draft.resolved_kind(), RequestKind::Diagnostics);

    let (_, draft) = open(&ws, "net-stun-turn", cx);
    assert_eq!(draft.resolved_kind(), RequestKind::StunTurn);

    let (_, draft) = open(&ws, "rt-webrtc-datachannel", cx);
    assert_eq!(draft.resolved_kind(), RequestKind::WebRtc);
}

#[gpui_kit::test]
fn templates_panel_search_filter_collapse_and_draws(cx: &mut TestAppContext) {
    use crate::templates::TemplateCategory;

    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section(SidebarSection::Templates, cx)
        })
    });
    cx.update(|window, cx| window.blur(cx));

    // Default width draw
    let ws_el = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        ws_el.into_any_element()
    });
    let viewport = cx
        .debug_bounds("templates-viewport")
        .expect("templates viewport should render");
    let card = cx
        .debug_bounds("template-card-feature-jsonc-body")
        .expect("first template card should render");
    assert!(
        card.left() >= viewport.left() + px(7.),
        "card left {:?} should respect left padding inside viewport {:?}",
        card.left(),
        viewport.left()
    );
    assert!(
        card.right() <= viewport.right() - px(15.),
        "card right {:?} should clear the 16 px scrollbar inside viewport {:?}",
        card.right(),
        viewport.right()
    );

    // Narrow viewport draw
    let ws_el = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(900.), px(700.)), |_, _| {
        ws_el.into_any_element()
    });
    let viewport = cx
        .debug_bounds("templates-viewport")
        .expect("narrow templates viewport should render");
    let card = cx
        .debug_bounds("template-card-feature-jsonc-body")
        .expect("narrow template card should render");
    assert!(
        card.right() <= viewport.right() - px(15.),
        "narrow card right {:?} should still clear scrollbar inside viewport {:?}",
        card.right(),
        viewport.right()
    );

    // Toggle category collapse and redraw
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.toggle_template_category(TemplateCategory::Features, cx);
        })
    });
    cx.read(|app| {
        assert!(
            ws.read(app)
                .is_template_category_collapsed(TemplateCategory::Features)
        );
    });
    let ws_el = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        ws_el.into_any_element()
    });

    // Category filter chip selection & toggle back to None
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_templates_category(Some(TemplateCategory::Realtime), cx);
        })
    });
    cx.read(|app| {
        assert_eq!(
            ws.read(app).templates_category(),
            Some(TemplateCategory::Realtime)
        );
    });
    let ws_el = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        ws_el.into_any_element()
    });

    // Search query matching no templates -> empty state renders cleanly
    cx.update(|window, cx| {
        let search = ws.read(cx).templates_search.clone();
        search.update(cx, |s, cx| s.set_value("zzzz-no-match", window, cx));
    });
    let ws_el = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        ws_el.into_any_element()
    });

    // Clear filters restores full catalog
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.clear_templates_filter(window, cx)));
    cx.read(|app| {
        assert!(ws.read(app).templates_category().is_none());
        assert!(ws.read(app).templates_query(app).is_empty());
    });
}

#[gpui_kit::test]
fn duplicate_active_copies_content_next_to_the_source(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    // 攒出 [空, 模板, 空] 三个 Tab：复制中间那个，插入位置才看得出来
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_template("openai-chat-vision", window, cx);
            ws.new_tab(window, cx);
            ws.activate(1, window, cx);
        })
    });

    // 给源挂上 saved_id，才测得出副本没有继承它
    let source = cx.read(|app| ws.read(app).tab_at(1));
    let saved_id = Ulid::generate();
    cx.update(|_, cx| {
        source.update(cx, |t, _| {
            t.saved_id = Some(saved_id);
            t.dirty = false;
        })
    });
    let (source_draft, source_id) = cx.read(|app| {
        let t = source.read(app);
        (t.draft(app), t.id)
    });

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.duplicate_active(window, cx)));

    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 4);
        // 副本紧跟在源右边，而不是被追加到末尾
        assert_eq!(ws.active_index(), 2);
        let copy = ws.tab_at(2);
        let copy = copy.read(app);
        assert_eq!(copy.draft(app), source_draft, "填过的内容要原样带过来");
        // 副本是全新的未保存请求：继承 saved_id 的话两个 Tab 会互相覆盖对方的保存
        assert!(copy.saved_id.is_none());
        assert!(copy.dirty);
        assert_ne!(copy.id, source_id, "草稿文件名必须是新的，不能共用");
        // 源本身不受影响
        let src = ws.tab_at(1);
        let src = src.read(app);
        assert_eq!(src.saved_id, Some(saved_id));
        assert!(!src.dirty);
    });
}

#[gpui_kit::test]
fn duplicate_active_on_the_last_tab_appends(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    // 只有一个 Tab 时「插到源右边」就是末尾，不该把下标算错
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.duplicate_active(window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!((ws.tab_count(), ws.active_index()), (2, 1));
    });
}

#[gpui_kit::test]
fn template_panel_switches_and_draws(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    // 图标栏点「模板」：展开面板并切过去
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section(SidebarSection::Templates, cx)
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.sidebar_section(), SidebarSection::Templates);
        assert!(!ws.sidebar_collapsed());
    });

    // 真正绘制一帧：模板行是手工平铺的，element id 冲突或借用错误只有在布局时才暴露。
    // blur 的原因同 sidebar_lists_newest_first_and_draws_rows。
    cx.update(|window, cx| window.blur(cx));
    let ws_element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        ws_element.into_any_element()
    });

    // 再点同一个图标：收起
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section(SidebarSection::Templates, cx)
        })
    });
    cx.read(|app| assert!(ws.read(app).sidebar_collapsed()));
}

/// 标签多到溢出时，标签栏要多渲染箭头、溢出菜单和末尾占位。这些都只在真实布局
/// 阶段才组装，`cargo check` 抓不到 element id 冲突之类的问题，所以画一帧。
#[gpui_kit::test]
fn tab_bar_draws_with_many_tabs(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    for _ in 0..12 {
        cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    }
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 13);
        assert_eq!(ws.active_index(), 12, "新建后激活最后一个");
    });

    // blur 的原因同 sidebar_lists_newest_first_and_draws_rows
    cx.update(|window, cx| window.blur(cx));
    let ws_element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
        ws_element.into_any_element()
    });

    // 画过一帧后布局才算出溢出量，这时箭头才有意义
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.step_tabs(1, cx);
            ws.step_tabs(-1, cx);
            // 反复滚到头也不该把偏移推出边界
            for _ in 0..20 {
                ws.step_tabs(-1, cx);
            }
        })
    });
    cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
        ws.clone().into_any_element()
    });
}

/// 图标栏的 Button id 用 `section as usize`，面板切换也按数组下标走：
/// `ALL` 的顺序一旦与变体声明顺序错开，点第二个图标会展开第一个面板。
#[test]
fn sidebar_sections_are_indexed_by_discriminant() {
    for (ix, section) in SidebarSection::ALL.iter().enumerate() {
        assert_eq!(*section as usize, ix, "ALL[{ix}] 与判别值对不上");
    }
}

/// 右侧图标栏同理：Button id 用 `section as usize`，顺序错开就会点错功能。
#[test]
fn tool_sections_are_indexed_by_discriminant() {
    for (ix, section) in ToolSection::ALL.iter().enumerate() {
        assert_eq!(*section as usize, ix, "ALL[{ix}] 与判别值对不上");
    }
}

/// 抽屉里的代码来自**当前** Tab：切了 Tab 再打开，看到的必须是新那条请求。
#[gpui_kit::test]
fn code_sheet_generates_from_the_active_tab(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    let first = cx.read(|app| ws.read(app).active_tab());
    change_url(&first, "https://api.test/v1/first", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    let code = cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .clone()
    });
    assert!(
        code.contains("curl -X GET 'https://api.test/v1/first'"),
        "{code}"
    );
    assert!(cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .error()
            .is_none()
    }));

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    let second = cx.read(|app| ws.read(app).active_tab());
    change_url(&second, "https://api.test/v2/second", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    let code = cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .clone()
    });
    assert!(code.contains("https://api.test/v2/second"), "{code}");
    assert!(
        !code.contains("v1/first"),
        "还留着上一个 Tab 的内容：{code}"
    );
}

/// 切换生成目标要重新生成，而不是把旧代码留在编辑器里。
#[gpui_kit::test]
fn switching_the_target_regenerates_the_code(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/ping", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    assert!(cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .starts_with("curl")
    }));

    cx.update(|window, cx| {
        ws.read(cx)
            .code_sheet
            .as_ref()
            .unwrap()
            .clone()
            .update(cx, |sheet, cx| {
                sheet.set_target_for_test(CodeTarget::PythonRequests, window, cx)
            })
    });
    let code = cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .clone()
    });
    assert!(code.starts_with("import requests"), "{code}");
    assert_eq!(
        cx.read(|app| ws.read(app).code_sheet.as_ref().unwrap().read(app).target()),
        CodeTarget::PythonRequests
    );
}

/// 抽屉正文必须是**能独立渲染的实体**。
///
/// 它由 `Sheet` 的 builder 在 `Workspace::render` 内部渲染；一旦有人把它改回
/// `Workspace` 上的 render 方法（builder 里 `workspace.update(...)`），运行时就会
/// 二次借用 Workspace 而 panic「cannot update Workspace while it is already being
/// updated」，表现为点一下右侧图标栏就闪退。
///
/// 真实的 `Root` 窗口在测试里建不起来（`Root::new` 要装 macOS hit-test 转发器，
/// 需要真实 NSView），所以这里钉的是结构：CodeSheet 自己就是 `Render`，
/// 单独画一帧不碰 Workspace。改回去会直接编译失败。
#[gpui_kit::test]
fn code_sheet_renders_without_touching_the_workspace(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/ping", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));

    let sheet = cx.read(|app| ws.read(app).code_sheet.as_ref().unwrap().clone());
    cx.update(|window, cx| window.blur(cx));
    // Workspace 同时被自己的 render 借着，抽屉照样画得出来——这正是修复的要点
    cx.draw(point(px(0.), px(0.)), size(px(560.), px(700.)), |_, _| {
        sheet.clone().into_any_element()
    });
    cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
        ws.clone().into_any_element()
    });
}

/// URL 还没填就打开抽屉：给一段占位骨架，而不是一条红字。
/// 新建 Tab 本来就是空 URL，报错会让人以为是自己弄坏了什么。
#[gpui_kit::test]
fn an_unfilled_url_shows_a_placeholder_skeleton(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    cx.read(|app| {
        let sheet = ws.read(app).code_sheet.as_ref().unwrap().read(app);
        assert!(sheet.error().is_none(), "空 URL 不该报错");
        assert!(sheet.text().contains(PLACEHOLDER_URL), "{}", sheet.text());
    });
}

/// 但真填错了还是要报出来——那不是「还没填」，是需要用户去改。
#[gpui_kit::test]
fn a_malformed_url_still_shows_the_error(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "ftp://files.example.com", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    cx.read(|app| {
        let sheet = ws.read(app).code_sheet.as_ref().unwrap().read(app);
        assert!(matches!(sheet.error(), Some(RequestError::InvalidUrl(_))));
        assert!(sheet.text().is_empty(), "报错时不该留着上一次的代码");
    });
}

/// 默认请求头的开关是全局设置，抽屉每次生成都现取。
#[gpui_kit::test]
fn disabling_a_default_header_shows_up_in_the_generated_code(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/ping", cx);

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    assert!(cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .contains("User-Agent")
    }));

    cx.update(|_, cx| {
        settings::update(cx, |s| {
            s.request.disabled_default_headers = vec!["user-agent".into()]
        })
    });
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    let code = cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .clone()
    });
    assert!(!code.contains("User-Agent"), "{code}");
    assert!(code.contains("Accept"), "其余默认头还在：{code}");
}

/// 生成的 curl 必须等于真正发出去的请求：变量已展开，但不执行前置操作。
#[gpui_kit::test]
fn code_sheet_uses_resolved_variables_without_running_pre_ops(cx: &mut TestAppContext) {
    let cx = init(cx);
    cx.update(|_, app| {
        variables::update(app, |s| s.globals.push(Variable::new("host", "api.test")))
    });
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://{{host}}/v1", cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_ops.update(cx, |o, cx| {
                o.set_pre_ops(
                    &[PreOp {
                        enabled: true,
                        kind: PreOpKind::SetVariable {
                            scope: VarScope::Global,
                            key: "side_effect".into(),
                            value: "1".into(),
                        },
                    }],
                    window,
                    cx,
                )
            });
        })
    });
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    let code = cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .clone()
    });
    assert!(code.contains("'https://api.test/v1'"), "{code}");
    cx.read(|app| {
        assert!(
            variables::variables(app)
                .globals
                .iter()
                .all(|v| v.key != "side_effect")
        )
    });
}

/// 抽屉：编辑表格写回对应作用域；导入 environment 建新环境、导入 globals 合并；导出能被 parse 读回。
#[gpui_kit::test]
fn variables_sheet_edits_import_and_export(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let sheet = cx.update(|window, cx| cx.new(|cx| VariablesSheet::new(window, cx)));
    // 全局页：表格改动 → 写回
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.load(SheetScope::Global, None, window, cx);
            s.table().update(cx, |t, cx| {
                t.set_variables(&[Variable::new("host", "h")], window, cx)
            });
            s.commit_table_for_test(cx);
        })
    });
    cx.read(|app| assert_eq!(variables::variables(app).globals[0].value, "h"));
    // 抽屉开着时后台写入变量（模拟响应到达后的提取）：表格跟上，之后的编辑不会把它抹掉
    cx.update(|_, app| variables::update(app, |s| s.globals.push(Variable::new("token", "T"))));
    cx.run_until_parked();
    cx.read(|app| {
        let keys: Vec<String> = sheet
            .read(app)
            .table()
            .read(app)
            .variables(app)
            .into_iter()
            .map(|v| v.key)
            .collect();
        assert_eq!(keys, vec!["host".to_string(), "token".to_string()]);
    });
    cx.update(|_, cx| sheet.update(cx, |s, cx| s.commit_table_for_test(cx)));
    cx.read(|app| {
        assert!(
            variables::variables(app)
                .globals
                .iter()
                .any(|v| v.key == "token" && v.value == "T")
        )
    });
    // 导入 environment → 新环境并激活
    let n = cx
        .update(|window, cx| {
            sheet.update(cx, |s, cx| {
                s.import_from_text(
                    r#"{"name":"Dev","values":[{"key":"code","value":"200","type":"secret"}],"_postman_variable_scope":"environment"}"#,
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    assert_eq!(n, 1);
    cx.read(|app| {
        let sets = variables::variables(app);
        assert_eq!(sets.environments[0].name, "Dev");
        assert!(sets.environments[0].variables[0].secret);
        assert_eq!(sets.active_environment, Some(sets.environments[0].id));
    });
    // 再导一次同名：名字加后缀
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.import_from_text(r#"{"name":"Dev","values":[]}"#, window, cx)
        })
    })
    .unwrap();
    cx.read(|app| assert_eq!(variables::variables(app).environments[1].name, "Dev 2"));
    // 导入 globals：合并、同 key 覆盖
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.import_from_text(
                r#"{"values":[{"key":"host","value":"new"},{"key":"x","value":"1"}],"_postman_variable_scope":"globals"}"#,
                window,
                cx,
            )
        })
    })
    .unwrap();
    cx.read(|app| {
        let g = &variables::variables(app).globals;
        assert_eq!(g.len(), 3);
        assert_eq!(g.iter().find(|v| v.key == "host").unwrap().value, "new");
    });
    // 导出环境页：打开时定位到激活环境（刚导入的 Dev 2），经下拉切回 Dev 再导出
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.load(SheetScope::Environment, None, window, cx)
        })
    });
    let (name, _) = cx.read(|app| sheet.read(app).export_text(app)).unwrap();
    assert_eq!(name, "Dev_2.postman_environment.json");
    let env_select = cx.read(|app| sheet.read(app).env_select().clone());
    pick_select(cx, &env_select, 0);
    cx.run_until_parked();
    let (name, text) = cx.read(|app| sheet.read(app).export_text(app)).unwrap();
    assert!(name.ends_with(".postman_environment.json"), "{name}");
    let parsed = getcat_core::postman_env::parse(&text).unwrap();
    assert_eq!(parsed.name, "Dev");
    assert_eq!(parsed.variables[0].key, "code");
    assert!(parsed.variables[0].secret);
    // 文件夹页没有 Postman 对应格式，不导出
    cx.update(|_, cx| collections::update(cx, |c| c.folders.push(Folder::new("api", None))));
    cx.update(|window, cx| sheet.update(cx, |s, cx| s.load(SheetScope::Folder, None, window, cx)));
    assert!(cx.read(|app| sheet.read(app).export_text(app)).is_none());
    // 坏文件报错，不改变量
    let before = cx.read(|app| variables::variables(app).clone());
    let err = cx.update(|window, cx| sheet.update(cx, |s, cx| s.import_from_text("{", window, cx)));
    assert!(err.is_err());
    cx.read(|app| assert_eq!(*variables::variables(app), before));
    assert!(store.flush());
}

/// 文件对话框路径：读文件与解析都在后台线程，结果回到抽屉；文件不对 / 读不出来时提示翻译过的原因；
/// 导出写出的文件能被 parse 读回。
#[gpui_kit::test]
fn variables_sheet_imports_and_exports_through_file_dialogs(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let (cx, _store, dir) = init_with_store(cx);
    let sheet = cx.update(|window, cx| cx.new(|cx| VariablesSheet::new(window, cx)));
    cx.update(|window, cx| sheet.update(cx, |s, cx| s.load(SheetScope::Global, None, window, cx)));
    let good = dir.path().join("dev.postman_environment.json");
    std::fs::write(
        &good,
        r#"{"name":"Dev","values":[{"key":"code","value":"200","type":"secret"}]}"#,
    )
    .unwrap();
    let collection = dir.path().join("collection.json");
    std::fs::write(&collection, r#"{"info":{"name":"not an environment"}}"#).unwrap();
    let import = |cx: &mut VisualTestContext, path: PathBuf| {
        cx.update(|window, cx| sheet.update(cx, |s, cx| s.import_file_for_test(window, cx)));
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(move |_| Some(vec![path]));
    };
    let notice_is = |cx: &mut VisualTestContext, pred: &dyn Fn(&str) -> bool| {
        cx.read(|app| sheet.read(app).notice_text().is_some_and(|t| pred(&t)))
    };

    import(cx, good);
    wait_until(cx, |cx| notice_is(cx, &|t| t == "Variables imported: 1"));
    cx.read(|app| {
        let sets = variables::variables(app);
        assert_eq!(sets.environments[0].name, "Dev");
        assert!(sets.environments[0].variables[0].secret);
    });

    // 不是 environment 的 JSON：原因走翻译，不漏 core 的英文 Display
    import(cx, collection);
    wait_until(cx, |cx| {
        notice_is(cx, &|t| {
            t == "This file isn't a Postman environment or globals export"
        })
    });
    // 读不出来：io 原话保留在 import_failed 里
    import(cx, dir.path().join("missing.json"));
    wait_until(cx, |cx| {
        notice_is(cx, &|t| t.starts_with("Import failed: "))
    });
    cx.read(|app| assert_eq!(variables::variables(app).environments.len(), 1));

    // 导出当前页（导入后抽屉停在 Dev 环境页）
    let dest = dir.path().join("out.postman_environment.json");
    cx.update(|window, cx| sheet.update(cx, |s, cx| s.export_file_for_test(window, cx)));
    assert!(cx.did_prompt_for_new_path());
    let chosen = dest.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    wait_until(cx, |cx| notice_is(cx, &|t| t.starts_with("Exported to ")));
    let parsed = getcat_core::postman_env::parse(&std::fs::read_to_string(&dest).unwrap()).unwrap();
    assert_eq!(parsed.name, "Dev");
    assert!(parsed.variables[0].secret);
}

/// 抽屉：下拉切环境换表；改名边打字边写回，观察者不会把输入框重置（尾随空格不被吃掉）；
/// 文件夹页写回该文件夹，清空后不留空条目。
#[gpui_kit::test]
fn variables_sheet_switches_renames_and_edits_folder_vars(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let api = Folder::new("api", None);
    let orphan = Folder::new("orphan", None);
    let (api_id, orphan_id) = (api.id, orphan.id);
    cx.update(|_, app| collections::update(app, |c| c.folders = vec![api, orphan]));
    cx.update(|_, app| {
        variables::update(app, |s| {
            let mut a = Environment::new("A");
            a.variables.push(Variable::new("k", "a"));
            let mut b = Environment::new("B");
            b.variables.push(Variable::new("k", "b"));
            s.active_environment = Some(b.id);
            s.environments = vec![a, b];
            s.folders.insert(orphan_id, vec![Variable::new("g", "1")]);
        })
    });
    let sheet = cx.update(|window, cx| cx.new(|cx| VariablesSheet::new(window, cx)));
    let table_values = |cx: &mut VisualTestContext| {
        cx.read(|app| {
            sheet
                .read(app)
                .table()
                .read(app)
                .variables(app)
                .into_iter()
                .map(|v| (v.key, v.value))
                .collect::<Vec<_>>()
        })
    };
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.load(SheetScope::Environment, None, window, cx)
        })
    });
    // 默认定位到激活环境
    assert_eq!(table_values(cx), vec![("k".to_string(), "b".to_string())]);
    let env_select = cx.read(|app| sheet.read(app).env_select().clone());
    pick_select(cx, &env_select, 0);
    cx.run_until_parked();
    assert_eq!(table_values(cx), vec![("k".to_string(), "a".to_string())]);

    // 真实写回路径：表格自己发 `Changed`，经抽屉的订阅写回当前环境（不走 commit_table_for_test）
    let table = cx.read(|app| sheet.read(app).table().clone());
    cx.update(|window, cx| table.update(cx, |t, cx| t.set_row_secret(0, true, window, cx)));
    cx.run_until_parked();
    cx.read(|app| {
        let sets = variables::variables(app);
        assert!(
            sets.environments[0].variables[0].secret,
            "选中的环境 A 被写回"
        );
        assert!(
            !sets.environments[1].variables[0].secret,
            "激活环境 B 不受影响"
        );
    });

    // 改名：中间态 "Alpha " 存为 "Alpha"，但输入框里的尾随空格保留，接着打字不受影响
    let name_input = cx.read(|app| sheet.read(app).env_name().clone());
    type_input(cx, &name_input, "Alpha ");
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(variables::variables(app).environments[0].name, "Alpha");
        assert_eq!(name_input.read(app).value().as_ref(), "Alpha ");
    });
    type_input(cx, &name_input, "Alpha 2");
    cx.run_until_parked();
    cx.read(|app| {
        let sets = variables::variables(app);
        assert_eq!(sets.environments[0].name, "Alpha 2");
        // 改名不动激活状态
        assert_eq!(sets.active_environment, Some(sets.environments[1].id));
    });
    // 激活当前选中的环境
    cx.update(|_, cx| sheet.update(cx, |s, cx| s.activate_env_for_test(cx)));
    cx.read(|app| {
        let sets = variables::variables(app);
        assert_eq!(sets.active_environment, Some(sets.environments[0].id));
    });

    // 文件夹页：定位到给定文件夹，改动写回该文件夹
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.load(SheetScope::Folder, Some(orphan_id), window, cx)
        })
    });
    assert_eq!(table_values(cx), vec![("g".to_string(), "1".to_string())]);
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.table().update(cx, |t, cx| {
                t.set_variables(&[Variable::new("g", "2")], window, cx)
            });
            s.commit_table_for_test(cx);
        })
    });
    cx.read(|app| {
        assert_eq!(
            variables::variables(app).folder_vars(orphan_id)[0].value,
            "2"
        )
    });
    // 切到另一个文件夹再清空：不留空条目
    let folder_select = cx.read(|app| sheet.read(app).folder_select().clone());
    pick_select(cx, &folder_select, 0);
    cx.run_until_parked();
    assert!(table_values(cx).is_empty());
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.table().update(cx, |t, cx| {
                t.set_variables(&[Variable::new("x", "1")], window, cx)
            });
            s.commit_table_for_test(cx);
            s.table()
                .update(cx, |t, cx| t.set_variables(&[], window, cx));
            s.commit_table_for_test(cx);
        })
    });
    cx.read(|app| assert!(!variables::variables(app).folders.contains_key(&api_id)));
    assert!(store.flush());
}

/// 文件夹页的候选跟着全局文件夹树走：抽屉开着时新建 / 删除文件夹，下拉随之更新。
#[gpui_kit::test]
fn variables_sheet_folder_candidates_follow_the_tree(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let a = Folder::new("A", None);
    let b = Folder::new("B", Some(a.id));
    let (aid, bid) = (a.id, b.id);
    cx.update(|_, app| collections::update(app, |c| c.folders = vec![a, b]));
    let sheet = cx.update(|window, cx| cx.new(|cx| VariablesSheet::new(window, cx)));
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.load(SheetScope::Folder, Some(bid), window, cx)
        })
    });
    cx.read(|app| assert_eq!(sheet.read(app).folder_for_test(), Some(bid)));
    cx.update(|_, app| collections::update(app, |c| c.folders.retain(|f| f.id != bid)));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(
            sheet.read(app).folder_for_test(),
            Some(aid),
            "删掉的文件夹回落到第一个"
        )
    });
}

/// 真实 `Root` 窗口里走一遍：图标栏打开抽屉 → 抽屉上弹删除确认 → 整窗画帧 → 确认删除 → 再点图标收起。
/// Sheet / Dialog 的 builder 都在 `Workspace::render` 内部每帧执行，谁在里面碰宿主，画帧时就会
/// 二次借用 panic（「点一下就闪退」）。
#[gpui_kit::test]
fn variables_sheet_and_delete_dialog_draw_over_the_workspace(cx: &mut TestAppContext) {
    init_globals(cx);
    cx.update(|app| {
        variables::update(app, |s| {
            let dev = Environment::new("Dev");
            s.active_environment = Some(dev.id);
            s.environments = vec![dev, Environment::new("Prod")];
        })
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::new(window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot
        .borrow_mut()
        .take()
        .expect("workspace created inside the root view");
    let draw = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        })
    };

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::Variables, window, cx)
        })
    });
    draw(cx);
    cx.read(|app| assert_eq!(ws.read(app).open_tool(), Some(ToolSection::Variables)));

    let sheet = cx.read(|app| ws.read(app).variables_sheet.as_ref().unwrap().clone());
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.load(SheetScope::Environment, None, window, cx);
            s.confirm_delete_env_for_test(window, cx);
        })
    });
    draw(cx);
    cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        assert_eq!(
            ws.read(cx).open_tool(),
            Some(ToolSection::Variables),
            "确认框叠在抽屉上，不该把抽屉关掉"
        );
    });
    // 与按下确认键同一条路：对话框聚焦时派发 Confirm
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(gpui_kit::component::dialog::Confirm { secondary: false }),
            cx,
        )
    });
    cx.run_until_parked();
    draw(cx);
    cx.read(|app| {
        let sets = variables::variables(app);
        assert_eq!(sets.environments.len(), 1);
        assert_eq!(sets.environments[0].name, "Prod");
        assert_eq!(sets.active_environment, None, "删掉的是激活环境");
    });
    // 抽屉退到剩下的环境
    let (name, _) = cx.read(|app| sheet.read(app).export_text(app)).unwrap();
    assert_eq!(name, "Prod.postman_environment.json");

    // 再点一次同一个图标：收起
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::Variables, window, cx)
        })
    });
    draw(cx);
    cx.read(|app| assert_eq!(ws.read(app).open_tool(), None));
}

/// 右侧工具抽屉必须从右侧图标栏（#tool-rail）的左侧边弹出，绝不压住右侧栏；
/// 打开期间右侧栏始终可见可点（直接切工具、再点同图标收起），点左侧遮罩与按 Esc 也能收起并同步清除选中态。
#[gpui_kit::test]
fn tool_drawer_opens_left_of_tool_rail_and_keeps_rail_clickable(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    draw_window(cx);

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::CodeGen, window, cx)
        })
    });
    draw_window(cx);
    // 推进过 150 ms 滑入动画，断言最终落位紧贴右侧栏左侧边
    cx.executor().advance_clock(Duration::from_millis(200));
    draw_window(cx);

    cx.read(|app| assert_eq!(ws.read(app).open_tool(), Some(ToolSection::CodeGen)));
    let rail = cx
        .debug_bounds("tool-rail")
        .expect("抽屉打开时右侧栏仍须渲染");
    let drawer = cx
        .debug_bounds("tool-drawer")
        .expect("工具抽屉应当画了出来");
    assert!(rail.size.width > px(0.), "右侧栏宽度不能为 0");
    assert!(drawer.size.width > px(0.), "抽屉宽度不能为 0");
    assert!(
        (drawer.right() - rail.left()).abs() <= px(0.5),
        "抽屉右沿（{:?}）必须紧贴在右侧栏左沿（{:?}），不能盖住右侧栏",
        drawer.right(),
        rail.left()
    );

    // 抽屉打开期间点右侧栏第二个图标（ImportCurl），直接切换而不被遮罩挡住
    let second_tool_pt = point(rail.center().x, rail.top() + px(8. + 32. + 4. + 16.));
    cx.simulate_click(second_tool_pt, Modifiers::none());
    draw_window(cx);
    cx.read(|app| assert_eq!(ws.read(app).open_tool(), Some(ToolSection::ImportCurl)));

    // 再点同一个图标：收起抽屉并取消选中；退场期间不再拦截点击，动画完成后卸载
    cx.simulate_click(second_tool_pt, Modifiers::none());
    draw_window(cx);
    cx.read(|app| assert_eq!(ws.read(app).open_tool(), None));
    cx.executor().advance_clock(Duration::from_millis(200));
    draw_window(cx);
    assert!(cx.debug_bounds("tool-drawer").is_none());

    // 重新打开后点击抽屉左侧的遮罩区域：关闭抽屉并同步清空 open_tool
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::Cookies, window, cx)
        })
    });
    draw_window(cx);
    let drawer = cx.debug_bounds("tool-drawer").unwrap();
    let overlay_pt = point(drawer.left() - px(40.), drawer.center().y);
    cx.simulate_click(overlay_pt, Modifiers::none());
    draw_window(cx);
    cx.read(|app| assert_eq!(ws.read(app).open_tool(), None));
}

/// 抽屉正文与 CodeSheet 同一条约束：自己就是 `Render`，三个作用域页都能单独画出来。
#[gpui_kit::test]
fn variables_sheet_renders_every_scope_on_its_own(cx: &mut TestAppContext) {
    let cx = init(cx);
    cx.update(|_, app| {
        variables::update(app, |s| {
            s.environments.push(Environment::new("Dev"));
        })
    });
    let sheet = cx.update(|window, cx| cx.new(|cx| VariablesSheet::new(window, cx)));
    for (scope, with_folder) in [
        (SheetScope::Global, false),
        (SheetScope::Environment, false),
        (SheetScope::Folder, false),
        (SheetScope::Folder, true),
    ] {
        if with_folder {
            cx.update(|_, app| {
                collections::update(app, |c| c.folders.push(Folder::new("api", None)))
            });
        }
        cx.update(|window, cx| sheet.update(cx, |s, cx| s.load(scope, None, window, cx)));
        cx.draw(point(px(0.), px(0.)), size(px(640.), px(700.)), |_, _| {
            sheet.clone().into_any_element()
        });
    }
}

/// 断言操作的期望值（原文或已替换）。
fn assert_expected(op: &PostOp) -> &str {
    match &op.kind {
        PostOpKind::Assert { expected, .. } => expected,
        other => panic!("not an assert op: {other:?}"),
    }
}

/// 保存 / 重开都带着操作列表，且存的是原文；重开后发送一次，草稿里仍是原文。
#[gpui_kit::test]
fn saved_requests_keep_ops_and_raw_placeholders(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://{{host}}/x", cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.post_ops.update(cx, |o, cx| {
                o.set_post_ops(
                    &[PostOp {
                        enabled: true,
                        kind: PostOpKind::Assert {
                            subject: ResponseSource::Status,
                            op: AssertOp::Equals,
                            expected: "{{code}}".into(),
                        },
                    }],
                    window,
                    cx,
                )
            });
        })
    });
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "x".into(), None, cx)
            })
        })
        .unwrap();
    assert!(store.flush());
    let saved = read_request(&store, id).unwrap();
    assert_eq!(saved.draft.url, "https://{{host}}/x");
    assert_eq!(saved.draft.post_ops.len(), 1);
    assert_eq!(assert_expected(&saved.draft.post_ops[0]), "{{code}}");
    // 重开：操作跟着回来
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.close_tab(0, window, cx);
            ws.open_saved(id, window, cx);
        })
    });
    let reopened = cx.read(|app| ws.read(app).active_tab());
    cx.read(|app| {
        let t = reopened.read(app);
        let post_ops = t.post_ops.read(app).post_ops(app);
        assert_eq!(post_ops.len(), 1);
        assert_eq!(assert_expected(&post_ops[0]), "{{code}}");
    });

    // 重开的 Tab 发送一次：host 指向拒绝连接的端口，code 有值
    let refused = refused_url();
    let host = refused
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string();
    cx.update(|_, app| {
        variables::update(app, |s| {
            s.globals.push(Variable::new("host", host));
            s.globals.push(Variable::new("code", "200"));
        })
    });
    cx.update(|window, cx| reopened.update(cx, |t, cx| t.send(window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| !reopened.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        let t = reopened.read(app);
        // 执行用的是替换后的期望值……
        match &t.response {
            ResponseState::Failed {
                ops: Some(report), ..
            } => assert_eq!(assert_expected(&report.post.results[0].0), "200"),
            _ => panic!("expected Failed with ops, got {:?}", t.response.error()),
        }
        // ……Tab 里仍是原文
        assert_eq!(assert_expected(&t.draft(app).post_ops[0]), "{{code}}");
    });
    // 草稿文件也是原文
    cx.update(|_, cx| reopened.update(cx, |t, cx| t.save_draft_now(cx)));
    assert!(store.flush());
    let tab_id = cx.read(|app| reopened.read(app).id);
    assert_eq!(
        assert_expected(&read_draft(&store, tab_id).unwrap().draft.post_ops[0]),
        "{{code}}"
    );
}

#[gpui_kit::test]
fn delete_saved_removes_file_and_detaches_tabs(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/gone", cx);
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "待删".into(), None, cx)
            })
        })
        .unwrap();
    assert!(store.flush());
    assert_eq!(request_files(&store), 1);

    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.delete_saved(id, cx)));
    assert!(store.flush());
    assert_eq!(request_files(&store), 0);
    cx.read(|app| {
        assert!(ws.read(app).saved().is_empty());
        let t = tab.read(app);
        assert_eq!(t.saved_id, None);
        assert!(t.saved_name.is_none());
        assert!(t.dirty, "tab content survives as an unsaved draft");
        assert_eq!(t.title(app).as_ref(), "/gone");
    });
    let tab_id = cx.read(|app| tab.read(app).id);
    assert_eq!(read_draft(&store, tab_id).unwrap().saved_id, None);
    // 删除不存在的 id 是 no-op
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.delete_saved(Ulid::generate(), cx)));
}

#[gpui_kit::test]
fn sidebar_lists_newest_first_and_draws_rows(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let first_tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&first_tab, "https://api.test/first", cx);
    let first = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(first_tab.clone(), "第一".into(), None, cx)
            })
        })
        .unwrap();
    // 真实时钟前进，保证 updated_at 不同
    std::thread::sleep(Duration::from_millis(2));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    let second_tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&second_tab, "https://api.test/second", cx);
    let second = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(second_tab.clone(), "第二".into(), None, cx)
            })
        })
        .unwrap();
    cx.read(|app| {
        let saved = ws.read(app).saved();
        let ids: Vec<Ulid> = saved.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![second, first]);
    });

    // 真正绘制一帧：侧栏 uniform_list 完成布局，内容高度 = 行高 × 2。
    // 侧栏默认收成图标栏（不画列表），先展开；
    // 再 blur：聚焦中的 Input 在渲染时会调用 macOS 的 set_text_content_type，
    // 而测试窗口没有真实平台窗口句柄（gpui TestWindow::window_handle 是 unimplemented!）。
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.toggle_sidebar(cx)));
    cx.update(|window, cx| window.blur(cx));
    let ws_element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        ws_element.into_any_element()
    });
    cx.read(|app| {
        let laid_out = ws
            .read(app)
            .saved_scroll()
            .0
            .borrow()
            .last_item_size
            .expect("saved list was laid out");
        assert_eq!(laid_out.contents.height, px(SAVED_ROW_HEIGHT * 2.));
    });
}

#[gpui_kit::test]
fn clear_response_resets_everything_including_the_editor(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    install_done(&tab, BodyStore::in_memory(&br#"{"a":1}"#[..]), cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.response_section = ResponseSection::Headers;
            t.notice = Some(Notice::NoResponse);
            t.unresolved_vars.insert("ghost".to_string());
            let before = t.generation;
            assert!(
                !t.response_editor()
                    .unwrap()
                    .read(cx)
                    .text()
                    .to_string()
                    .is_empty()
            );

            t.clear_response(window, cx);

            assert!(matches!(t.response, ResponseState::Idle));
            // Clearing response drops the lazy response editor so stale text cannot reappear.
            assert!(t.response_editor().is_none());
            assert_eq!(t.response_section, ResponseSection::Body);
            assert!(t.notice.is_none());
            // 未定义变量提示描述的是刚清掉的那份响应，一起清空
            assert!(t.unresolved_vars.is_empty());
            // generation 必须往前走，否则在途请求的回调还能把旧响应写回来
            assert_eq!(t.generation, before + 1);
        })
    });
    cx.run_until_parked();
}

/// 已经是空态时再点一次不该白白递增 generation——那会让一个正常在途的请求
/// 悄悄失效（此路径下 response 是 Idle，但重发刚起步时也短暂如此）。
#[gpui_kit::test]
fn clear_response_on_idle_is_a_no_op(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let before = t.generation;
            t.clear_response(window, cx);
            assert_eq!(t.generation, before);
        })
    });
}

#[gpui_kit::test]
fn find_in_response_focuses_the_editor_on_editor_tier(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    install_done(&tab, BodyStore::in_memory(&br#"{"a":1}"#[..]), cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.response_section = ResponseSection::Headers;
            t.find_in_response(window, cx);
            assert_eq!(t.response_section, ResponseSection::Body);
            assert!(
                t.response_editor()
                    .unwrap()
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window),
                "the read-only editor must take focus so its search panel can open"
            );
            assert!(t.notice.is_none());
        })
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn find_in_response_only_notices_on_virtual_tier(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let text: String = (0..EDITOR_MAX_LINES + 1)
        .map(|i| format!("line {i}\n"))
        .collect();
    let body = BodyStore::in_memory(text.as_bytes().to_vec());
    let view = ResponseView::prepare(meta("text/plain", body.len()), &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            t.find_in_response(window, cx);
            assert_eq!(t.notice, Some(Notice::VirtualSearch));
            assert!(t.response_editor().is_none());
        })
    });
}

#[gpui_kit::test]
fn find_in_response_without_a_response_notices(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.find_in_response(window, cx);
            assert_eq!(t.notice, Some(Notice::NoResponse));
        })
    });
}

/// 二进制响应连 raw 文档都不准备（`view.doc()` 是 None）：只提示，不抢焦点、不切回 Body。
#[gpui_kit::test]
fn find_in_response_on_a_binary_body_notices(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    install_done_with(
        &tab,
        "image/png",
        BodyStore::in_memory(&b"\x89PNG\0"[..]),
        cx,
    );
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.response_section = ResponseSection::Headers;
            t.find_in_response(window, cx);
            assert_eq!(t.notice, Some(Notice::BinarySearch));
            // 提前返回：既不切回 Body，也不把焦点交给（二进制用的）text 编辑器
            assert_eq!(t.response_section, ResponseSection::Headers);
            assert!(t.response_editor().is_none());
        })
    });
}

/// 空 Body 虽然被判为 A 档，但画的是「响应体为空」占位而非编辑器：只提示，不抢焦点。
#[gpui_kit::test]
fn find_in_response_on_an_empty_body_notices(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    install_done(&tab, BodyStore::in_memory(&b""[..]), cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.find_in_response(window, cx);
            assert_eq!(t.notice, Some(Notice::EmptyBodySearch));
            assert!(
                t.response_editor()
                    .is_none_or(|e| !e.read(cx).focus_handle(cx).is_focused(window))
            );
        })
    });
}

/// 两段式按钮直接指定方向，而不是翻转：重复点当前那一段不应有任何变化。
#[gpui_kit::test]
fn set_split_is_idempotent_for_the_current_direction(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.new_tab(window, cx);
            assert_eq!(ws.split(), SplitDirection::Horizontal);
            // 点「右侧」——已经是右侧，保持不变
            ws.set_split(SplitDirection::Horizontal, cx);
            assert_eq!(ws.split(), SplitDirection::Horizontal);
            assert_eq!(ws.tab_at(0).read(cx).split, SplitDirection::Horizontal);
            // 点「下方」
            ws.set_split(SplitDirection::Vertical, cx);
            assert_eq!(ws.split(), SplitDirection::Vertical);
            ws.set_split(SplitDirection::Vertical, cx);
            assert_eq!(ws.split(), SplitDirection::Vertical);
        })
    });
    assert!(store.flush());
    assert_eq!(
        read_workspace(&store).unwrap().split,
        SplitDirection::Vertical
    );
}

#[gpui_kit::test]
fn split_direction_applies_to_all_tabs_and_persists(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.new_tab(window, cx);
            // 默认左右分栏：响应区在右侧
            assert_eq!(ws.split(), SplitDirection::Horizontal);
            ws.set_split(SplitDirection::Vertical, cx);
            assert_eq!(ws.split(), SplitDirection::Vertical);
            assert_eq!(ws.tab_at(0).read(cx).split, SplitDirection::Vertical);
            assert_eq!(ws.tab_at(1).read(cx).split, SplitDirection::Vertical);
            // 切换后新建的 Tab 继承方向
            ws.new_tab(window, cx);
            assert_eq!(ws.tab_at(2).read(cx).split, SplitDirection::Vertical);
        })
    });
    assert!(store.flush());
    assert_eq!(
        read_workspace(&store).unwrap().split,
        SplitDirection::Vertical
    );
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.set_split(SplitDirection::Horizontal, cx)));
    assert!(store.flush());
    assert_eq!(
        read_workspace(&store).unwrap().split,
        SplitDirection::Horizontal
    );
    cx.read(|app| {
        assert_eq!(
            ws.read(app).tab_at(2).read(app).split,
            SplitDirection::Horizontal
        )
    });
}

#[gpui_kit::test]
fn workspace_draws_with_title_bar(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/users/1", cx);
    cx.read(|app| assert_eq!(ws.read(app).title_bar_subtitle(app).as_ref(), "/users/1"));
    // 整个 Workspace（含 TitleBar）在 TestPlatform 下能画出一帧：TitleBar 会查询 window_decorations /
    // is_fullscreen / window_controls，这些在测试窗口上都有实现或默认值。
    // 先 blur：聚焦中的 Input 渲染时会去拿真实平台窗口句柄（TestWindow 未实现），与
    // sidebar_lists_newest_first_and_draws_rows 同样的原因。
    cx.update(|window, cx| window.blur(cx));
    let ws_element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        ws_element.into_any_element()
    });
    // 新建的空 Tab 成为激活 Tab：副标题跟着变（测试进程的 locale 是 en）
    let _locale = crate::i18n::locale_test_lock();
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    cx.read(|app| assert_eq!(ws.read(app).title_bar_subtitle(app).as_ref(), "New request"));
}

/// 标签栏上每个标签都带 method 角标；多开几个把它画出来，确认 prefix 与
/// dirty 圆点合并后仍能布局（prefix 只能设一次，合并写错会丢圆点或 panic）。
#[gpui_kit::test]
fn tab_bar_with_method_badges_draws(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            // 六个标签：够触发溢出滚动与箭头按钮
            for _ in 0..5 {
                ws.new_tab(window, cx);
            }
            assert_eq!(ws.tab_count(), 6);
        })
    });
    // 其中一个标记为有改动：圆点要和角标并排，而不是互相覆盖
    let dirty_tab = cx.read(|app| ws.read(app).tab_at(2));
    cx.update(|_, cx| dirty_tab.update(cx, |t, cx| t.mark_dirty(cx)));

    cx.update(|window, cx| window.blur(cx));
    let element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
}

/// URL 栏：发送按钮在前、保存拆成「保存 + ∨」两半，输入框里还嵌了版本选择器。
/// 这些都是新加的元素，先确认整行能画出来。
#[gpui_kit::test]
fn url_bar_with_split_save_and_version_picker_draws(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    change_url(&tab, "https://api.test/users/1", cx);
    // 非默认版本：标签从「自动」换成协议名，宽度也跟着变
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.options.http_version = HttpVersionPref::Http2;
            cx.notify();
        })
    });

    cx.update(|window, cx| window.blur(cx));
    let element = tab.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
}

/// URL 栏未解析变量提示能正常渲染。
#[gpui_kit::test]
fn url_bar_unresolved_vars_warning_draws(cx: &mut TestAppContext) {
    let (tab, cx) = tab_in_root_window(cx);
    // 设置两个未解析变量
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.unresolved_vars.insert("var_a".to_string());
            t.unresolved_vars.insert("var_b".to_string());
            cx.notify();
        })
    });

    // 绘制一帧，确保不 panic
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        tab.clone().into_any_element()
    });
}

/// 「高级信息」只在响应完成后出现；证书体检有结论时上方挂横幅，证书一节能画出来。
#[gpui_kit::test]
fn advanced_tab_draws_certificate_with_banner(cx: &mut TestAppContext) {
    // 纯函数部分：还没有完成的响应时没有「高级信息」
    assert_eq!(
        ResponseSection::visible(false, false),
        vec![ResponseSection::Body, ResponseSection::Headers]
    );
    assert_eq!(
        ResponseSection::visible(true, false),
        vec![
            ResponseSection::Body,
            ResponseSection::Headers,
            ResponseSection::Advanced
        ]
    );

    let cx = init(cx);
    let tab = new_tab(cx);
    let body = BodyStore::in_memory(&b"{}"[..]);
    let mut m = meta("application/json", body.len());
    m.http_version = Some("HTTP/2".into());
    m.certificate = Some(Box::new(cert_info(vec![CertWarning::SelfSigned])));
    let view = ResponseView::prepare(m, &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.generation += 1;
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            // 切到证书页：横幅 + 字段表都要能画
            t.response_section = ResponseSection::Advanced;
            cx.notify();
        })
    });

    cx.update(|window, cx| window.blur(cx));
    let element = tab.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
}

/// 没有证书（明文 http）的响应停在「高级信息」上也要能画：连接一节 + 明文提示。
#[gpui_kit::test]
fn advanced_section_draws_without_a_certificate(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let body = BodyStore::in_memory(&b"{\"a\":1}"[..]);
    install_done(&tab, body, cx); // meta() 里 certificate 为 None
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.response_section = ResponseSection::Advanced;
            cx.notify();
        })
    });

    cx.update(|window, cx| window.blur(cx));
    let element = tab.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
}

/// 请求面板「操作」页签：两张操作表各带几行也要能画出来（此前从未被任何测试渲染过）。
#[gpui_kit::test]
fn request_pane_ops_tab_draws_with_rows(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.request_section = RequestSection::Ops;
            t.pre_ops.update(cx, |o, cx| {
                o.set_pre_ops(
                    &[
                        pre_set(VarScope::Global, "who", "cat"),
                        pre_set(VarScope::Environment, "req", "{{$timestamp}}"),
                    ],
                    window,
                    cx,
                )
            });
            t.post_ops.update(cx, |o, cx| {
                o.set_post_ops(
                    &[
                        extract_status("code"),
                        PostOp {
                            enabled: true,
                            kind: PostOpKind::Assert {
                                subject: ResponseSource::Status,
                                op: AssertOp::Equals,
                                expected: "200".into(),
                            },
                        },
                    ],
                    window,
                    cx,
                )
            });
            cx.notify();
        })
    });

    cx.update(|window, cx| window.blur(cx));
    let element = tab.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.request_section, RequestSection::Ops);
        assert_eq!(t.pre_ops.read(app).count(app), 2);
        assert_eq!(t.post_ops.read(app).count(app), 2);
    });
}

/// 响应面板「操作」页签、Done 分支：一条通过的提取（目标已标敏感，触发掩码分支）、
/// 一条失败的断言（`op_detail` + `mask_secrets` 分支）、一条因没有激活环境被跳过的
/// 前置行，三种行样式一起画出来。
#[gpui_kit::test]
fn response_pane_ops_tab_draws_done_report_with_masked_and_failed_rows(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    // 提前把 "token" 标成敏感值：后置提取写回时按 key 命中旧行，secret 标记保留
    // （`VariableSets::set_var` 的约定，见 core::model 测试）。
    cx.update(|_, app| {
        variables::update(app, |s| {
            s.globals.push(Variable {
                secret: true,
                ..Variable::new("token", "")
            })
        })
    });
    let (base, _rx) = echo_server(r#"{"data":{"token":"T"}}"#);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_ops.update(cx, |o, cx| {
                // 没有激活环境：这条前置行执行后落成跳过
                o.set_pre_ops(&[pre_set(VarScope::Environment, "req", "x")], window, cx)
            });
            t.post_ops.update(cx, |o, cx| {
                o.set_post_ops(
                    &[
                        PostOp {
                            enabled: true,
                            kind: PostOpKind::Extract {
                                scope: VarScope::Global,
                                key: "token".into(),
                                source: ResponseSource::JsonPath {
                                    path: "$.data.token".into(),
                                },
                            },
                        },
                        PostOp {
                            enabled: true,
                            kind: PostOpKind::Assert {
                                subject: ResponseSource::Status,
                                op: AssertOp::Equals,
                                expected: "201".into(),
                            },
                        },
                    ],
                    window,
                    cx,
                )
            });
        })
    });
    set_url_and_send(&tab, &base, cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.response_section = ResponseSection::Ops;
            cx.notify();
        })
    });

    cx.update(|window, cx| window.blur(cx));
    let element = tab.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
    cx.read(|app| {
        let t = tab.read(app);
        let ResponseState::Done {
            ops: Some(report), ..
        } = &t.response
        else {
            panic!(
                "expected Done with ops report, got {:?}",
                t.response.error()
            );
        };
        assert_eq!(
            report.pre[0].1,
            OpOutcome::Skipped(OpSkip::NoActiveEnvironment)
        );
        assert_eq!(report.post.results[0].1, OpOutcome::Passed);
        assert!(matches!(
            report.post.results[1].1,
            OpOutcome::Failed(OpFailure::Mismatch { .. })
        ));
    });
}

/// 响应面板「操作」页签、Failed 分支（非取消）：前置结果保留、后置操作全落成
/// 「请求失败，未执行」，这条渲染路径此前没有测试画过。
#[gpui_kit::test]
fn response_pane_ops_tab_draws_failed_report(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_ops.update(cx, |o, cx| {
                o.set_pre_ops(&[pre_set(VarScope::Global, "who", "cat")], window, cx)
            });
            t.post_ops.update(cx, |o, cx| {
                o.set_post_ops(&[extract_status("leak")], window, cx)
            });
        })
    });
    set_url_and_send(&tab, &refused_url(), cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.response_section = ResponseSection::Ops;
            cx.notify();
        })
    });

    cx.update(|window, cx| window.blur(cx));
    let element = tab.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            matches!(t.response, ResponseState::Failed { ops: Some(_), .. }),
            "{:?}",
            t.response.error()
        );
    });
}

/// 变量表：`secret_capable` 打开时锁按钮与掩码值输入框两条分支（敏感行 + 普通行）
/// 一起画出来，此前只有不画帧的读断言测试覆盖过这张表。
#[gpui_kit::test]
fn kv_table_secret_capable_draws_masked_and_plain_rows(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Variable, window, cx).secret_capable(true))
    });
    let vars = vec![
        Variable::new("host", "h"),
        Variable {
            secret: true,
            ..Variable::new("token", "t")
        },
    ];
    cx.update(|window, cx| table.update(cx, |t, cx| t.set_variables(&vars, window, cx)));

    cx.update(|window, cx| window.blur(cx));
    let element = table.clone();
    cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
        element.into_any_element()
    });
    cx.read(|app| {
        let t = table.read(app);
        assert!(!t.row_secret(0));
        assert!(t.row_secret(1));
    });
}

fn temp_form_file(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

#[gpui_kit::test]
fn kv_table_form_fields_roundtrip_and_refresh_size(cx: &mut TestAppContext) {
    let cx = init(cx);
    let (_dir, file) = temp_form_file("doc.json", b"{}");
    let table = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Field, window, cx).file_capable(true))
    });
    let fields = vec![
        FormField {
            description: "备注".into(),
            ..FormField::text("note", "hi")
        },
        FormField {
            value: FormValue::File {
                path: file.clone(),
                content_type: Some("text/csv".into()),
            },
            ..FormField::file("doc", PathBuf::new())
        },
        FormField {
            enabled: false,
            ..FormField::text("off", "")
        },
        // 文件行未选文件：也是一行有效数据（draft 会据此报"未选择文件"）
        FormField::file("avatar", PathBuf::new()),
    ];
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_form_fields(&fields, window, cx);
            assert_eq!(t.form_fields(cx), fields);
            assert_eq!(t.row_count(), 5);
        })
    });
    cx.run_until_parked();
    cx.read(|app| assert_eq!(table.read(app).row_file_size(1), Some(2)));
    let _ = std::fs::remove_file(&file);
}

/// 变量表：secret 行掩码显示、往返保留 secret 标记。
#[gpui_kit::test]
fn kv_table_variables_round_trip_with_secret(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Variable, window, cx).secret_capable(true))
    });
    let vars = vec![
        Variable::new("host", "h"),
        Variable {
            secret: true,
            ..Variable::new("token", "t")
        },
    ];
    cx.update(|window, cx| table.update(cx, |t, cx| t.set_variables(&vars, window, cx)));
    cx.read(|app| {
        let t = table.read(app);
        assert_eq!(t.variables(app), vars);
        assert!(!t.row_secret(0));
        assert!(t.row_secret(1));
        assert!(t.row_value_masked(1, app));
        // 没有 `$` 开头的 key：不提示
        assert!(!t.has_builtin_name_hint(app));
    });
    cx.update(|window, cx| table.update(cx, |t, cx| t.set_row_secret(0, true, window, cx)));
    cx.read(|app| {
        let t = table.read(app);
        assert!(t.variables(app)[0].secret);
        assert!(t.row_value_masked(0, app));
    });
}

/// 变量表：key 以 `$` 开头（内置动态变量命名空间）会触发提示；普通表（非 secret_capable）不提示。
#[gpui_kit::test]
fn kv_table_dynamic_name_clash_triggers_builtin_hint(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Variable, window, cx).secret_capable(true))
    });
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_variables(&[Variable::new("$timestamp", "")], window, cx)
        })
    });
    cx.read(|app| assert!(table.read(app).has_builtin_name_hint(app)));

    // 非变量表（未开 secret_capable）即便凑巧撞上 `$` 前缀也不提示：这条提示只对变量表有意义
    let plain = cx.update(|window, cx| cx.new(|cx| KvTable::new(KvPlaceholder::Param, window, cx)));
    cx.update(|window, cx| {
        plain.update(cx, |t, cx| {
            t.set_values(&[KeyValue::new("$timestamp", "")], window, cx)
        })
    });
    cx.read(|app| assert!(!plain.read(app).has_builtin_name_hint(app)));
}

#[gpui_kit::test]
fn ops_table_round_trips_pre_and_post_ops(cx: &mut TestAppContext) {
    let cx = init(cx);
    let pre = cx.update(|window, cx| cx.new(|cx| OpsTable::new(OpsMode::Pre, window, cx)));
    let post = cx.update(|window, cx| cx.new(|cx| OpsTable::new(OpsMode::Post, window, cx)));
    let pre_ops = vec![PreOp {
        enabled: false,
        kind: PreOpKind::SetVariable {
            scope: VarScope::Environment,
            key: "ts".into(),
            value: "{{$timestamp}}".into(),
        },
    }];
    let post_ops = vec![
        PostOp {
            enabled: true,
            kind: PostOpKind::Extract {
                scope: VarScope::Global,
                key: "tok".into(),
                source: ResponseSource::JsonPath { path: "$.t".into() },
            },
        },
        PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::Status,
                op: AssertOp::Equals,
                expected: "200".into(),
            },
        },
    ];
    cx.update(|window, cx| {
        pre.update(cx, |t, cx| t.set_pre_ops(&pre_ops, window, cx));
        post.update(cx, |t, cx| t.set_post_ops(&post_ops, window, cx));
    });
    cx.read(|app| {
        assert_eq!(pre.read(app).pre_ops(app), pre_ops);
        assert_eq!(post.read(app).post_ops(app), post_ops);
        // 末尾各有一个空行，不进结果
        assert_eq!(pre.read(app).row_count(), 2);
        assert_eq!(post.read(app).row_count(), 3);
    });
}

/// 删掉前面的行之后，下拉的订阅必须按实体找行而不是按创建时的行号：
/// 否则后面的行整体上移，改第 0 行的下拉会落到原来的第 2 行上。
#[gpui_kit::test]
fn ops_table_select_changes_after_removing_a_row_land_on_the_right_row(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| cx.new(|cx| OpsTable::new(OpsMode::Post, window, cx)));
    let extract = |source: ResponseSource, key: &str| PostOp {
        enabled: true,
        kind: PostOpKind::Extract {
            scope: VarScope::Global,
            key: key.into(),
            source,
        },
    };
    let ops = vec![
        extract(ResponseSource::JsonPath { path: "$.a".into() }, "k1"),
        extract(ResponseSource::Header { name: "b".into() }, "k2"),
        PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::JsonPath { path: "$.c".into() },
                op: AssertOp::Equals,
                expected: "v".into(),
            },
        },
    ];
    cx.update(|window, cx| table.update(cx, |t, cx| t.set_post_ops(&ops, window, cx)));
    cx.update(|window, cx| table.update(cx, |t, cx| t.remove_row(0, window, cx)));
    cx.read(|app| assert_eq!(table.read(app).post_ops(app), ops[1..].to_vec()));

    // 第 0 行（原第 1 行）作用域 → 当前环境
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_row_scope(0, VarScope::Environment, window, cx)
        })
    });
    let row0_extract = PostOp {
        enabled: true,
        kind: PostOpKind::Extract {
            scope: VarScope::Environment,
            key: "k2".into(),
            source: ResponseSource::Header { name: "b".into() },
        },
    };
    cx.read(|app| {
        assert_eq!(
            table.read(app).post_ops(app),
            vec![row0_extract.clone(), ops[2].clone()]
        )
    });

    // 第 1 行（原第 2 行）算子 → 包含
    cx.update(|window, cx| {
        table.update(cx, |t, cx| t.set_row_op(1, AssertOp::Contains, window, cx))
    });
    let row1_contains = PostOp {
        enabled: true,
        kind: PostOpKind::Assert {
            subject: ResponseSource::JsonPath { path: "$.c".into() },
            op: AssertOp::Contains,
            expected: "v".into(),
        },
    };
    cx.read(|app| {
        assert_eq!(
            table.read(app).post_ops(app),
            vec![row0_extract.clone(), row1_contains.clone()]
        )
    });

    // 第 0 行类型 → 断言响应头：参数 A / B 原样沿用，第 1 行不受影响
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_row_kind(0, PostRowKind::AssertHeader, window, cx)
        })
    });
    cx.read(|app| {
        assert_eq!(
            table.read(app).post_ops(app),
            vec![
                PostOp {
                    enabled: true,
                    kind: PostOpKind::Assert {
                        subject: ResponseSource::Header { name: "b".into() },
                        op: AssertOp::Equals,
                        expected: "k2".into(),
                    },
                },
                row1_contains,
            ]
        );
        assert_eq!(table.read(app).row_count(), 3);
    });
}

/// 与用户在下拉里选中一项走同一条路：改选中项并发出 Confirm，由表格的订阅处理。
fn pick_select(
    cx: &mut VisualTestContext,
    sel: &Entity<SelectState<Vec<SharedString>>>,
    ix: usize,
) {
    cx.update(|window, cx| {
        sel.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(ix)), window, cx);
            let value = s.selected_value().cloned();
            cx.emit(SelectEvent::Confirm(value));
        })
    });
}

/// 与用户打字走同一条路：`set_value` 本身不发事件，改完值再补发 Change，由表格的订阅处理。
fn type_input(cx: &mut VisualTestContext, input: &Entity<InputState>, text: &str) {
    let text = text.to_string();
    cx.update(|window, cx| {
        input.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            cx.emit(InputEvent::Change);
        })
    });
}

/// 被禁用的输入框（Status 类型的参数 A）文字保留，但不参与判空与生成操作；切回来文字还在。
#[gpui_kit::test]
fn ops_table_disabled_source_input_keeps_text_but_produces_no_op(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| cx.new(|cx| OpsTable::new(OpsMode::Post, window, cx)));
    let a = cx.read(|app| table.read(app).row_a_input(0));
    type_input(cx, &a, "$.data.token");
    cx.read(|app| {
        assert_eq!(table.read(app).post_ops(app).len(), 1);
        assert_eq!(table.read(app).row_count(), 2);
    });

    // 切到「断言状态码」：参数 A 禁用，这一行没有任何生效的输入 → 不产出操作
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_row_kind(0, PostRowKind::AssertStatus, window, cx)
        })
    });
    cx.read(|app| {
        assert!(table.read(app).post_ops(app).is_empty());
        assert_eq!(a.read(app).value().as_ref(), "$.data.token");
    });

    // 切回「提取 JSON 路径」并填变量名：路径原样恢复，操作重新出现
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_row_kind(0, PostRowKind::ExtractJson, window, cx)
        })
    });
    let b = cx.read(|app| table.read(app).row_b_input(0));
    type_input(cx, &b, "tok");
    cx.read(|app| {
        assert_eq!(
            table.read(app).post_ops(app),
            vec![PostOp {
                enabled: true,
                kind: PostOpKind::Extract {
                    scope: VarScope::Global,
                    key: "tok".into(),
                    source: ResponseSource::JsonPath {
                        path: "$.data.token".into()
                    },
                },
            }]
        )
    });
}

/// 算子切到 Exists 后期望值输入框禁用：残留文字不进 `expected`，切回来又生效。
#[gpui_kit::test]
fn ops_table_exists_ignores_leftover_expected_value(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| cx.new(|cx| OpsTable::new(OpsMode::Post, window, cx)));
    let assert_with = |op: AssertOp, expected: &str| PostOp {
        enabled: true,
        kind: PostOpKind::Assert {
            subject: ResponseSource::JsonPath {
                path: "$.ok".into(),
            },
            op,
            expected: expected.into(),
        },
    };
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_post_ops(&[assert_with(AssertOp::Equals, "true")], window, cx)
        })
    });

    cx.update(|window, cx| table.update(cx, |t, cx| t.set_row_op(0, AssertOp::Exists, window, cx)));
    cx.read(|app| {
        assert_eq!(
            table.read(app).post_ops(app),
            vec![assert_with(AssertOp::Exists, "")]
        );
        let b = table.read(app).row_b_input(0);
        assert_eq!(b.read(app).value().as_ref(), "true");
    });

    cx.update(|window, cx| table.update(cx, |t, cx| t.set_row_op(0, AssertOp::Equals, window, cx)));
    cx.read(|app| {
        assert_eq!(
            table.read(app).post_ops(app),
            vec![assert_with(AssertOp::Equals, "true")]
        )
    });
}

/// 空行上挑下拉 / 删空行不影响 `post_ops()`，不该发 `Changed`（任务 3 会拿它置脏）；非空行上改下拉要发。
#[gpui_kit::test]
fn ops_table_only_emits_changed_when_ops_can_change(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| cx.new(|cx| OpsTable::new(OpsMode::Post, window, cx)));
    let changed = Rc::new(Cell::new(0));
    let _sub = cx.update(|_, cx| {
        let changed = changed.clone();
        cx.subscribe(&table, move |_, _: &OpsTableEvent, _| {
            changed.set(changed.get() + 1)
        })
    });

    // 末尾空行（第 0 行）上改三个下拉、再删掉它：都不发
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_row_scope(0, VarScope::Environment, window, cx);
            t.set_row_kind(0, PostRowKind::AssertHeader, window, cx);
            t.set_row_op(0, AssertOp::Contains, window, cx);
            t.remove_row(0, window, cx);
        })
    });
    assert_eq!(changed.get(), 0);
    cx.read(|app| {
        assert!(table.read(app).post_ops(app).is_empty());
        assert_eq!(table.read(app).row_count(), 1);
    });

    // 程序化载入一条非空行：不发
    let op = PostOp {
        enabled: true,
        kind: PostOpKind::Extract {
            scope: VarScope::Global,
            key: "k".into(),
            source: ResponseSource::Header { name: "h".into() },
        },
    };
    cx.update(|window, cx| table.update(cx, |t, cx| t.set_post_ops(&[op], window, cx)));
    assert_eq!(changed.get(), 0);

    // 非空行（第 0 行）改作用域：发一次
    cx.update(|window, cx| {
        table.update(cx, |t, cx| t.set_row_scope(0, VarScope::Folder, window, cx))
    });
    assert_eq!(changed.get(), 1);

    // 新的末尾空行（第 1 行）改类型：不发
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_row_kind(1, PostRowKind::AssertJson, window, cx)
        })
    });
    assert_eq!(changed.get(), 1);
}

#[gpui_kit::test]
fn kv_table_choose_row_file_sets_path_and_switching_back_drops_it(cx: &mut TestAppContext) {
    let cx = init(cx);
    let (_dir, file) = temp_form_file("pic.png", b"png!");
    let table = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Field, window, cx).file_capable(true))
    });
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_form_fields(&[FormField::text("avatar", "")], window, cx);
            t.set_row_kind(0, RowKind::File, cx);
            t.choose_row_file(0, window, cx);
        })
    });
    assert!(cx.did_prompt_for_paths());
    let chosen = file.clone();
    cx.simulate_path_prompt_response(move |opts| {
        assert!(opts.files && !opts.directories && !opts.multiple);
        Some(vec![chosen])
    });
    cx.run_until_parked();
    cx.read(|app| {
        let t = table.read(app);
        assert_eq!(
            t.form_fields(app)[0].value,
            FormValue::File {
                path: file.clone(),
                content_type: None
            }
        );
        assert_eq!(t.row_file_size(0), Some(4));
    });
    // 切回 Text：丢弃路径，值为空文本
    cx.update(|_, cx| table.update(cx, |t, cx| t.set_row_kind(0, RowKind::Text, cx)));
    cx.read(|app| {
        let f = &table.read(app).form_fields(app)[0];
        assert_eq!(f.key, "avatar");
        assert_eq!(
            f.value,
            FormValue::Text {
                value: String::new()
            }
        );
    });
    let _ = std::fs::remove_file(&file);
}

#[gpui_kit::test]
fn kv_table_cancelled_row_file_dialog_keeps_row(cx: &mut TestAppContext) {
    let cx = init(cx);
    let table = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Field, window, cx).file_capable(true))
    });
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_form_fields(&[FormField::file("doc", PathBuf::new())], window, cx);
            t.choose_row_file(0, window, cx);
        })
    });
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(
            table.read(app).form_fields(app),
            vec![FormField::file("doc", PathBuf::new())]
        );
    });
}

/// 在末尾空行上选文件：该行变成有内容的一行，末尾必须再补一个空行，否则用户没法继续加字段。
#[gpui_kit::test]
fn kv_table_choosing_file_on_trailing_row_appends_empty_row(cx: &mut TestAppContext) {
    let cx = init(cx);
    let (_dir, file) = temp_form_file("trailing.txt", b"hello");
    let table = cx.update(|window, cx| {
        cx.new(|cx| KvTable::new(KvPlaceholder::Field, window, cx).file_capable(true))
    });
    cx.update(|window, cx| {
        table.update(cx, |t, cx| {
            t.set_form_fields(&[], window, cx);
            assert_eq!(t.row_count(), 1);
            t.set_row_kind(0, RowKind::File, cx);
            t.choose_row_file(0, window, cx);
        })
    });
    let chosen = file.clone();
    cx.simulate_path_prompt_response(move |_| Some(vec![chosen]));
    cx.run_until_parked();
    cx.read(|app| {
        let t = table.read(app);
        assert_eq!(t.row_count(), 2);
        assert_eq!(t.row_file_size(0), Some(5));
        assert_eq!(t.form_fields(app), vec![FormField::file("", file.clone())]);
    });
    let _ = std::fs::remove_file(&file);
}

#[gpui_kit::test]
fn rail_click_expands_then_collapses_the_same_section(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.read(|app| assert!(ws.read(app).sidebar_collapsed()));

    // 收起状态下点功能图标：展开并切到它
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section(SidebarSection::Saved, cx)
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        assert!(!ws.sidebar_collapsed());
        assert_eq!(ws.sidebar_section(), SidebarSection::Saved);
    });
    // 再点同一个：收起
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section(SidebarSection::Saved, cx)
        })
    });
    cx.read(|app| assert!(ws.read(app).sidebar_collapsed()));
    // 折叠状态落盘
    assert!(store.flush());
    assert!(read_workspace(&store).unwrap().sidebar_collapsed);
}

#[gpui_kit::test]
fn settings_update_persists_and_applies_font_size(cx: &mut TestAppContext) {
    // settings::install / update 会触碰进程级的 locale
    let _locale = crate::i18n::locale_test_lock();
    let (cx, store, _dir) = init_with_store(cx);
    cx.update(|_, cx| settings::install(cx, None));
    cx.read(|app| assert_eq!(settings::settings(app), AppSettings::default()));

    cx.update(|_, cx| {
        settings::update(cx, |s| {
            s.editor_font_size = 16;
            s.request.follow_redirects = false;
        })
    });
    cx.read(|app| {
        let s = settings::settings(app);
        assert_eq!(s.editor_font_size, 16);
        assert!(!s.request.follow_redirects);
        assert_eq!(app.theme().mono_font_size, px(16.));
    });
    assert!(store.flush());
    let on_disk = read_settings(&store).expect("settings.json written");
    assert_eq!(on_disk.editor_font_size, 16);
    assert!(!on_disk.request.follow_redirects);

    // 字号越界被夹回范围；没有实际变化的 update 不写文件
    let writes = store.write_count();
    cx.update(|_, cx| settings::update(cx, |s| s.editor_font_size = 99));
    cx.read(|app| assert_eq!(settings::settings(app).editor_font_size, 24));
    cx.update(|_, cx| settings::update(cx, |_| {}));
    assert!(store.flush());
    assert_eq!(store.write_count(), writes + 1);

    cx.update(|_, cx| settings::reset(cx));
    cx.read(|app| assert_eq!(settings::settings(app), AppSettings::default()));
}

#[gpui_kit::test]
fn settings_keep_an_unavailable_editor_font_preference(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let (cx, store, _dir) = init_with_store(cx);
    let missing = "GetCat Test Missing Font";
    cx.update(|_, cx| {
        let default_family = cx.theme().mono_font_family.clone();
        settings::install(cx, None);
        Theme::update(cx, |theme| theme.mono_font_family = "Previous Font".into());
        settings::update(cx, |settings| {
            settings.editor_font_family = Some(missing.into())
        });
        assert_eq!(cx.theme().mono_font_family, default_family);
    });
    assert!(store.flush());
    let saved = read_settings(&store).expect("settings.json written");
    assert_eq!(saved.editor_font_family.as_deref(), Some(missing));
    cx.update(|_, cx| {
        settings::reset(cx);
        assert_eq!(settings::settings(cx).editor_font_family, None);
    });
}

#[gpui_kit::test]
fn settings_update_persists_clamps_and_resets_ui_font(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let (cx, store, _dir) = init_with_store(cx);
    let missing = "GetCat Test Missing UI Font";
    cx.update(|_, cx| {
        settings::install(cx, None);
        assert_eq!(cx.theme().font_family, crate::theme::DEFAULT_UI_FONT_FAMILY);
        assert_eq!(cx.theme().font_size, px(16.));

        settings::update(cx, |s| {
            s.ui_font_size = 18;
            s.ui_font_family = Some(crate::theme::SYSTEM_UI_FONT_FAMILY.into());
        });
        assert_eq!(cx.theme().font_size, px(18.));
        assert_eq!(cx.theme().font_family, crate::theme::SYSTEM_UI_FONT_FAMILY);

        settings::update(cx, |s| s.ui_font_size = 99);
        assert_eq!(settings::settings(cx).ui_font_size, 20);
        settings::update(cx, |s| s.ui_font_size = 2);
        assert_eq!(settings::settings(cx).ui_font_size, 13);

        settings::update(cx, |s| s.ui_font_family = Some(missing.into()));
        assert_eq!(cx.theme().font_family, crate::theme::DEFAULT_UI_FONT_FAMILY);
    });
    assert!(store.flush());
    let saved = read_settings(&store).expect("settings.json written");
    assert_eq!(saved.ui_font_family.as_deref(), Some(missing));
    assert_eq!(saved.ui_font_size, 13);

    cx.update(|_, cx| {
        settings::reset(cx);
        assert_eq!(settings::settings(cx).ui_font_family, None);
        assert_eq!(settings::settings(cx).ui_font_size, 16);
        assert_eq!(cx.theme().font_family, crate::theme::DEFAULT_UI_FONT_FAMILY);
        assert_eq!(cx.theme().font_size, px(16.));
    });
}

/// 更新源跟随设置即时切换：自动模式随界面语言变，显式选择压过语言；全程不重建 Updater 实体。
/// 末尾切回英文：locale 是进程级全局，不能把别的测试留在中文里。
#[gpui_kit::test]
fn update_source_follows_settings_and_language(cx: &mut TestAppContext) {
    use crate::state::update::ResolvedSource;
    use getcat_core::model::UpdateSourcePref;

    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    cx.update(|_, cx| {
        settings::install(cx, None);
        update::install(cx);
    });
    let updater_before = cx.read(|app| update::updater(app).expect("平台有产物，更新器已安装"));
    // 测试环境的系统语言列表为空 → 界面语言英文 → 自动模式落在全球源
    cx.read(|app| assert_eq!(update::resolved_source(app), Some(ResolvedSource::Global)));

    // 界面切中文：自动模式跟着换到大陆镜像
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::Chinese));
    cx.read(|app| {
        assert_eq!(
            update::resolved_source(app),
            Some(ResolvedSource::ChinaMirror)
        )
    });

    // 繁体中文界面：自动模式回到全球源（大陆镜像只给简体中文）
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::TraditionalChinese));
    cx.read(|app| assert_eq!(update::resolved_source(app), Some(ResolvedSource::Global)));
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::Chinese));

    // 显式选全球源：语言仍是中文，但显式选择压过自动
    cx.update(|_, cx| settings::update(cx, |s| s.update_source = UpdateSourcePref::Global));
    cx.read(|app| assert_eq!(update::resolved_source(app), Some(ResolvedSource::Global)));

    // 显式选大陆镜像后切回英文界面：显式选择不受语言影响
    cx.update(|_, cx| settings::update(cx, |s| s.update_source = UpdateSourcePref::ChinaMirror));
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::English));
    cx.read(|app| {
        assert_eq!(
            update::resolved_source(app),
            Some(ResolvedSource::ChinaMirror)
        );
        // Updater 实体没被重建，Workspace 的订阅不会失联
        assert_eq!(
            update::updater(app).expect("更新器仍在").entity_id(),
            updater_before.entity_id()
        );
    });
}

/// 设置里切换语言：rust-i18n 的 locale、`Locale` 全局与驻留在 InputState 里的占位符都立即更新，
/// 不需要重启。末尾切回英文：locale 是进程级全局，不能把别的测试留在中文里。
#[gpui_kit::test]
fn switching_language_updates_placeholders_immediately(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    cx.update(|_, cx| settings::install(cx, None));
    let tab = new_tab(cx);
    // Draw Params and Headers once so lazy KvTables materialize their editable empty row.
    draw_tab(&tab, cx);
    cx.update(|_, cx| tab.update(cx, |t, _| t.request_section = RequestSection::Headers));
    draw_tab(&tab, cx);
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "en");
        assert_eq!(
            tab.read(app)
                .url
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            "Enter a request URL, e.g. https://api.example.com/users/{id}"
        );
        assert_eq!(
            tab.read(app)
                .params
                .read(app)
                .key_placeholder(0, app)
                .as_ref(),
            "Name"
        );
    });

    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::Chinese));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "zh-CN");
        assert_eq!(settings::settings(app).language, LanguagePref::Chinese);
        assert_eq!(
            tab.read(app)
                .url
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            "输入请求 URL，例如 https://api.example.com/users/{id}"
        );
        assert_eq!(
            tab.read(app)
                .params
                .read(app)
                .key_placeholder(0, app)
                .as_ref(),
            "参数名"
        );
        assert_eq!(
            tab.read(app)
                .headers
                .read(app)
                .key_placeholder(0, app)
                .as_ref(),
            "Header 名"
        );
    });

    // 简体 → 繁体：两个 zh-* locale 之间切换也要立即生效，组件库自带的 zh-TW 文案跟着一起切
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::TraditionalChinese));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "zh-TW");
        assert_eq!(&*rust_i18n::locale(), "zh-TW");
        assert_eq!(
            settings::settings(app).language,
            LanguagePref::TraditionalChinese
        );
        assert_eq!(
            tab.read(app)
                .url
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            "輸入請求 URL，例如 https://api.example.com/users/{id}"
        );
        assert_eq!(
            tab.read(app)
                .params
                .read(app)
                .key_placeholder(0, app)
                .as_ref(),
            "參數名稱"
        );
        assert_eq!(
            crate::ui::text::language_label(LanguagePref::TraditionalChinese).as_ref(),
            "繁體中文"
        );
    });

    // 再换一门语言走同一条链路：繁体 → 日文也要立即生效，不能只在几种中文之间切得动
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::Japanese));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "ja");
        assert_eq!(&*rust_i18n::locale(), "ja");
        assert_eq!(settings::settings(app).language, LanguagePref::Japanese);
        assert_eq!(
            tab.read(app)
                .url
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            "リクエスト URL を入力（例：https://api.example.com/users/{id}）"
        );
        assert_eq!(
            tab.read(app)
                .params
                .read(app)
                .key_placeholder(0, app)
                .as_ref(),
            "名前"
        );
        assert_eq!(
            crate::ui::text::language_label(LanguagePref::Japanese).as_ref(),
            "日本語"
        );
    });

    // 日文 → 法文：同一条链路，占位符等驻留文案也要立即刷新
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::French));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "fr");
        assert_eq!(&*rust_i18n::locale(), "fr");
        assert_eq!(settings::settings(app).language, LanguagePref::French);
        assert_eq!(
            tab.read(app)
                .url
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            "Saisissez l’URL de la requête, p. ex. https://api.example.com/users/{id}"
        );
        assert_eq!(
            tab.read(app)
                .params
                .read(app)
                .key_placeholder(0, app)
                .as_ref(),
            "Nom"
        );
        assert_eq!(
            crate::ui::text::language_label(LanguagePref::French).as_ref(),
            "Français"
        );
    });

    // 法文 → 德文：占位符等驻留文案也要立即刷新
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::German));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "de");
        assert_eq!(&*rust_i18n::locale(), "de");
        assert_eq!(settings::settings(app).language, LanguagePref::German);
        assert_ne!(
            tab.read(app)
                .url
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            "Enter a request URL, e.g. https://api.example.com/users/{id}"
        );
        assert_eq!(
            crate::ui::text::language_label(LanguagePref::German).as_ref(),
            "Deutsch"
        );
    });

    // 德文 → 西班牙文：占位符等驻留文案也要立即刷新
    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::Spanish));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "es");
        assert_eq!(&*rust_i18n::locale(), "es");
        assert_eq!(settings::settings(app).language, LanguagePref::Spanish);
        assert_ne!(
            tab.read(app)
                .url
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            "Enter a request URL, e.g. https://api.example.com/users/{id}"
        );
        assert_eq!(
            crate::ui::text::language_label(LanguagePref::Spanish).as_ref(),
            "Español"
        );
    });

    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::English));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "en");
        assert_eq!(
            tab.read(app)
                .params
                .read(app)
                .key_placeholder(0, app)
                .as_ref(),
            "Name"
        );
    });
}

#[gpui_kit::test]
fn switching_language_updates_all_persistent_placeholders(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    cx.update(|_, cx| settings::install(cx, None));
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    // Materialize lazy sheets so this test verifies runtime locale updates on live sheets.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.ensure_palette(window, cx);
            ws.ensure_curl_sheet(window, cx);
        })
    });
    let tab = ws.read_with(cx, |ws, _| ws.active_tab().clone());
    // Materialize lazy tab sub-entities to verify runtime locale updates on live inputs.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.ensure_ws_filter_input(window, cx);
            t.ensure_mcp(window, cx);
        })
    });

    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::Chinese));
    cx.run_until_parked();
    cx.read(|app| {
        assert_eq!(
            tab.read(app)
                .ws_filter_input
                .as_ref()
                .unwrap()
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            rust_i18n::t!("ws.filter_placeholder", locale = "zh-CN").as_ref()
        );
        assert_eq!(
            tab.read(app)
                .mcp
                .as_ref()
                .unwrap()
                .read(app)
                .list_filter
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            rust_i18n::t!("mcp.search_placeholder", locale = "zh-CN").as_ref()
        );
        assert_eq!(
            ws.read(app)
                .history_search
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            rust_i18n::t!("sidebar.history.search_placeholder", locale = "zh-CN").as_ref()
        );
        assert_eq!(
            ws.read(app)
                .templates_search
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            rust_i18n::t!("sidebar.templates.search_placeholder", locale = "zh-CN").as_ref()
        );
        assert_eq!(
            ws.read(app)
                .saved_search
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            rust_i18n::t!("sidebar.saved.search_placeholder", locale = "zh-CN").as_ref()
        );
        assert_eq!(
            ws.read(app)
                .palette
                .as_ref()
                .unwrap()
                .read(app)
                .input
                .read(app)
                .presentation()
                .placeholder()
                .as_ref(),
            rust_i18n::t!("palette.placeholder", locale = "zh-CN").as_ref()
        );
        assert_eq!(
            ws.read(app)
                .curl_sheet
                .as_ref()
                .unwrap()
                .read(app)
                .input_placeholder(app)
                .as_ref(),
            rust_i18n::t!("tools.import_curl.placeholder", locale = "zh-CN").as_ref()
        );
    });

    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::English));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn applying_language_overrides_rtl_system_layout_direction(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    // Simulate a host OS whose system locale is RTL (e.g. Arabic) before GetCat
    // resolves its own supported LTR language preference.
    cx.update(|_, cx| {
        gpui_kit::base::LayoutDirection::Rtl.set_global(cx);
        assert_eq!(
            gpui_kit::base::LayoutDirection::global(cx),
            gpui_kit::base::LayoutDirection::Rtl
        );
        settings::install(cx, None);
    });
    cx.read(|app| {
        assert_eq!(app.global::<Locale>().0, "en");
        assert_eq!(
            gpui_kit::base::LayoutDirection::global(app),
            gpui_kit::base::LayoutDirection::Ltr
        );
    });
}

#[gpui_kit::test]
fn settings_dropdown_theme_change_needs_no_window(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.set_theme_global(ThemePref::Dark, cx)));
    cx.read(|app| {
        assert_eq!(ws.read(app).theme(), ThemePref::Dark);
        assert!(app.theme().mode.is_dark());
    });
    assert!(store.flush());
    assert_eq!(read_workspace(&store).unwrap().theme, ThemePref::Dark);
}

/// ⌘, 的按键串必须能被 gpui 解析，否则 `bind_keys` 会在启动时 panic。
#[test]
fn settings_shortcut_keystroke_parses() {
    for ks in ["cmd-,", "ctrl-,"] {
        assert!(gpui_kit::Keystroke::parse(ks).is_ok(), "{ks}");
    }
}

// ---------------------------------------------------------------------------
// 应用内更新：用假源驱动 gpui-updater，不碰网络
// ---------------------------------------------------------------------------

/// 返回固定结果的 `UpdateSource`；闭包每次调用构造新值（`Error` 不是 Clone）。
struct FakeSource(
    Box<dyn Fn() -> gpui_updater_core::Result<gpui_updater_core::Release> + Send + Sync>,
);

impl gpui_updater_core::UpdateSource for FakeSource {
    fn fetch_latest(&self) -> gpui_updater_core::Result<gpui_updater_core::Release> {
        (self.0)()
    }
}

/// 带签名与校验和声明的 release：`Verification::Strict` 在检查阶段只验"有没有"，不访问网络。
fn fake_release(version: gpui_updater_core::Version) -> gpui_updater_core::Release {
    gpui_updater_core::Release::new(
        version,
        gpui_updater_core::Asset::new(
            "GetCat-macos-arm64.dmg",
            "https://example.invalid/GetCat-macos-arm64.dmg",
            0,
        ),
    )
    .with_minisign_signature("untrusted comment: test\nRUSTtest")
    .with_sha256("00".repeat(32))
}

fn install_fake_updater(
    cx: &mut VisualTestContext,
    kind: InstallKind,
    fetch: impl Fn() -> gpui_updater_core::Result<gpui_updater_core::Release> + Send + Sync + 'static,
) {
    cx.update(|_, cx| {
        update::install_with_source(
            cx,
            FakeSource(Box::new(fetch)),
            update::engine_config(),
            kind,
        )
    });
}

fn v(major: u64) -> gpui_updater_core::Version {
    gpui_updater_core::Version::new(major, 0, 0)
}

#[gpui_kit::test]
async fn update_check_surfaces_new_version_in_workspace(cx: &mut TestAppContext) {
    let cx = init(cx);
    install_fake_updater(cx, InstallKind::Installed, || Ok(fake_release(v(99))));
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    assert_eq!(
        cx.update(|_, cx| ws.read(cx).update_status().clone()),
        gpui_updater_core::UpdateStatus::Idle
    );

    cx.update(|_, cx| update::check(cx));
    cx.run_until_parked();

    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::Available(v(99))
    );
    // Workspace 通过 observe 同步到了同一状态
    let status = cx.update(|_, cx| ws.read(cx).update_status().clone());
    assert_eq!(update::hint_version(&status), Some((&v(99), false)));
    assert!(cx.update(|_, cx| update::can_install(cx)));

    // 状态栏带提示时能画出一帧
    // 聚焦中的 URL 输入框在测试窗口里渲染会碰真实平台句柄（见 sidebar 测试的说明），先 blur
    cx.update(|window, cx| window.blur(cx));
    let ws_element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1000.), px(800.)), |_, _| {
        ws_element.into_any_element()
    });
}

#[gpui_kit::test]
async fn update_check_up_to_date_has_no_hint(cx: &mut TestAppContext) {
    let cx = init(cx);
    install_fake_updater(cx, InstallKind::Installed, || Ok(fake_release(v(0))));
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    cx.update(|_, cx| update::check(cx));
    cx.run_until_parked();

    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::UpToDate
    );
    let status = cx.update(|_, cx| ws.read(cx).update_status().clone());
    assert_eq!(update::hint_version(&status), None);
    assert!(!cx.update(|_, cx| update::can_install(cx)));
    assert_eq!(cx.update(|_, cx| update::available_release_notes(cx)), None);
    assert_eq!(
        cx.update(|_, cx| update::release_page_url(cx)).as_ref(),
        update::RELEASES_URL
    );
}

#[gpui_kit::test]
async fn update_release_notes_follow_ui_locale_and_release_url(cx: &mut TestAppContext) {
    let _locale_guard = crate::i18n::locale_test_lock();
    let cx = init(cx);
    let notes = "\
<!-- getcat-notes:en -->
## English notes
- Feature A
<!-- /getcat-notes:en -->
<details><summary>简体中文</summary>
<!-- getcat-notes:zh-CN -->
## 中文更新说明
- 功能 A
<!-- /getcat-notes:zh-CN -->
</details>";
    let tag_url = "https://github.com/finch-xu/GetCat/releases/tag/v99.0.0";
    install_fake_updater(cx, InstallKind::Installed, move || {
        Ok(fake_release(v(99))
            .with_notes(notes)
            .with_release_url(tag_url))
    });

    cx.update(|_, cx| update::check(cx));
    cx.run_until_parked();

    // 默认测试 locale 是 en
    assert_eq!(
        cx.update(|_, cx| update::available_release_notes(cx)),
        Some((v(99), "## English notes\n- Feature A".to_string()))
    );
    assert_eq!(
        cx.update(|_, cx| update::release_page_url(cx)).as_ref(),
        tag_url
    );

    // 切到简体中文后，无需重新请求网络，直接读出中文块
    cx.update(|_, cx| {
        crate::state::settings::update(cx, |s| {
            s.language = getcat_core::model::LanguagePref::Chinese
        });
    });
    assert_eq!(
        cx.update(|_, cx| update::available_release_notes(cx)),
        Some((v(99), "## 中文更新说明\n- 功能 A".to_string()))
    );

    // 切到未包含的语种（ja）时回退到英文
    cx.update(|_, cx| {
        crate::state::settings::update(cx, |s| {
            s.language = getcat_core::model::LanguagePref::Japanese
        });
    });
    assert_eq!(
        cx.update(|_, cx| update::available_release_notes(cx)),
        Some((v(99), "## English notes\n- Feature A".to_string()))
    );

    // 浅色与深色主题下「检查更新」行（含 Markdown 更新内容卡片）均能正常绘制
    // TextView::markdown 在渲染期会读 window.current_view()，需放在真实视图实体内绘制（与设置对话框一致）
    struct UpdateRowHost;
    impl gpui_kit::Render for UpdateRowHost {
        fn render(
            &mut self,
            _window: &mut gpui_kit::Window,
            cx: &mut gpui_kit::Context<Self>,
        ) -> impl IntoElement {
            crate::ui::settings_dialog::render_update_row(cx)
        }
    }
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let host = cx.update(|_, cx| cx.new(|_| UpdateRowHost));
    cx.update(|window, cx| window.blur(cx));
    for theme in [ThemePref::Light, ThemePref::Dark] {
        cx.update(|_, cx| ws.update(cx, |ws, cx| ws.set_theme_global(theme, cx)));
        let host = host.clone();
        cx.draw(point(px(0.), px(0.)), size(px(720.), px(420.)), |_, _| {
            host.into_any_element()
        });
    }

    // 恢复 en，避免影响后续测试
    cx.update(|_, cx| {
        crate::state::settings::update(cx, |s| {
            s.language = getcat_core::model::LanguagePref::English
        });
    });
}

#[gpui_kit::test]
async fn update_check_error_is_surfaced(cx: &mut TestAppContext) {
    let cx = init(cx);
    install_fake_updater(cx, InstallKind::Installed, || {
        Err(gpui_updater_core::Error::Http("offline".into()))
    });
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    cx.update(|_, cx| update::check(cx));
    cx.run_until_parked();

    let status = cx.update(|_, cx| update::status(cx));
    assert!(
        matches!(&status, gpui_updater_core::UpdateStatus::Errored(err) if err.message().contains("offline")),
        "{status:?}"
    );
    assert_eq!(update::hint_version(&status), None);
    assert_eq!(
        cx.update(|_, cx| ws.read(cx).update_status().clone()),
        status
    );
    // 离线启动不能把状态栏搞坏
    cx.update(|window, cx| window.blur(cx));
    let ws_element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1000.), px(800.)), |_, _| {
        ws_element.into_any_element()
    });
}

#[gpui_kit::test]
async fn launch_check_respects_setting(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    install_fake_updater(cx, InstallKind::Installed, || Ok(fake_release(v(99))));
    cx.update(|_, cx| {
        settings::install(
            cx,
            Some(AppSettings {
                check_updates_on_launch: false,
                ..Default::default()
            }),
        )
    });

    cx.update(|_, cx| update::schedule_launch_check(cx));
    cx.executor()
        .advance_clock(update::LAUNCH_CHECK_DELAY + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::Idle,
        "关闭开关后启动不应检查"
    );

    cx.update(|_, cx| settings::update(cx, |s| s.check_updates_on_launch = true));
    cx.update(|_, cx| update::schedule_launch_check(cx));
    // 延迟未到：仍未开始
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::Idle
    );
    cx.executor()
        .advance_clock(update::LAUNCH_CHECK_DELAY + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::Available(v(99))
    );
}

/// 长时间不关的窗口也要能发现新版本：启动检查之后每隔 [`update::PERIODIC_CHECK_INTERVAL`] 再查一次；
/// 开关在每次到点时读取，运行中关掉立即停止、打开立即恢复，不必重启。
#[gpui_kit::test]
async fn periodic_check_repeats_and_follows_setting(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    install_fake_updater(cx, InstallKind::Installed, move || {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(fake_release(v(0)))
    });
    cx.update(|_, cx| {
        settings::install(
            cx,
            Some(AppSettings {
                check_updates_on_launch: false,
                ..Default::default()
            }),
        )
    });
    let tick = |cx: &mut VisualTestContext, d: Duration| {
        cx.executor().advance_clock(d + Duration::from_secs(1));
        cx.run_until_parked();
    };

    cx.update(|_, cx| update::schedule_launch_check(cx));
    tick(cx, update::LAUNCH_CHECK_DELAY);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "开关关着：启动不检查");

    // 运行中打开开关：下一个周期就开始检查
    cx.update(|_, cx| settings::update(cx, |s| s.check_updates_on_launch = true));
    tick(cx, update::PERIODIC_CHECK_INTERVAL);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    tick(cx, update::PERIODIC_CHECK_INTERVAL);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // 再关掉：不再检查
    cx.update(|_, cx| settings::update(cx, |s| s.check_updates_on_launch = false));
    tick(cx, update::PERIODIC_CHECK_INTERVAL);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// 已经发现新版本后，定时检查不再打扰（不会把「安装」按钮刷回「检查中」）。
#[gpui_kit::test]
async fn periodic_check_skips_when_update_available(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    install_fake_updater(cx, InstallKind::Installed, move || {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(fake_release(v(99)))
    });
    cx.update(|_, cx| settings::install(cx, Some(AppSettings::default())));

    cx.update(|_, cx| update::schedule_launch_check(cx));
    cx.executor()
        .advance_clock(update::LAUNCH_CHECK_DELAY + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    cx.executor()
        .advance_clock(update::PERIODIC_CHECK_INTERVAL + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::Available(v(99))
    );
}

#[gpui_kit::test]
async fn dev_builds_can_check_but_not_install(cx: &mut TestAppContext) {
    let cx = init(cx);
    install_fake_updater(cx, InstallKind::DevBuild, || Ok(fake_release(v(99))));

    cx.update(|_, cx| update::check(cx));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::Available(v(99))
    );
    assert!(!cx.update(|_, cx| update::can_install(cx)));

    cx.update(|_, cx| update::download_and_install(cx));
    cx.run_until_parked();
    // 没有进入 Downloading / Errored：开发构建直接拒绝安装
    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::Available(v(99))
    );
}

#[gpui_kit::test]
async fn unsupported_platform_has_no_updater(cx: &mut TestAppContext) {
    let cx = init(cx);
    assert!(!cx.update(|_, cx| update::supported(cx)));
    assert_eq!(
        cx.update(|_, cx| update::status(cx)),
        gpui_updater_core::UpdateStatus::Idle
    );
    // 没有更新器时这些动作都是空操作，不能 panic
    cx.update(|_, cx| {
        update::check(cx);
        update::download_and_install(cx);
        update::schedule_launch_check(cx);
    });
    cx.run_until_parked();
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    assert_eq!(
        cx.update(|_, cx| ws.read(cx).update_status().clone()),
        gpui_updater_core::UpdateStatus::Idle
    );
}

/// 侧栏展开后不该自己变窄。
///
/// 回归 gpui-component 的这条坑：`ResizablePanel` 在 `visible(false)` 时 render 直接
/// `return div()`，既不 prepaint 也不写 `ResizableState::sizes`，于是侧栏收起期间 sizes
/// 停在陈旧的 `[侧栏宽, 容器全宽]`，总和远大于容器；此后只要容器尺寸一变
/// （启动后更新检查回来改状态栏、窗口 resize 都算），`ResizablePanelGroup` 就按
/// `size / total` 的比例重分配，把侧栏压窄——用户看到的就是「展开几秒后自己缩了一点」。
///
/// 三帧分别对应：收起态记下「主工作区占满全宽」、展开、容器变窄触发重分配。
#[gpui_kit::test]
fn sidebar_keeps_its_width_when_the_container_resizes(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    // 聚焦中的 Input 渲染时会调 macOS 的 set_text_content_type，测试窗口没有真实句柄
    cx.update(|window, cx| window.blur(cx));

    let draw = |cx: &mut VisualTestContext, width: f32| {
        let element = ws.clone();
        cx.draw(point(px(0.), px(0.)), size(px(width), px(800.)), |_, _| {
            element.into_any_element()
        });
    };

    // 默认收起：这一帧让 ResizableState 记下「主工作区独占全宽」
    draw(cx, 1200.);
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.toggle_sidebar(cx)));
    draw(cx, 1200.);
    // 容器宽度一变就会触发 adjust_to_container_size —— 漂移原本发生在这里
    draw(cx, 1100.);

    cx.read(|app| {
        let ws = ws.read(app);
        assert!(!ws.sidebar_collapsed(), "侧栏应当是展开的");
        let sizes = ws.sidebar_panel_sizes(app);
        assert_eq!(sizes.len(), 2, "工作区就两个 panel：侧栏与主区");
        assert!(
            (sizes[0] - SIDEBAR_DEFAULT_WIDTH).abs() < 1.0,
            "侧栏被重分配压成了 {} px，应当保持 {SIDEBAR_DEFAULT_WIDTH} px",
            sizes[0]
        );
    });
}

/// 回归「点开侧栏后过几秒自己变窄」的真正路径——上面那条测的是
/// `adjust_to_container_size` 的比例重分配（状态层），这条测的是 flex 收缩（样式层），
/// 两者独立：`ResizableState::sizes` 全程不动，缩的是渲染出来的宽度。
///
/// 机制：启动后 `sizes` 里是占位的 `PANEL_MIN_SIZE`；首次展开的那一帧 prepaint 把
/// 占位值覆写成 `Some(实测宽)`。而 `ResizablePanel` 只在 size 为 `None` 时才给自己
/// `flex_none`——一旦是 `Some`，面板就带着 `flex_grow:1 + 默认 flex_shrink:1` 参与
/// 布局，主区（flex_basis = 容器全宽）在下一次 Workspace 重新 render 时把它压掉
/// 约 60 px。「过几秒」= 等到下一个触发重绘的事件（启动后的更新检查回调、任意点击）。
#[gpui_kit::test]
fn sidebar_holds_rendered_width_after_first_expand(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    // 聚焦中的 Input 渲染时会调 macOS 的 set_text_content_type，测试窗口没有真实句柄
    cx.update(|window, cx| window.blur(cx));

    let draw = |cx: &mut VisualTestContext| {
        let element = ws.clone();
        cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
            element.into_any_element()
        });
    };

    // 默认收起：这一帧主区被量成容器全宽，侧栏的 sizes 槽位停在占位值
    draw(cx);
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.toggle_sidebar(cx)));
    // 展开后的第一帧：panel size 还是 None（flex_none 生效），量出精确宽度，
    // 但 prepaint 把占位值覆写成了 Some
    draw(cx);
    let expanded = cx
        .debug_bounds("sidebar-panel")
        .expect("展开后侧栏应当画了出来")
        .size
        .width;
    assert_eq!(expanded, px(SIDEBAR_DEFAULT_WIDTH), "展开当帧就不该被压窄");

    // 模拟任意一次触发 Workspace 重绘的事件（现实里是启动几秒后更新检查回来）
    cx.update(|_, cx| ws.update(cx, |_, cx| cx.notify()));
    draw(cx);
    let after = cx
        .debug_bounds("sidebar-panel")
        .expect("重绘后侧栏应当还在")
        .size
        .width;
    assert_eq!(after, expanded, "重绘后侧栏不该自己变窄");
}

/// 「启动即展开」的姊妹洞：第一帧两个 panel 的占位值**都**会被覆写成 `Some`，
/// 「任一 panel 为 None 就不做比例重分配」的保护随之失效——此后窗口宽度一变，
/// `adjust_to_container_size` 就按 size/total 把侧栏一起缩放，而不是只伸缩主区。
#[gpui_kit::test]
fn sidebar_holds_width_when_restored_expanded_and_window_resizes(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    store.write_workspace(WorkspaceState {
        sidebar_collapsed: false,
        sidebar_width: Some(SIDEBAR_DEFAULT_WIDTH),
        ..Default::default()
    });
    assert!(store.flush());
    let loaded = store.load_all();
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.update(|window, cx| window.blur(cx));

    let draw = |cx: &mut VisualTestContext, width: f32| {
        let element = ws.clone();
        cx.draw(point(px(0.), px(0.)), size(px(width), px(800.)), |_, _| {
            element.into_any_element()
        });
    };

    draw(cx, 1200.);
    // 容器宽度一变就触发 adjust_to_container_size
    draw(cx, 1000.);
    cx.update(|_, cx| ws.update(cx, |_, cx| cx.notify()));
    draw(cx, 1000.);
    let after = cx
        .debug_bounds("sidebar-panel")
        .expect("侧栏应当画了出来")
        .size
        .width;
    assert_eq!(
        after,
        px(SIDEBAR_DEFAULT_WIDTH),
        "窗口变窄后侧栏应保持固定宽度，只伸缩主区"
    );
}

/// 换行是**全局**偏好而不是每个 Tab 各管各的：在一个 Tab 上按下开关，其余 Tab 的
/// 编辑器下一帧就得跟上。同步走的是 `render` 里比对缓存——`set_soft_wrap` 需要
/// `Window`，而 `settings::update` 只拿得到 `App`，没法在改设置的当场推给所有 Tab。
#[gpui_kit::test]
fn wrap_preference_is_global_and_reaches_every_tab(cx: &mut TestAppContext) {
    let cx = init(cx);
    let first = new_tab(cx);
    let second = new_tab(cx);

    // 默认：请求体换行（自己写的 JSON，横向找行尾更烦），响应体不换行（保持行对齐好扫）
    cx.read(|app| {
        assert_eq!(first.read(app).applied_wrap(), (true, false));
        assert_eq!(second.read(app).applied_wrap(), (true, false));
    });

    cx.update(|_, cx| first.update(cx, |t, cx| t.toggle_request_wrap(cx)));
    cx.read(|app| assert!(!settings::settings(app).wrap_request_body));

    draw_tab(&first, cx);
    draw_tab(&second, cx);
    cx.read(|app| {
        assert_eq!(first.read(app).applied_wrap(), (false, false));
        assert_eq!(
            second.read(app).applied_wrap(),
            (false, false),
            "另一个 Tab 的编辑器也要跟上全局偏好"
        );
    });
}

/// 响应体换行只在 A 档（只读 Editor）可用；没有响应、或大响应走按行虚拟化时都不可用。
/// `uniform_list` 要求所有行等高，换行会直接打破这个前提。
#[gpui_kit::test]
fn response_wrap_is_unavailable_without_an_editor_tier_body(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.read(|app| {
        assert!(
            !tab.read(app).response_wrap_available(),
            "还没有响应时没什么可换行的"
        );
    });
}

/// 标签右键菜单的三个动作。都不弹二次确认——草稿本来就随时落盘，
/// 「关闭即删草稿」是 `close_tab` 早就定下的语义。
#[gpui_kit::test]
fn tab_menu_actions_duplicate_and_close(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            for _ in 0..3 {
                ws.new_tab(window, cx);
            }
        })
    });
    cx.read(|app| assert_eq!(ws.read(app).tab_count(), 4));

    // 复制指定下标（而不是当前）：副本插在源右侧并成为当前
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.duplicate_tab(0, window, cx)));
    cx.read(|app| {
        assert_eq!(ws.read(app).tab_count(), 5);
        assert_eq!(ws.read(app).active_index(), 1, "副本插在源 Tab 右侧并激活");
    });

    // 关闭其他：留下的必须是指定的那一个，不能因为删除时下标前移而删错
    let keep_id = cx.read(|app| ws.read(app).tab_at(2).read(app).id);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_other_tabs(2, window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 1);
        assert_eq!(
            ws.tab_at(0).read(app).id,
            keep_id,
            "留下的应当是第 2 个 Tab"
        );
        assert_eq!(ws.active_index(), 0);
    });

    // 关闭所有：工作区不留空窗，补一个全新的空 Tab
    let before = cx.read(|app| ws.read(app).tab_at(0).read(app).id);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_all_tabs(window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 1, "关光之后要补一个新 Tab");
        assert_ne!(ws.tab_at(0).read(app).id, before, "补的是全新的 Tab");
    });

    // 关掉的 Tab 的草稿文件都得删干净，否则重启会诈尸
    assert!(store.flush());
    let loaded = store.load_all();
    assert_eq!(loaded.drafts.len(), 1, "只该剩下最后那个新 Tab 的草稿");
}

/// 多行模式：三行为一页，左右按钮翻页，切换行数会写进 workspace.json。
#[gpui_kit::test]
fn tab_rows_toggle_pages_through_tabs_and_persists(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            for _ in 0..15 {
                ws.new_tab(window, cx);
            }
        })
    });
    cx.update(|window, cx| window.blur(cx));

    cx.read(|app| assert_eq!(ws.read(app).tab_rows(), 1, "默认单行"));
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.toggle_tab_rows(cx)));
    cx.read(|app| assert_eq!(ws.read(app).tab_rows(), MAX_TAB_ROWS));

    // 画一帧，标签区才量得到可用宽度（900 px 减去新建按钮与环境切换器等控件后还剩多少，
    // 不摆死成常量——控件多一个 / 宽一点都不该让这条测试跟着改数字）
    let ws_element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
        ws_element.into_any_element()
    });
    cx.read(|app| {
        let width = ws.read(app).strip_width();
        assert!(width > 0., "画过一帧后应当量到宽度");
        assert!(
            tabs_per_page(width, MAX_TAB_ROWS) < 16,
            "16 个标签在 900 px 下装不进一页，否则这条测不到翻页"
        );
    });

    // 翻到下一页，再翻回来；两端都不该越界。`toggle_tab_rows` 那一下是在布局量出来
    // 之前调的 `reveal_active_tab`（`strip_width` 还是 0），算出来的页码本来就偏大，
    // 所以这一步的期望值不是「+1」，而是「撞到量出真实宽度后的末页就停住」。
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.step_tabs(1, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        let pages = page_count(
            ws.tab_count(),
            tabs_per_page(ws.strip_width(), MAX_TAB_ROWS),
        );
        assert_eq!(ws.tab_page(), pages - 1, "翻到底就停住，不越界");
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            for _ in 0..10 {
                ws.step_tabs(1, cx);
            }
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        let pages = page_count(
            ws.tab_count(),
            tabs_per_page(ws.strip_width(), MAX_TAB_ROWS),
        );
        assert_eq!(ws.tab_page(), pages - 1, "翻到底就停住，不越界");
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            for _ in 0..10 {
                ws.step_tabs(-1, cx);
            }
        })
    });
    cx.read(|app| assert_eq!(ws.read(app).tab_page(), 0, "翻回第一页就停住"));

    // 激活一个在后面几页的标签，视图要跟着翻过去。
    // 先切到第一个：最后新建的 Tab 本来就是当前项，直接 activate 它是空操作。
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(0, window, cx)));
    cx.read(|app| assert_eq!(ws.read(app).tab_page(), 0));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(15, window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        let per_page = tabs_per_page(ws.strip_width(), MAX_TAB_ROWS);
        assert_eq!(ws.tab_page(), 15 / per_page, "激活的标签必须在当前页里");
    });

    assert!(store.flush());
    let state = read_workspace(&store).expect("workspace.json written");
    assert_eq!(state.tab_rows, MAX_TAB_ROWS, "行数偏好要落盘");
}
/// 写 `count` 份草稿加一份 workspace.json，第 `active` 个为激活项；返回按顺序排好的 id。
///
/// URL 特意写长：单行模式下标签宽度是「内容撑开、上限 `TAB_WIDTH`」，短标题会让 16 个标签
/// 挤得下一屏，这条测试也就测不到滚动了。
fn write_tabs_with_active(store: &Store, count: usize, active: usize, tab_rows: u8) -> Vec<Ulid> {
    let ids: Vec<Ulid> = (0..count).map(|_| Ulid::generate()).collect();
    for (i, id) in ids.iter().enumerate() {
        store.write_draft(TabDraft {
            id: *id,
            draft: RequestDraft {
                url: format!("https://api.test/a/rather/long/path/segment/{i}"),
                ..Default::default()
            },
            saved_id: None,
            dirty: false,
            folder: None,
            environment: getcat_core::model::TabEnvironment::Inherit,
        });
    }
    store.write_workspace(WorkspaceState {
        tab_order: ids.clone(),
        active: Some(ids[active]),
        sidebar_width: None,
        sidebar_collapsed: true,
        theme: ThemePref::System,
        split: SplitDirection::default(),
        tab_rows,
        expanded_folders: Vec::new(),
        dock_layout: None,
        active_environment: None,
        pinned_tabs: Vec::new(),
    });
    assert!(store.flush());
    ids
}

/// 走 `frames` 帧真实帧序：每帧**先**跑 `on_next_frame` 回调**再**画。
///
/// 顺序必须与 gpui 的帧循环一致（回调在 `window.draw` 之前，zed e0931d5
/// `crates/gpui/src/window.rs:1592`）——`restore` 发生在首帧之前，只有照这个顺序泵帧，
/// 才复现得出「第一层回调触发时还什么都没画」这个前提。
fn pump_frames(ws: &Entity<Workspace>, frames: usize, cx: &mut VisualTestContext) {
    for _ in 0..frames {
        cx.update(|window, cx| window.simulate_next_frame(cx));
        let element = ws.clone();
        cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
            element.into_any_element()
        });
    }
}

/// 重启后激活的标签在靠后的一页：多行模式下画完首帧必须自动翻到它所在那页。
#[gpui_kit::test]
fn restore_reveals_active_tab_page_in_multi_row(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    const ACTIVE: usize = 13;
    write_tabs_with_active(&store, 16, ACTIVE, MAX_TAB_ROWS);

    let loaded = store.load_all();
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.update(|window, cx| window.blur(cx));

    // 三帧才够：第一帧出布局，第二帧滚动箭头出现（标签区随之变窄），第三帧偏移才算得准。
    // 多泵一帧留点余量，免得断言钉死在准确的帧数上。
    pump_frames(&ws, 4, cx);

    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.active_index(), ACTIVE, "激活项应当来自 workspace.json");
        let per_page = tabs_per_page(ws.strip_width(), MAX_TAB_ROWS);
        let want = ACTIVE / per_page;
        assert!(
            want > 0,
            "激活标签得落在第一页之外这条测试才有意义（per_page = {per_page}）"
        );
        assert_eq!(ws.tab_page(), want, "重启后要翻到激活标签所在那页");
    });
}

/// 同一件事的单行版：重启后横向滚动条要把激活的标签滚进视口。
#[gpui_kit::test]
fn restore_scrolls_active_tab_into_view_in_single_row(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    const ACTIVE: usize = 13;
    write_tabs_with_active(&store, 16, ACTIVE, 1);

    let loaded = store.load_all();
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.update(|window, cx| window.blur(cx));

    // 三帧才够：第一帧出布局，第二帧滚动箭头出现（标签区随之变窄），第三帧偏移才算得准。
    // 多泵一帧留点余量，免得断言钉死在准确的帧数上。
    pump_frames(&ws, 4, cx);

    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.active_index(), ACTIVE, "激活项应当来自 workspace.json");
        let scroll = ws.tab_scroll();
        let offset = scroll.offset().x;
        let viewport = scroll.bounds();
        let item = scroll
            .bounds_for_item(ACTIVE)
            .expect("画过一帧后每个标签都该量到布局");
        assert!(
            viewport.size.width < item.right() - scroll.bounds().left(),
            "16 个长标签在 900 px 下必须溢出，否则这条测不到滚动"
        );
        // `child_bounds` 记的是没套滚动偏移的布局位置，可视区判定要自己加回 offset
        // （与 gpui `ScrollHandle::scroll_to_active_item` 的口径一致）
        assert!(
            item.left() + offset >= viewport.left() - px(0.5)
                && item.right() + offset <= viewport.right() + px(0.5),
            "重启后激活标签要落在可视区内：item = {item:?}，offset = {offset:?}，viewport = {viewport:?}"
        );
    });
}

/// Closing a tab on another page must not pull the strip back to the active tab (multi-row);
/// clicking the page indicator does that on demand, and closing the active tab reveals the new one.
#[gpui_kit::test]
fn closing_inactive_tab_keeps_current_page_in_multi_row(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    const ACTIVE: usize = 13;
    write_tabs_with_active(&store, 16, ACTIVE, MAX_TAB_ROWS);
    let loaded = store.load_all();
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.update(|window, cx| window.blur(cx));
    pump_frames(&ws, 4, cx);

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            for _ in 0..10 {
                ws.step_tabs(-1, cx);
            }
        })
    });
    cx.read(|app| assert_eq!(ws.read(app).tab_page(), 0, "browsing page 1"));

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(0, window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.tab_count(), 15);
        assert_eq!(
            ws.tab_page(),
            0,
            "closing an inactive tab must not change the page"
        );
    });

    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.reveal_active_tab_now(cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        let per_page = tabs_per_page(ws.strip_width(), MAX_TAB_ROWS);
        assert!(ws.tab_page() > 0);
        assert_eq!(ws.tab_page(), ws.active_index() / per_page);
    });

    // Closing the active tab itself still reveals the tab that becomes active.
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.step_tabs(-1, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            let active = ws.active_index();
            ws.close_tab(active, window, cx)
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        let per_page = tabs_per_page(ws.strip_width(), MAX_TAB_ROWS);
        assert_eq!(ws.tab_page(), ws.active_index() / per_page);
    });
}

/// Single-row version: closing an inactive tab leaves the horizontal scroll where it is.
#[gpui_kit::test]
fn closing_inactive_tab_keeps_scroll_in_single_row(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    write_tabs_with_active(&store, 16, 13, 1);
    let loaded = store.load_all();
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.update(|window, cx| window.blur(cx));
    pump_frames(&ws, 4, cx);

    cx.read(|app| ws.read(app).tab_scroll().set_offset(point(px(0.), px(0.))));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(0, window, cx)));
    pump_frames(&ws, 3, cx);
    cx.read(|app| {
        let offset = ws.read(app).tab_scroll().offset().x;
        assert!(
            offset.abs() < px(1.),
            "scroll must stay at the left edge, got {offset:?}"
        );
    });
}

fn history_entry_with(
    f: impl FnOnce(&mut getcat_core::model::HistoryEntry),
) -> getcat_core::model::HistoryEntry {
    let mut e = history_fixture(Method::Get, "https://api.test/x", Some(200));
    f(&mut e);
    e
}

/// Protocol / environment / source / status filters combine with the text query, and the
/// clear-history retention options remove only what they promise.
#[gpui_kit::test]
fn history_structured_filters_and_retention(cx: &mut TestAppContext) {
    use getcat_core::history::{
        HistoryEnvFilter, HistoryProtocol, HistoryRetention, HistorySource, HistoryStatusGroup,
    };
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let day = 86_400_000_i64;
    let now = getcat_core::model::now_ms();
    let sse = history_entry_with(|e| {
        e.is_sse = true;
        e.env_name = Some("Prod".into());
        e.saved_id = Some(Ulid::generate());
        e.saved_name = Some("Chat".into());
    });
    let temp_fail = history_entry_with(|e| {
        e.status = None;
        e.timestamp = now - 10 * day;
    });
    let old = history_entry_with(|e| e.timestamp = now - 40 * day);
    let very_old = history_entry_with(|e| e.timestamp = now - 100 * day);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            for e in [&sse, &temp_fail, &old, &very_old] {
                ws.record_history(e.clone(), cx);
            }
            ws.open_sidebar_section(SidebarSection::History, cx);
            ws.toggle_history_filters(cx);
            let _ = window;
        })
    });
    let ids = |cx: &mut VisualTestContext| {
        cx.read(|app| {
            ws.read(app)
                .visible_history()
                .iter()
                .map(|h| h.id)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(ids(cx).len(), 4);

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_protocol_filter(Some(HistoryProtocol::Sse), cx)
        })
    });
    assert_eq!(ids(cx), vec![sse.id]);
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.reset_history_filters(cx)));
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_env_filter(HistoryEnvFilter::Named("prod".into()), cx)
        })
    });
    assert_eq!(ids(cx), vec![sse.id]);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_env_filter(HistoryEnvFilter::None, cx)
        })
    });
    assert_eq!(ids(cx).len(), 3);
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.reset_history_filters(cx)));
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_source_filter(Some(HistorySource::Saved), cx)
        })
    });
    assert_eq!(ids(cx), vec![sse.id]);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_source_filter(Some(HistorySource::Temporary), cx);
            ws.set_history_status_filter(Some(HistoryStatusGroup::Error), cx);
        })
    });
    assert_eq!(ids(cx), vec![temp_fail.id]);
    // Structured filters AND the text query.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_status_filter(None, cx);
            ws.set_history_filter("failed", window, cx);
        })
    });
    assert_eq!(ids(cx), vec![temp_fail.id]);
    cx.read(|app| assert_eq!(ws.read(app).history_filter().active_count(), 1));

    // Render smoke test with the filter bar open, in both themes.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_filter("", window, cx);
            ws.reset_history_filters(cx);
        })
    });
    for mode in [
        gpui_kit::component::ThemeMode::Light,
        gpui_kit::component::ThemeMode::Dark,
    ] {
        cx.update(|_, cx| Theme::change(mode, None, cx));
        let element = ws.clone();
        cx.draw(point(px(0.), px(0.)), size(px(1200.), px(760.)), |_, _| {
            element.into_any_element()
        });
    }

    // Each retention option removes only its own slice.
    let count = |cx: &mut VisualTestContext| cx.read(|app| ws.read(app).history().len());
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.clear_history_by_retention(HistoryRetention::OlderThan90Days, cx)
        })
    });
    assert_eq!(count(cx), 3);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.clear_history_by_retention(HistoryRetention::OlderThan30Days, cx)
        })
    });
    assert_eq!(count(cx), 2);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.clear_history_by_retention(HistoryRetention::OlderThan7Days, cx)
        })
    });
    assert_eq!(count(cx), 1);
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.clear_history(cx)));
    assert_eq!(count(cx), 0);
    assert!(store.flush());
    assert!(store.load_all().history.is_empty());
}

/// The clear-history dialog needs entries to offer anything, opens over the workspace and draws.
#[gpui_kit::test]
fn clear_history_dialog_opens_and_draws(cx: &mut TestAppContext) {
    init_globals(cx);
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::new(window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot
        .borrow_mut()
        .take()
        .expect("workspace created in the root");

    // Nothing to clear: no dialog.
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_clear_history_dialog(window, cx)));
    cx.update(|window, cx| assert!(!window.has_active_dialog(cx)));

    let old = history_entry_with(|e| e.timestamp = getcat_core::model::now_ms() - 40 * 86_400_000);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.record_history(old.clone(), cx);
            ws.open_clear_history_dialog(window, cx);
        })
    });
    cx.update(|window, cx| {
        let _ = window.draw(cx);
        assert!(window.has_active_dialog(cx));
    });
}

/// An in-flight request shows up in the running list, can be stopped from it, and the activity
/// pulse tells the workspace to refresh.
#[gpui_kit::test]
fn running_activities_list_and_stop_in_flight_requests(cx: &mut TestAppContext) {
    use crate::state::request_tab::ActivityPulse;
    use crate::state::response::CancelFlag;
    use crate::state::workspace::{HistoryViewMode, RunningActivity};
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.read(|app| assert!(ws.read(app).running_activities(app).is_empty()));

    let tab = cx.read(|app| ws.read(app).active_tab());
    let id = cx.read(|app| tab.read(app).id);
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.response = ResponseState::InFlight {
                started: Instant::now(),
                received: 2048,
                total: None,
                live: None,
                live_view: None,
                timeline: None,
                _tasks: Vec::new(),
                _cancel: CancelFlag::new(),
            };
            cx.notify();
        })
    });
    cx.read(|app| {
        let running = ws.read(app).running_activities(app);
        assert_eq!(running.len(), 1);
        match &running[0] {
            RunningActivity::Tab {
                id: got, detail, ..
            } => {
                assert_eq!(*got, id);
                assert!(detail.contains("KB"), "{detail}");
            }
            other => panic!("unexpected {other:?}"),
        }
    });

    // Render the panel in the "All" and "Running" views.
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section(SidebarSection::History, cx)
        })
    });
    for view in [HistoryViewMode::All, HistoryViewMode::Running] {
        cx.update(|_, cx| ws.update(cx, |ws, cx| ws.set_history_view(view, cx)));
        let element = ws.clone();
        cx.draw(point(px(0.), px(0.)), size(px(1200.), px(760.)), |_, _| {
            element.into_any_element()
        });
    }

    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.stop_running_tab(id, cx)));
    cx.read(|app| {
        assert!(ws.read(app).running_activities(app).is_empty());
        assert!(matches!(
            tab.read(app).response,
            ResponseState::Failed {
                error: RequestError::Cancelled,
                ..
            }
        ));
        assert!(app.try_global::<ActivityPulse>().is_some_and(|p| p.0 > 0));
    });
    // Stopping with nothing running is a no-op.
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.stop_all_running(cx)));
}

/// 粘一条 curl → 解析 → 导入成新 Tab。整条链路走一遍。
#[gpui_kit::test]
fn importing_a_curl_command_opens_a_new_tab(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    // 当前 Tab 先填点东西：导入不该把它冲掉
    let original = cx.read(|app| ws.read(app).active_tab());
    change_url(&original, "https://api.test/keep-me", cx);

    let cmd = r#"curl -X POST 'https://api.example.com/v1/users?page=2' \
  -H 'Content-Type: application/json' \
  -H 'X-Token: abc' \
  --data-raw '{"name":"cat"}' \
  --compressed"#;
    cx.update(|window, cx| {
        let sheet = ws.update(cx, |ws, cx| ws.ensure_curl_sheet(window, cx));
        sheet.update(cx, |sheet, cx| sheet.set_text_for_test(cmd, window, cx))
    });

    // 解析结果先在抽屉里显示，运行时选项如实报出来
    cx.read(|app| {
        let sheet = ws.read(app).curl_sheet.as_ref().unwrap().read(app);
        assert!(sheet.error().is_none());
        let draft = sheet.draft().expect("解析成功");
        assert_eq!(draft.method, Method::Post);
        assert_eq!(draft.url, "https://api.example.com/v1/users");
        assert_eq!(sheet.warnings().len(), 1, "--compressed 属于发送设置");
    });

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.import_curl(window, cx)));

    cx.read(|app| {
        let w = ws.read(app);
        assert_eq!(w.tab_count(), 2, "导入开的是新 Tab");
        let tab = w.active_tab().read(app);
        assert!(tab.dirty, "导入的 Tab 是未保存状态");
        assert_eq!(tab.saved_id, None);
        // 原来的 Tab 原样保留
        assert_eq!(
            w.tab_at(0).read(app).url.read(app).value(),
            "https://api.test/keep-me"
        );
    });

    // 抽屉清空，下次打开不会还留着上一条命令
    cx.read(|app| {
        assert!(
            ws.read(app)
                .curl_sheet
                .as_ref()
                .unwrap()
                .read(app)
                .draft()
                .is_none()
        )
    });

    // 新 Tab 的草稿要落盘，重启后还在
    assert!(store.flush());
    let drafts = store.load_all().drafts;
    assert!(
        drafts
            .iter()
            .any(|d| d.draft.url == "https://api.example.com/v1/users"),
        "导入的请求没有落草稿"
    );
}

/// 解析不出来时不能给出草稿——「导入」按钮就是靠它置灰的。
#[gpui_kit::test]
fn a_command_that_is_not_curl_yields_no_draft(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let sheet = cx.update(|window, cx| ws.update(cx, |ws, cx| ws.ensure_curl_sheet(window, cx)));

    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.set_text_for_test("wget https://x.com", window, cx)
        })
    });
    cx.read(|app| {
        let s = sheet.read(app);
        assert!(s.draft().is_none());
        assert!(s.error().is_some());
    });

    // 导入是空操作，不会凭空开 Tab
    let before = cx.read(|app| ws.read(app).tab_count());
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.import_curl(window, cx)));
    cx.read(|app| assert_eq!(ws.read(app).tab_count(), before));

    // 清空输入后回到「没有内容」而不是「解析失败」
    cx.update(|window, cx| sheet.update(cx, |s, cx| s.set_text_for_test("", window, cx)));
    cx.read(|app| {
        let s = sheet.read(app);
        assert!(s.draft().is_none());
        assert!(s.error().is_none(), "空输入不是错误");
    });
}

/// `debug_bounds` 只收 `&'static str`；测试里按 id 拼出来的选择器泄漏一下无妨。
fn leak(selector: String) -> &'static str {
    Box::leak(selector.into_boxed_str())
}

/// 存一条新请求（当前 Tab 改 URL 后另存），返回其 id。
fn save_new(
    ws: &Entity<Workspace>,
    name: &str,
    url: &str,
    folder: Option<Ulid>,
    cx: &mut VisualTestContext,
) -> Ulid {
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, url, cx);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), name.into(), folder, cx)
        })
    })
    .unwrap()
}

/// 组织操作（移动请求 / 改名文件夹 / 删除文件夹保留内容）不碰 updated_at（spec §3）：
/// updated_at 表达「内容何时改过」，组织操作不算，列表排序因此不被搅乱。
#[gpui_kit::test]
fn organizing_saved_requests_rewrites_files_without_touching_updated_at(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let id = save_new(&ws, "甲", "https://api.test/a", None, cx);
    let before = cx.read(|app| ws.read(app).saved()[0].updated_at);
    let folder = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "订单", cx)))
        .unwrap();

    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.move_saved_to_folder(id, Some(folder), cx)));
    assert!(store.flush());
    let loaded = store.load_all();
    assert_eq!(loaded.requests[0].folder, Some(folder));
    assert_eq!(loaded.requests[0].updated_at, before, "移动不碰 updated_at");

    // 改名只改 collections.json，请求文件不变
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.rename_folder(folder, "  订单v2 ", cx)))
        .unwrap();
    assert!(store.flush());
    let loaded = store.load_all();
    assert_eq!(
        loaded.collections.unwrap().folders[0].name,
        "订单v2",
        "trim 后生效"
    );
    assert_eq!(loaded.requests[0].folder, Some(folder));

    // 删除文件夹（保留内容）：请求回到根，请求不删
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.delete_folder(folder, DeleteFolderMode::KeepContents, cx)
        })
    });
    assert!(store.flush());
    let loaded = store.load_all();
    assert_eq!(loaded.requests.len(), 1);
    assert_eq!(loaded.requests[0].folder, None);
    assert_eq!(loaded.requests[0].updated_at, before);
}

#[gpui_kit::test]
fn create_rename_and_reject_duplicate_sibling_names(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let result = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let a = ws.create_folder(None, "Orders", cx).unwrap();
            let b = ws.create_folder(None, "Users", cx).unwrap();
            assert_eq!(
                ws.create_folder(None, "orders", cx),
                Err(FolderError::NameTaken)
            );
            assert_eq!(
                ws.create_folder(None, "   ", cx),
                Err(FolderError::EmptyName)
            );
            // 不同父级下同名可以
            assert!(ws.create_folder(Some(a), "Users", cx).is_ok());
            assert_eq!(
                ws.rename_folder(b, "ORDERS", cx),
                Err(FolderError::NameTaken)
            );
            // 改成自己的名字（只变大小写）可以
            ws.rename_folder(a, "ORDERS", cx)
        })
    });
    assert_eq!(result, Ok(()));
}

#[gpui_kit::test]
fn moving_folder_into_descendant_is_rejected(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (a, c) = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let a = ws.create_folder(None, "A", cx).unwrap();
            let b = ws.create_folder(Some(a), "B", cx).unwrap();
            let c = ws.create_folder(Some(b), "C", cx).unwrap();
            (a, c)
        })
    });
    assert!(store.flush());
    let before = store.load_all().collections;
    let result = cx.update(|_, cx| ws.update(cx, |ws, cx| ws.move_folder(a, Some(c), cx)));
    assert_eq!(result, Err(FolderError::Cycle));
    let result = cx.update(|_, cx| ws.update(cx, |ws, cx| ws.move_folder(a, Some(a), cx)));
    assert_eq!(result, Err(FolderError::Cycle));
    assert!(store.flush());
    assert_eq!(store.load_all().collections, before, "磁盘不变");
    // 往上挪是可以的
    let result = cx.update(|_, cx| ws.update(cx, |ws, cx| ws.move_folder(c, None, cx)));
    assert_eq!(result, Ok(()));
    cx.read(|app| assert_eq!(collections::collections(app).get(c).unwrap().parent, None));
}

#[gpui_kit::test]
fn delete_folder_keep_contents_lifts_children(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (a, b, dup) = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let a = ws.create_folder(None, "A", cx).unwrap();
            let b = ws.create_folder(Some(a), "B", cx).unwrap();
            // 与 A 的父级（根）里已有的名字重名：上移时自动改名
            let dup = ws.create_folder(Some(a), "Z", cx).unwrap();
            ws.create_folder(None, "Z", cx).unwrap();
            (a, b, dup)
        })
    });
    let r = save_new(&ws, "r", "https://api.test/r", Some(a), cx);
    cx.update(|_, cx| {
        variables::update(cx, |s| {
            s.folders.insert(a, vec![Variable::new("k", "v")]);
        })
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.delete_folder(a, DeleteFolderMode::KeepContents, cx)
        })
    });
    cx.read(|app| {
        let tree = collections::collections(app);
        assert!(tree.get(a).is_none());
        assert_eq!(tree.get(b).unwrap().parent, None);
        assert_eq!(tree.get(dup).unwrap().name, "Z (2)");
        let saved = ws.read(app).saved();
        assert_eq!(saved.iter().find(|s| s.id == r).unwrap().folder, None);
        assert!(variables::variables(app).folder_vars(a).is_empty());
    });
}

#[gpui_kit::test]
fn delete_folder_with_contents_removes_requests_and_vars(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (a, b, keep) = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let a = ws.create_folder(None, "A", cx).unwrap();
            let b = ws.create_folder(Some(a), "B", cx).unwrap();
            let keep = ws.create_folder(None, "Keep", cx).unwrap();
            (a, b, keep)
        })
    });
    let in_b = save_new(&ws, "in-b", "https://api.test/b", Some(b), cx);
    let kept = save_new(&ws, "kept", "https://api.test/k", Some(keep), cx);
    cx.update(|_, cx| {
        variables::update(cx, |s| {
            s.folders.insert(b, vec![Variable::new("k", "v")]);
            s.folders.insert(keep, vec![Variable::new("k", "v")]);
        })
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.delete_folder(a, DeleteFolderMode::DeleteContents, cx)
        })
    });
    cx.read(|app| {
        let tree = collections::collections(app);
        assert!(tree.get(a).is_none() && tree.get(b).is_none());
        assert!(tree.get(keep).is_some());
        let ids: Vec<Ulid> = ws.read(app).saved().iter().map(|r| r.id).collect();
        assert!(!ids.contains(&in_b));
        assert!(ids.contains(&kept));
        // 打开着被删请求的 Tab 退化为未保存
        let tab = ws.read(app).active_tab();
        assert!(tab.read(app).saved_id != Some(in_b));
        let sets = variables::variables(app);
        assert!(sets.folder_vars(b).is_empty());
        assert_eq!(sets.folder_vars(keep).len(), 1);
    });
    assert!(store.flush());
    assert_eq!(store.load_all().requests.len(), 1);
}

#[gpui_kit::test]
fn request_with_dangling_folder_is_uncategorized(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ghost = Ulid::generate();
    let mut request = SavedRequest::new(
        "ghost",
        RequestDraft {
            url: "http://h/{{x}}".into(),
            ..Default::default()
        },
    );
    request.folder = Some(ghost);
    store.write_request(request.clone());
    assert!(store.flush());
    let loaded = store.load_all();
    cx.update(|_, cx| {
        variables::update(cx, |s| {
            s.globals.push(Variable::new("x", "global"));
            s.folders.insert(ghost, vec![Variable::new("x", "ghost")]);
        })
    });
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_saved(request.id, window, cx)));
    cx.read(|app| {
        let rows = ws.read(app).tree_rows(app);
        assert_eq!(rows, vec![TreeRow::Request { index: 0, depth: 0 }]);
        let tab = ws.read(app).active_tab();
        let chain = collections::chain(app, tab.read(app).saved_folder);
        assert!(chain.is_empty());
        let r = variables::resolve(app, &chain, request.draft.clone());
        assert_eq!(r.draft.url, "http://h/global");
    });
}

/// 旧版数据（请求带 group、variables.json 里有分类变量）启动后迁移成根文件夹，磁盘随之改写。
#[gpui_kit::test]
fn legacy_groups_are_migrated_on_startup(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let mut request = SavedRequest::new("old", RequestDraft::default());
    request.group = Some("订单".into());
    store.write_request(request.clone());
    let mut sets = getcat_core::model::VariableSets::default();
    sets.groups
        .insert("订单".into(), vec![Variable::new("code", "418")]);
    store.write_variables(sets.clone());
    assert!(store.flush());
    let mut loaded = store.load_all();
    cx.update(|_, cx| {
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        collections::migrate_loaded(cx, &mut loaded);
    });
    let folder = cx.read(|app| {
        let tree = collections::collections(app);
        assert_eq!(tree.folders.len(), 1);
        assert_eq!(tree.folders[0].name, "订单");
        let id = tree.folders[0].id;
        assert_eq!(variables::variables(app).folder_vars(id)[0].value, "418");
        id
    });
    assert_eq!(loaded.requests[0].folder, Some(folder));
    assert!(store.flush());
    let on_disk = store.load_all();
    assert_eq!(on_disk.requests[0].folder, Some(folder));
    assert_eq!(on_disk.requests[0].group, None);
    assert!(on_disk.variables.unwrap().groups.is_empty());
    assert_eq!(on_disk.collections.unwrap().folders.len(), 1);
}

/// collections.json 写不进去时，请求文件不能先丢掉旧分类：否则重启后文件夹不在、分类名也没了。
#[gpui_kit::test]
fn migration_keeps_legacy_group_when_collections_write_fails(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let mut request = SavedRequest::new("old", RequestDraft::default());
    request.group = Some("订单".into());
    store.write_request(request.clone());
    assert!(store.flush());
    let mut loaded = store.load_all();
    // 目标路径是目录：原子替换必然失败
    std::fs::create_dir_all(store.layout().collections_path()).unwrap();
    cx.update(|_, cx| {
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, None, true);
        collections::migrate_loaded(cx, &mut loaded);
    });
    assert!(store.flush());
    assert_eq!(loaded.requests[0].group.as_deref(), Some("订单"));
    assert_eq!(loaded.requests[0].folder, None);
    let on_disk = read_request(&store, request.id).unwrap();
    assert_eq!(on_disk.group.as_deref(), Some("订单"));
}

/// 保存对话框「新建文件夹…」：重名复用已有根文件夹；空名 / 超长报错（对话框据此提示，不再静默存为未归类）。
#[gpui_kit::test]
fn save_dialog_new_folder_reuses_or_rejects(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let first = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.root_folder_for_save("订单", cx)))
        .unwrap();
    let again = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.root_folder_for_save(" 订单 ", cx)))
        .unwrap();
    assert_eq!(first, again);
    let empty = cx.update(|_, cx| ws.update(cx, |ws, cx| ws.root_folder_for_save("  ", cx)));
    assert_eq!(empty, Err(FolderError::EmptyName));
    let long = "x".repeat(200);
    let too_long = cx.update(|_, cx| ws.update(cx, |ws, cx| ws.root_folder_for_save(&long, cx)));
    assert_eq!(too_long, Err(FolderError::TooLong));
    cx.read(|app| assert_eq!(collections::collections(app).folders.len(), 1));
}

/// collections.json / variables.json 在但读不出来（不可落盘）时跳过迁移：
/// 读不出来的那份里可能已有迁移结果，再迁一次会出重复文件夹。
#[gpui_kit::test]
fn migration_is_skipped_when_tree_or_variables_cannot_persist(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let mut request = SavedRequest::new("old", RequestDraft::default());
    request.group = Some("订单".into());
    store.write_request(request);
    assert!(store.flush());
    for (tree_ok, vars_ok) in [(false, true), (true, false)] {
        let mut loaded = store.load_all();
        let out = cx.update(|_, cx| {
            variables::install(cx, None, vars_ok);
            collections::install(cx, None, tree_ok);
            collections::migrate_loaded(cx, &mut loaded)
        });
        assert!(out.is_noop(), "tree_ok={tree_ok} vars_ok={vars_ok}");
        assert_eq!(loaded.requests[0].group.as_deref(), Some("订单"));
        cx.read(|app| assert!(collections::collections(app).folders.is_empty()));
    }
}

/// 展开状态写进 workspace.json，重启后保持。
#[gpui_kit::test]
fn expanded_state_survives_restart(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let a = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "A", cx)))
        .unwrap();
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.toggle_folder(a, cx)));
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.flush_drafts(cx)));
    assert!(store.flush());
    let loaded = store.load_all();
    assert_eq!(loaded.workspace.as_ref().unwrap().expanded_folders, vec![a]);
    let ws2 = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.read(|app| assert!(ws2.read(app).is_folder_expanded(a)));
}

/// 带 `Root` 与数据目录的工作区窗口：点击 / 拖拽这类要走真实命中测试的侧栏测试用。
fn workspace_in_root_window(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, &mut VisualTestContext, Store, TempDir) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with_delay(dir.path().to_path_buf(), Duration::ZERO).unwrap();
    cx.update(|cx| store::install(cx, Ok(store.clone())));
    init_globals(cx);
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::new(window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot
        .borrow_mut()
        .take()
        .expect("workspace created inside the root view");
    (ws, cx, store, dir)
}

fn draw_window(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

/// 建 A ⊃ B 两层，B 里一条 deep、根上一条 loose，侧栏展开并全部折叠；返回 (a, b, deep, loose)。
fn tree_fixture(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> (Ulid, Ulid, Ulid, Ulid) {
    let (a, b) = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let a = ws.create_folder(None, "A", cx).unwrap();
            let b = ws.create_folder(Some(a), "B", cx).unwrap();
            (a, b)
        })
    });
    let deep = save_new(ws, "deep", "https://api.test/d", Some(b), cx);
    let loose = save_new(ws, "loose", "https://api.test/l", None, cx);
    // 保存进 B 时自动展开了 A、B；先全部折起来，并打开侧栏
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.toggle_folder(a, cx);
            ws.toggle_folder(b, cx);
            if ws.sidebar_collapsed() {
                ws.toggle_sidebar(cx);
            }
        })
    });
    (a, b, deep, loose)
}

fn saved_content_height(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Pixels {
    cx.read(|app| {
        ws.read(app)
            .saved_scroll()
            .0
            .borrow()
            .last_item_size
            .expect("saved list was laid out")
            .contents
            .height
    })
}

/// 侧栏树：文件夹折叠时只见文件夹行，点击展开后子项出现、逐层缩进；所有行同高（issue #3）。
#[gpui_kit::test]
fn saved_tree_draws_nested_folders_with_uniform_rows(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let (a, b, deep, _) = tree_fixture(&ws, cx);
    // 折叠：A + loose 两行
    draw_window(cx);
    assert_eq!(saved_content_height(&ws, cx), px(SAVED_ROW_HEIGHT * 2.));
    assert!(cx.debug_bounds(leak(format!("saved-folder-{a}"))).is_some());
    assert!(cx.debug_bounds(leak(format!("saved-folder-{b}"))).is_none());

    // 点击 A 行展开，再点 B：A、B、deep、loose 四行，同高、逐层缩进
    let a_bounds = cx.debug_bounds(leak(format!("saved-folder-{a}"))).unwrap();
    cx.simulate_click(a_bounds.center(), Modifiers::none());
    draw_window(cx);
    let b_bounds = cx.debug_bounds(leak(format!("saved-folder-{b}"))).unwrap();
    cx.simulate_click(b_bounds.center(), Modifiers::none());
    draw_window(cx);
    assert_eq!(saved_content_height(&ws, cx), px(SAVED_ROW_HEIGHT * 4.));
    let a_row = cx.debug_bounds(leak(format!("saved-folder-{a}"))).unwrap();
    let b_row = cx.debug_bounds(leak(format!("saved-folder-{b}"))).unwrap();
    let deep_row = cx.debug_bounds(leak(format!("saved-row-{deep}"))).unwrap();
    assert_eq!(a_row.size.height, b_row.size.height);
    assert_eq!(b_row.size.height, deep_row.size.height);
    cx.read(|app| {
        let rows = ws.read(app).tree_rows(app);
        let depths: Vec<usize> = rows
            .iter()
            .map(|r| match r {
                TreeRow::Folder { depth, .. } | TreeRow::Request { depth, .. } => *depth,
            })
            .collect();
        assert_eq!(depths, vec![0, 1, 2, 0]);
    });
}

#[gpui_kit::test]
fn saved_search_filters_tree_and_draws(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let (_a, _b, deep, _loose) = tree_fixture(&ws, cx);
    draw_window(cx);

    // Search for nested request name -> ancestors expand automatically and row draws.
    cx.update(|window, cx| {
        let search = ws.read(cx).saved_search.clone();
        search.update(cx, |s, cx| {
            s.set_value("deep", window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    draw_window(cx);
    cx.read(|app| {
        let rows = ws.read(app).tree_rows(app);
        assert_eq!(rows.len(), 3, "A, B, and deep request should be visible");
    });
    assert!(cx.debug_bounds(leak(format!("saved-row-{deep}"))).is_some());

    // Search with no matches draws empty-match state cleanly.
    cx.update(|window, cx| {
        let search = ws.read(cx).saved_search.clone();
        search.update(cx, |s, cx| {
            s.set_value("zzzz-no-match", window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    draw_window(cx);
    cx.read(|app| assert!(ws.read(app).tree_rows(app).is_empty()));

    // Clear search restores collapsed tree.
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.clear_saved_search(window, cx)));
    draw_window(cx);
    cx.read(|app| assert_eq!(ws.read(app).tree_rows(app).len(), 2));
}

#[gpui_kit::test]
fn history_cards_and_compare_mark_draw_cleanly(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let saved_id = Ulid::generate();
    let mut saved_entry =
        history_fixture(Method::Post, "https://api.example.com/v1/orders", Some(200));
    saved_entry.saved_id = Some(saved_id);
    saved_entry.saved_name = Some("Create Order".into());
    saved_entry.env_name = Some("Production Environment".into());
    saved_entry.duration_ms = 142;
    let marked_id = saved_entry.id;

    let mut temp_entry = history_fixture(Method::Get, "http://127.0.0.1:8765/health", None);
    temp_entry.env_name = Some("Local".into());
    temp_entry.duration_ms = 30;

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.record_history(saved_entry, cx);
            ws.record_history(temp_entry, cx);
            ws.mark_history_for_compare(marked_id, cx);
            ws.open_sidebar_section(SidebarSection::History, cx);
        });
    });
    draw_window(cx);

    // Search with no match renders empty-match card cleanly and clears back.
    cx.update(|window, cx| {
        let search = ws.read(cx).history_search.clone();
        search.update(cx, |s, cx| {
            s.set_value("zzzz-no-match", window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    cx.read(|app| assert!(ws.read(app).visible_history_indices().is_empty()));
    draw_window(cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.clear_history_filters_and_search(window, cx)));
    cx.read(|app| assert_eq!(ws.read(app).visible_history_indices().len(), 2));
    draw_window(cx);
}

fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    // 先挪一小段越过拖拽阈值，再到目标
    cx.simulate_mouse_move(
        from + point(px(10.), px(10.)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    draw_window(cx);
}

#[gpui_kit::test]
fn dragging_request_onto_folder_moves_it(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let (a, _, _, loose) = tree_fixture(&ws, cx);
    draw_window(cx);
    let from = cx
        .debug_bounds(leak(format!("saved-row-{loose}")))
        .unwrap()
        .center();
    let to = cx
        .debug_bounds(leak(format!("saved-folder-{a}")))
        .unwrap()
        .center();
    drag(cx, from, to);
    cx.read(|app| {
        let r = ws
            .read(app)
            .saved()
            .iter()
            .find(|r| r.id == loose)
            .unwrap()
            .folder;
        assert_eq!(r, Some(a));
    });
}

#[gpui_kit::test]
fn dragging_folder_onto_its_child_does_nothing(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let (a, b, _, _) = tree_fixture(&ws, cx);
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.toggle_folder(a, cx)));
    draw_window(cx);
    let from = cx
        .debug_bounds(leak(format!("saved-folder-{a}")))
        .unwrap()
        .center();
    let to = cx
        .debug_bounds(leak(format!("saved-folder-{b}")))
        .unwrap()
        .center();
    let before = cx.read(|app| collections::collections(app).clone());
    drag(cx, from, to);
    cx.read(|app| assert_eq!(*collections::collections(app), before));
}

/// 宽度常量按 spec §4.3 调整。
#[test]
fn sidebar_width_constants_match_spec() {
    assert_eq!(SIDEBAR_DEFAULT_WIDTH, 360.);
    assert_eq!(SIDEBAR_MIN_WIDTH, 280.);
    assert_eq!(SIDEBAR_MAX_WIDTH, 560.);
}

/// 没装全局时返回空集；`update` 写盘 + 装全局；无变化不写。
#[gpui_kit::test]
fn variables_update_persists_and_no_change_skips_write(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    cx.read(|app| assert!(variables::variables(app).globals.is_empty()));
    cx.update(|_, app| {
        variables::update(app, |s| s.globals.push(Variable::new("host", "h")));
    });
    assert!(store.flush());
    assert_eq!(store.write_count(), 1);
    let on_disk = store.load_all().variables.unwrap();
    assert_eq!(on_disk.globals[0].value, "h");
    cx.update(|_, app| variables::update(app, |_| {}));
    assert!(store.flush());
    assert_eq!(store.write_count(), 1, "没变化不该再写一次");
}

#[gpui_kit::test]
fn resolve_layers_environment_over_folders_over_global(cx: &mut TestAppContext) {
    let cx = init(cx);
    let (outer, inner) = (Ulid::generate(), Ulid::generate());
    cx.update(|_, app| {
        variables::update(app, |s| {
            s.globals = vec![Variable::new("code", "200"), Variable::new("host", "h")];
            s.folders.insert(
                outer,
                vec![Variable::new("code", "301"), Variable::new("host", "outer")],
            );
            s.folders.insert(inner, vec![Variable::new("code", "418")]);
            let mut env = Environment::new("dev");
            env.variables.push(Variable::new("code", "503"));
            s.active_environment = Some(env.id);
            s.environments.push(env);
        });
    });
    let draft = RequestDraft {
        url: "http://{{host}}/status/{{code}}?x={{nope}}".into(),
        ..Default::default()
    };
    cx.read(|app| {
        let r = variables::resolve(app, &[outer, inner], draft.clone());
        assert_eq!(r.draft.url, "http://outer/status/503?x={{nope}}");
        assert!(r.unresolved.contains("nope"));
        let r = variables::resolve(app, &[], draft.clone());
        assert_eq!(r.draft.url, "http://h/status/503?x={{nope}}");
    });
    cx.update(|_, app| variables::set_active_environment(app, None));
    cx.read(|app| {
        // 近的文件夹优先，远的文件夹补上近的没有的
        assert_eq!(
            variables::resolve(app, &[outer, inner], draft.clone())
                .draft
                .url,
            "http://outer/status/418?x={{nope}}"
        );
        assert_eq!(
            variables::resolve(app, &[], draft.clone()).draft.url,
            "http://h/status/200?x={{nope}}"
        );
    });
}

/// 切换器菜单动作：选环境 → 激活；选「无环境」→ 清空。`environment_label` 直接读全局，
/// 但标签栏要跟着重绘，所以顺带断言 `Workspace` 在全局变化（哪怕不经 `select_environment`）
/// 时也会被 `cx.notify()` 唤醒。
#[gpui_kit::test]
fn environment_switcher_activates_and_clears(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let id = cx.update(|_, app| {
        let mut id = None;
        variables::update(app, |s| {
            let env = Environment::new("dev");
            id = Some(env.id);
            s.environments.push(env);
        });
        id.unwrap()
    });
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.select_environment(Some(id), window, cx)));
    cx.read(|app| {
        assert_eq!(variables::variables(app).active_environment, Some(id));
        assert_eq!(ws.read(app).environment_label(app).as_ref(), "dev");
    });

    // 不经 `select_environment`、直接改全局：`environment_label` 自己读全局，不管有没有
    // 订阅都会返回新值，所以真正要钉住的是「标签栏会不会重绘」——数一数 `Workspace` 收到
    // 几次 `cx.notify()`，而不是再读一遍 `environment_label`（那样订阅摘掉测试也照样绿）。
    let notified = Rc::new(Cell::new(0));
    let counter = notified.clone();
    let _sub = cx.update(|_, cx| cx.observe(&ws, move |_, _| counter.set(counter.get() + 1)));
    cx.update(|_, app| variables::set_active_environment(app, None));
    cx.run_until_parked();
    assert!(
        notified.get() > 0,
        "Workspace 必须观察 VariablesHandle 并在它变化时 notify，标签栏才会跟着重绘"
    );
    cx.read(|app| {
        let _locale = crate::i18n::locale_test_lock();
        assert_eq!(variables::variables(app).active_environment, None);
        assert_eq!(
            ws.read(app).environment_label(app).as_ref(),
            "No environment"
        );
    });
}

/// `select_environment` 在「生成代码」抽屉开着时要立刻刷新，否则抽屉里显示的还是切换前
/// 那个环境展开出来的请求（`refresh_code_sheet` 本身只在 `open_tool == CodeGen` 时才调用，
/// 见 `Workspace::select_environment`）。
#[gpui_kit::test]
fn select_environment_refreshes_the_open_code_sheet(cx: &mut TestAppContext) {
    let cx = init(cx);
    let (_dev_id, prod_id) = cx.update(|_, app| {
        let mut dev = Environment::new("dev");
        dev.variables.push(Variable::new("host", "dev.test"));
        let mut prod = Environment::new("prod");
        prod.variables.push(Variable::new("host", "prod.test"));
        let (dev_id, prod_id) = (dev.id, prod.id);
        variables::update(app, |s| {
            s.active_environment = Some(dev_id);
            s.environments = vec![dev, prod];
        });
        (dev_id, prod_id)
    });

    // `open_code_sheet` 走 `window.open_sheet`，落到 `Root::update`——没有 `Root` 的裸测试
    // 窗口会直接 panic，所以这里要跟变量抽屉的测试一样套一层 `Root`。
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::new(window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot
        .borrow_mut()
        .take()
        .expect("workspace created inside the root view");

    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://{{host}}/v1", cx);

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::CodeGen, window, cx)
        })
    });
    let code_sheet = cx.read(|app| ws.read(app).code_sheet.as_ref().unwrap().clone());
    let code_text = |cx: &mut VisualTestContext| cx.read(|app| code_sheet.read(app).text().clone());
    let before = code_text(cx);
    assert!(before.contains("dev.test"), "{before}");

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.select_environment(Some(prod_id), window, cx)
        })
    });
    let after = code_text(cx);
    assert!(after.contains("prod.test"), "{after}");
    assert!(!after.contains("dev.test"), "{after}");
}

/// Tab 记住自己所在的文件夹：保存 / 移动 / 删除文件夹 / 重启 / 删除请求都要同步。
#[gpui_kit::test]
fn saved_folder_follows_the_request(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (orders, other) = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            (
                ws.create_folder(None, "订单", cx).unwrap(),
                ws.create_folder(None, "其他", cx).unwrap(),
            )
        })
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "https://api.test/a", cx);
    let id = cx
        .update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.finish_save(tab.clone(), "a".into(), Some(orders), cx)
            })
        })
        .unwrap();
    cx.read(|app| assert_eq!(tab.read(app).saved_folder, Some(orders)));
    // 移动
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.move_saved_to_folder(id, Some(other), cx)));
    cx.read(|app| assert_eq!(tab.read(app).saved_folder, Some(other)));
    // 删除文件夹（保留内容）：请求与 Tab 回到根
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.delete_folder(other, DeleteFolderMode::KeepContents, cx)
        })
    });
    cx.read(|app| assert_eq!(tab.read(app).saved_folder, None));
    // 重启恢复：从已保存请求反查
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.move_saved_to_folder(id, Some(orders), cx)));
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.flush_drafts(cx)));
    assert!(store.flush());
    let loaded = store.load_all();
    let ws2 = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.read(|app| {
        let t = ws2.read(app).active_tab();
        assert_eq!(t.read(app).saved_folder, Some(orders));
    });
    // 删除已保存请求：文件夹清空
    cx.update(|_, cx| ws2.update(cx, |ws, cx| ws.delete_saved(id, cx)));
    cx.read(|app| assert_eq!(ws2.read(app).active_tab().read(app).saved_folder, None));
}

/// 回一次固定 JSON，并把收到的请求首行（`GET /path?x HTTP/1.1`）与全部头送回来。
pub(crate) fn echo_server(body: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 8192];
            let mut got = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&got).into_owned());
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Req: abc\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), rx)
}

/// 发送时按激活环境替换 URL / 头；未解析的名字记在 Tab 上；草稿与已保存请求仍是原文。
#[gpui_kit::test]
fn send_resolves_variables_and_keeps_the_draft_verbatim(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, rx) = echo_server("{}");
    cx.update(|_, app| {
        variables::update(app, |s| {
            s.globals.push(Variable::new("base", base.clone()));
            s.globals.push(Variable::new("tok", "T"));
        });
    });
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.headers.update(cx, |h, cx| {
                h.set_values(
                    &[KeyValue::new("Authorization", "Bearer {{tok}}")],
                    window,
                    cx,
                )
            });
        })
    });
    set_url_and_send(&tab, "{{base}}/users/{{missing}}", cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    // 先确认请求成功：失败时服务端收不到请求，直接 recv 会永远卡住而看不到原因
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.response.is_done(), "{:?}", t.response.error());
    });
    let received = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("echo server should have received the request");
    assert!(
        received.starts_with("GET /users/%7B%7Bmissing%7D%7D HTTP/1.1"),
        "{received}"
    );
    assert!(
        received.to_lowercase().contains("authorization: bearer t"),
        "{received}"
    );
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(
            t.unresolved_vars.iter().cloned().collect::<Vec<_>>(),
            vec!["missing".to_string()]
        );
        assert_eq!(t.draft(app).url, "{{base}}/users/{{missing}}");
        assert_eq!(t.draft(app).headers[0].value, "Bearer {{tok}}");
    });
    // 草稿文件也是原文
    cx.update(|_, cx| tab.update(cx, |t, cx| t.save_draft_now(cx)));
    assert!(store.flush());
    let id = cx.read(|app| tab.read(app).id);
    assert_eq!(
        read_draft(&store, id).unwrap().draft.url,
        "{{base}}/users/{{missing}}"
    );
}

/// 前置操作在发送前写变量并落盘，同一次发送里后面的替换就能用上。
#[gpui_kit::test]
fn pre_ops_write_variables_before_the_request_goes_out(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, rx) = echo_server("{}");
    cx.update(|_, app| {
        variables::update(app, |s| s.globals.push(Variable::new("base", base.clone())))
    });
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_ops.update(cx, |o, cx| {
                o.set_pre_ops(
                    &[PreOp {
                        enabled: true,
                        kind: PreOpKind::SetVariable {
                            scope: VarScope::Global,
                            key: "who".into(),
                            value: "cat-{{$randomInt}}".into(),
                        },
                    }],
                    window,
                    cx,
                )
            });
        })
    });
    set_url_and_send(&tab, "{{base}}/hi/{{who}}", cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.response.is_done(), "{:?}", t.response.error());
    });
    let received = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("echo server should have received the request");
    assert!(received.starts_with("GET /hi/cat-"), "{received}");
    assert!(store.flush());
    let who = store
        .load_all()
        .variables
        .unwrap()
        .globals
        .iter()
        .find(|v| v.key == "who")
        .unwrap()
        .value
        .clone();
    assert!(who.starts_with("cat-"), "{who}");
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.unresolved_vars.is_empty());
        match &t.response {
            ResponseState::Done {
                ops: Some(report), ..
            } => {
                assert_eq!(report.pre.len(), 1);
                assert_eq!(report.pre[0].1, OpOutcome::Passed);
                assert!(report.post.results.is_empty());
            }
            _ => panic!("expected Done with ops report"),
        }
    });
}

/// 后置操作从响应里提取变量并断言；提取结果写进 variables.json。
#[gpui_kit::test]
fn post_ops_extract_and_assert_then_persist(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, _rx) = echo_server(r#"{"data":{"token":"T"}}"#);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.post_ops.update(cx, |o, cx| {
                o.set_post_ops(
                    &[
                        PostOp {
                            enabled: true,
                            kind: PostOpKind::Extract {
                                scope: VarScope::Global,
                                key: "token".into(),
                                source: ResponseSource::JsonPath {
                                    path: "$.data.token".into(),
                                },
                            },
                        },
                        PostOp {
                            enabled: true,
                            kind: PostOpKind::Extract {
                                scope: VarScope::Environment,
                                key: "req".into(),
                                source: ResponseSource::Header {
                                    name: "x-req".into(),
                                },
                            },
                        },
                        PostOp {
                            enabled: true,
                            kind: PostOpKind::Assert {
                                subject: ResponseSource::Status,
                                op: AssertOp::Equals,
                                expected: "201".into(),
                            },
                        },
                    ],
                    window,
                    cx,
                )
            });
        })
    });
    set_url_and_send(&tab, &base, cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        match &tab.read(app).response {
            ResponseState::Done {
                ops: Some(report), ..
            } => {
                assert_eq!(report.total(), 3);
                // 全局提取通过；环境提取因没有激活环境被改写为跳过；断言失败
                assert_eq!(report.passed(), 1);
                assert_eq!(report.post.results[0].1, OpOutcome::Passed);
                assert_eq!(
                    report.post.results[1].1,
                    OpOutcome::Skipped(OpSkip::NoActiveEnvironment)
                );
                assert!(matches!(
                    report.post.results[2].1,
                    OpOutcome::Failed(OpFailure::Mismatch { .. })
                ));
                // 只剩真正写入的提取，index 指回它的结果行
                assert_eq!(report.post.extracted.len(), 1);
                assert_eq!(report.post.extracted[0].index, 0);
            }
            _ => panic!("expected Done with ops report"),
        }
        // 没有激活环境：环境作用域的提取写不进去，但全局的写了
        let sets = variables::variables(app);
        assert_eq!(
            sets.globals
                .iter()
                .find(|v| v.key == "token")
                .unwrap()
                .value,
            "T"
        );
        assert!(sets.environments.is_empty());
    });
    assert!(store.flush());
    assert_eq!(store.load_all().variables.unwrap().globals[0].key, "token");
}

/// 过期的完成回调（取消 / 重发后 generation 不匹配）不得写回提取的变量。
#[gpui_kit::test]
fn stale_outcome_does_not_apply_extracted_variables(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let body = BodyStore::in_memory(b"{}".to_vec());
    let meta = ResponseMeta {
        status: 200,
        status_text: "OK".into(),
        headers: vec![],
        duration: Duration::from_millis(1),
        ttfb: None,
        body_len: 2,
        content_type: Some("application/json".into()),
        http_version: None,
        certificate: None,
        ..Default::default()
    };
    let view = ResponseView::prepare(meta, &body);
    let report = getcat_core::ops::PostReport {
        results: vec![],
        extracted: vec![getcat_core::ops::Extracted {
            index: 0,
            scope: VarScope::Global,
            key: "leak".into(),
            value: "x".into(),
        }],
        ..Default::default()
    };
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let stale = t.generation + 1;
            t.generation = stale + 1;
            t.apply_outcome(stale, Ok((body, view, Some(report))), window, cx);
        })
    });
    cx.read(|app| assert!(variables::variables(app).globals.is_empty()));
}

fn pre_set(scope: VarScope, key: &str, value: &str) -> PreOp {
    PreOp {
        enabled: true,
        kind: PreOpKind::SetVariable {
            scope,
            key: key.into(),
            value: value.into(),
        },
    }
}

/// URL 非法、请求根本发不出去：前置操作在副本上执行后整份丢弃，变量表不变、不写盘。
#[gpui_kit::test]
fn pre_ops_are_discarded_when_the_request_cannot_be_prepared(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_ops.update(cx, |o, cx| {
                o.set_pre_ops(&[pre_set(VarScope::Global, "who", "cat")], window, cx)
            });
        })
    });
    assert!(store.flush());
    let writes = store.write_count();
    // 反复点发送也一样
    for _ in 0..2 {
        set_url_and_send(&tab, "ftp://x", cx);
    }
    cx.run_until_parked();
    assert!(store.flush());
    assert_eq!(store.write_count(), writes, "发不出去的请求不该写盘");
    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            matches!(t.prepare_error, Some(RequestError::InvalidUrl(_))),
            "{:?}",
            t.prepare_error
        );
        assert!(matches!(t.response, ResponseState::Idle));
        assert!(variables::variables(app).globals.is_empty());
    });
}

/// 前置操作值里引用的未定义变量，与草稿里的一起进 URL 栏的「未定义变量」提示。
#[gpui_kit::test]
fn unresolved_vars_include_names_from_pre_op_values(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_ops.update(cx, |o, cx| {
                o.set_pre_ops(&[pre_set(VarScope::Global, "who", "{{ghost}}")], window, cx)
            });
        })
    });
    set_url_and_send(&tab, &format!("{}{{{{missing}}}}", refused_url()), cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(
            t.unresolved_vars.iter().cloned().collect::<Vec<_>>(),
            vec!["ghost".to_string(), "missing".to_string()]
        );
    });
}

fn extract_status(key: &str) -> PostOp {
    PostOp {
        enabled: true,
        kind: PostOpKind::Extract {
            scope: VarScope::Global,
            key: key.into(),
            source: ResponseSource::Status,
        },
    }
}

/// 网络错误：前置结果保留（写入照常生效）；后置操作全部记为「请求失败，未执行」，不提取。
#[gpui_kit::test]
fn request_failure_keeps_pre_results_and_marks_post_ops_not_run(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_ops.update(cx, |o, cx| {
                o.set_pre_ops(&[pre_set(VarScope::Global, "who", "cat")], window, cx)
            });
            t.post_ops.update(cx, |o, cx| {
                o.set_post_ops(&[extract_status("leak")], window, cx)
            });
        })
    });
    set_url_and_send(&tab, &refused_url(), cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        let t = tab.read(app);
        let ResponseState::Failed {
            error,
            ops: Some(report),
            ..
        } = &t.response
        else {
            panic!("expected Failed with ops, got {:?}", t.response.error());
        };
        assert!(
            matches!(error, RequestError::ConnectionRefused(_)),
            "{error:?}"
        );
        assert_eq!(report.pre.len(), 1);
        assert_eq!(report.pre[0].1, OpOutcome::Passed);
        assert_eq!(report.post.results.len(), 1);
        assert_eq!(
            report.post.results[0].1,
            OpOutcome::Skipped(OpSkip::RequestFailed)
        );
        assert!(report.post.extracted.is_empty());
        let sets = variables::variables(app);
        assert!(
            sets.globals
                .iter()
                .any(|v| v.key == "who" && v.value == "cat")
        );
        assert!(sets.globals.iter().all(|v| v.key != "leak"));
    });
}

/// 取消是用户主动放弃：前后置结果一并丢弃。
#[gpui_kit::test]
fn cancel_discards_the_ops_report(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_ops.update(cx, |o, cx| {
                o.set_pre_ops(&[pre_set(VarScope::Global, "who", "cat")], window, cx)
            });
            t.post_ops.update(cx, |o, cx| {
                o.set_post_ops(&[extract_status("leak")], window, cx)
            });
        })
    });
    set_url_and_send(&tab, &hanging_server(), cx);
    cx.update(|_, cx| tab.update(cx, |t, cx| t.cancel(cx)));
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    cx.read(|app| {
        assert!(matches!(
            tab.read(app).response,
            ResponseState::Failed {
                error: RequestError::Cancelled,
                ops: None,
                timeline: None,
            }
        ));
    });
}

/// 「操作」页签只在这次响应真的挂了报告时出现（纯函数部分）。
#[test]
fn ops_section_only_appears_when_a_report_exists() {
    assert_eq!(
        ResponseSection::visible(false, false),
        vec![ResponseSection::Body, ResponseSection::Headers]
    );
    assert_eq!(
        ResponseSection::visible(true, true),
        vec![
            ResponseSection::Body,
            ResponseSection::Headers,
            ResponseSection::Advanced,
            ResponseSection::Ops
        ]
    );
}

/// 请求失败时前置结果与「请求失败，未执行」的后置结果一起挂在 `Failed` 上，
/// `ops_report()` 认得到，「操作」页签也该出现。
#[gpui_kit::test]
fn failed_response_still_exposes_the_ops_report(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let post_ops = vec![PostOp {
        enabled: true,
        kind: PostOpKind::Assert {
            subject: ResponseSource::Status,
            op: AssertOp::Equals,
            expected: "200".into(),
        },
    }];
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.response = ResponseState::Failed {
                error: RequestError::Timeout,
                timeline: None,
                ops: Some(Box::new(OpsReport {
                    pre: vec![],
                    pre_scripts: vec![],
                    post: getcat_core::ops::skip_all(&post_ops),
                })),
            };
            cx.notify();
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.ops_report().is_some());
    });
    assert!(ResponseSection::visible(false, true).contains(&ResponseSection::Ops));
}

/// `persist == false`（variables.json 在但读不出来）时只改内存、不写盘；正常安装照常写。
#[gpui_kit::test]
fn variables_installed_without_persist_never_write(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let writes = store.write_count();
    cx.update(|_, app| {
        variables::install(app, None, false);
        variables::update(app, |s| s.globals.push(Variable::new("a", "1")));
    });
    assert!(store.flush());
    assert_eq!(store.write_count(), writes, "不可写时不该写盘");
    cx.read(|app| assert_eq!(variables::variables(app).globals[0].value, "1"));
    // 后续改动也保持不写
    cx.update(|_, app| variables::update(app, |s| s.globals[0].value = "2".into()));
    assert!(store.flush());
    assert_eq!(store.write_count(), writes);

    cx.update(|_, app| {
        variables::install(app, None, true);
        variables::update(app, |s| s.globals.push(Variable::new("b", "2")));
    });
    assert!(store.flush());
    assert_eq!(store.write_count(), writes + 1);
    assert_eq!(store.load_all().variables.unwrap().globals[0].key, "b");
}

/// 读取失败且文件仍在原处 → 不落盘；隔离改名后的损坏文件、别的文件出错 → 照常落盘。
#[test]
fn variables_persist_only_when_the_file_is_not_left_unreadable() {
    use getcat_core::store::LoadError;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("variables.json");
    let err = |p: &std::path::Path| LoadError {
        path: p.to_path_buf(),
        message: "Couldn't read file".into(),
        is_git_conflict: false,
    };
    // 没有错误
    assert!(variables::should_persist(&path, &[]));
    // 出错但文件已不在原处（损坏文件被改名隔离）
    assert!(variables::should_persist(&path, &[err(&path)]));
    std::fs::write(&path, b"{}").unwrap();
    // 文件在、但读取失败
    assert!(!variables::should_persist(&path, &[err(&path)]));
    // 出错的是别的文件
    assert!(variables::should_persist(
        &path,
        &[err(&dir.path().join("settings.json"))]
    ));
}

/// 文件夹配置继承：请求只写相对路径、鉴权选「继承」，发出去的是拼好 base URL、带上文件夹鉴权与请求头的请求。
#[gpui_kit::test]
fn send_uses_folder_auth_base_url_and_headers(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let (base, rx) = echo_server("{}");
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let folder = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "api", cx)))
        .unwrap();
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_folder_config(
                folder,
                FolderConfig {
                    base_url: base.clone(),
                    auth: AuthConfig::Bearer {
                        token: "folder-token".into(),
                    },
                    headers: vec![KeyValue::new("X-Team", "core")],
                    ..FolderConfig::default()
                },
                cx,
            )
        })
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "/v1/ping", cx);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "ping".into(), Some(folder), cx)
        })
    })
    .unwrap();
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    let raw = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(raw.starts_with("GET /v1/ping "), "{raw}");
    assert!(raw.contains("authorization: Bearer folder-token"), "{raw}");
    assert!(raw.contains("x-team: core"), "{raw}");
    // 草稿本身不被改写
    cx.read(|app| {
        let draft = tab.read(app).draft(app);
        assert_eq!(draft.url, "/v1/ping");
        assert_eq!(draft.auth, AuthConfig::Inherit);
        assert!(draft.headers.iter().all(|h| h.key != "X-Team"));
    });
}

/// 新请求默认「继承」鉴权；显式「无鉴权」能存能读回；继承预览列出生效的文件夹请求头与 base URL 来源。
#[gpui_kit::test]
fn auth_inherit_roundtrips_and_preview_lists_inherited(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let folder = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "api", cx)))
        .unwrap();
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_folder_config(
                folder,
                FolderConfig {
                    base_url: "https://api.test".into(),
                    headers: vec![KeyValue::new("X-Team", "core"), KeyValue::new("X-Own", "f")],
                    ..FolderConfig::default()
                },
                cx,
            )
        })
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    cx.read(|app| assert_eq!(tab.read(app).draft(app).auth, AuthConfig::Inherit));
    change_url(&tab, "/x", cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.headers.update(cx, |h, cx| {
                h.set_values(&[KeyValue::new("x-own", "mine")], window, cx)
            })
        })
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "x".into(), Some(folder), cx)
        })
    })
    .unwrap();
    cx.read(|app| {
        let preview = tab.read(app).inheritance_preview(app);
        assert_eq!(preview.base_url_from, Some(folder));
        let keys: Vec<_> = preview
            .inherited_headers
            .iter()
            .map(|(_, h)| h.key.clone())
            .collect();
        assert_eq!(keys, ["X-Team"], "被请求自身同名头覆盖的不再列出");
    });
    let mut draft = cx.read(|app| tab.read(app).draft(app));
    draft.auth = AuthConfig::None;
    cx.update(|window, cx| tab.update(cx, |t, cx| t.load_draft(&draft, window, cx)));
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(
            t.auth.read(app).mode,
            crate::state::request_tab::AuthMode::None
        );
        assert_eq!(t.draft(app).auth, AuthConfig::None);
    });
}

/// 文件夹设置抽屉：在真实 Root 窗口里打开并画帧（抽屉与鉴权编辑器回读宿主不能二次借用），
/// 编辑即写回文件夹配置并落盘；文件夹被删后照常画帧、不再写回。
#[gpui_kit::test]
fn folder_settings_sheet_edits_persist(cx: &mut TestAppContext) {
    let (ws, cx, store, _dir) = workspace_in_root_window(cx);
    let folder = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "api", cx)))
        .unwrap();
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_folder_settings(folder, window, cx)));
    draw_window(cx);
    cx.read(|app| assert_eq!(ws.read(app).open_tool(), Some(ToolSection::FolderSettings)));
    let sheet = cx.read(|app| ws.read(app).folder_settings_sheet.as_ref().unwrap().clone());
    let (base_url, auth) = cx.read(|app| {
        let s = sheet.read(app);
        (s.base_url.clone(), s.auth.clone())
    });
    cx.update(|window, cx| {
        base_url.update(cx, |s, cx| {
            s.set_value("https://api.test", window, cx);
            cx.emit(InputEvent::Change);
        });
        auth.update(cx, |a, cx| {
            let bearer = a.ensure_bearer(window, cx).clone();
            bearer.update(cx, |s, cx| s.set_value("T", window, cx));
            a.set_mode(crate::state::request_tab::AuthMode::Bearer, cx);
        });
    });
    cx.run_until_parked();
    draw_window(cx);
    let expected = cx.read(|app| {
        let config = collections::collections(app)
            .get(folder)
            .unwrap()
            .config
            .clone();
        assert_eq!(config.base_url, "https://api.test");
        assert_eq!(config.auth, AuthConfig::Bearer { token: "T".into() });
        config
    });
    assert!(store.flush());
    let on_disk = store.load_all().collections.unwrap();
    assert_eq!(on_disk.get(folder).unwrap().config, expected);

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.delete_folder(folder, DeleteFolderMode::KeepContents, cx)
        })
    });
    cx.run_until_parked();
    draw_window(cx);
    cx.update(|window, cx| {
        base_url.update(cx, |s, cx| {
            s.set_value("https://changed", window, cx);
            cx.emit(InputEvent::Change);
        })
    });
    cx.run_until_parked();
    cx.read(|app| assert!(collections::collections(app).folders.is_empty()));
}

/// 依赖文件夹继承的请求：历史记录记下所在文件夹，从历史重开、复制 Tab、重启后都还按同一文件夹合成。
#[gpui_kit::test]
fn history_duplicate_and_restart_keep_folder_context(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, _rx) = echo_server("{}");
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let folder = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "api", cx)))
        .unwrap();
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_folder_config(
                folder,
                FolderConfig {
                    base_url: base.clone(),
                    ..FolderConfig::default()
                },
                cx,
            )
        })
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "/ping", cx);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "ping".into(), Some(folder), cx)
        })
    })
    .unwrap();
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_until(cx, |cx| cx.read(|app| !ws.read(app).history().is_empty()));
    let entry = cx.read(|app| ws.read(app).history()[0].clone());
    assert_eq!(entry.folder, Some(folder));

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_history_entry(entry.id, window, cx)));
    let reopened = cx.read(|app| ws.read(app).active_tab());
    cx.read(|app| {
        let t = reopened.read(app);
        assert_eq!(t.saved_id, None);
        assert_eq!(t.saved_folder, Some(folder));
        assert_eq!(t.inheritance_preview(app).base_url_from, Some(folder));
    });

    let ix = cx.read(|app| ws.read(app).active_index());
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.duplicate_tab(ix, window, cx)));
    let copy = cx.read(|app| ws.read(app).active_tab());
    cx.read(|app| assert_eq!(copy.read(app).saved_folder, Some(folder)));

    // 未保存的 Tab 重启后仍记得所在文件夹
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.flush_drafts(cx)));
    assert!(store.flush());
    let loaded = store.load_all();
    let copy_id = cx.read(|app| copy.read(app).id);
    assert_eq!(
        loaded
            .drafts
            .iter()
            .find(|d| d.id == copy_id)
            .unwrap()
            .folder,
        Some(folder)
    );
    let ws2 = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.read(|app| {
        let w = ws2.read(app);
        let restored = (0..w.tab_count())
            .map(|ix| w.tab_at(ix))
            .find(|t| t.read(app).id == copy_id)
            .unwrap();
        assert_eq!(restored.read(app).saved_folder, Some(folder));
    });
}

/// 代理地址引用变量：发送走展开后的代理；变量变了，下一次发送走新代理（client 重建）。
#[gpui_kit::test]
fn proxy_variable_change_rebuilds_clients(cx: &mut TestAppContext) {
    // settings::install / update 会触碰进程级的 locale
    let _locale = crate::i18n::locale_test_lock();
    let (cx, _store, _dir) = init_with_store(cx);
    let (first, first_rx) = echo_server("{}");
    let (second, second_rx) = echo_server("{}");
    cx.update(|_, cx| {
        variables::update(cx, |s| {
            s.globals.push(Variable::new("proxy", first.clone()))
        });
        settings::install(cx, None);
        settings::update(cx, |s| {
            s.request.proxy = getcat_core::model::ProxySettings {
                mode: getcat_core::model::ProxyMode::Manual,
                url: "{{proxy}}".into(),
                no_proxy: String::new(),
            }
        });
    });
    let tab = new_tab(cx);
    change_url(&tab, "http://target.invalid/a", cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    let raw = first_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        raw.starts_with("GET http://target.invalid/a HTTP/1.1"),
        "{raw}"
    );
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });

    cx.update(|_, cx| {
        variables::update(cx, |s| s.globals[0].value = second.clone());
    });
    cx.run_until_parked();
    change_url(&tab, "http://target.invalid/b", cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    let raw = second_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        raw.starts_with("GET http://target.invalid/b HTTP/1.1"),
        "{raw}"
    );
}

/// 代码生成与实际发送用同一份合成结果。
#[gpui_kit::test]
fn code_sheet_uses_the_effective_request(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let folder = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "api", cx)))
        .unwrap();
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_folder_config(
                folder,
                FolderConfig {
                    base_url: "https://api.test".into(),
                    auth: AuthConfig::Bearer { token: "T".into() },
                    ..FolderConfig::default()
                },
                cx,
            )
        })
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, "/users", cx);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "users".into(), Some(folder), cx)
        })
    })
    .unwrap();
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    let code = cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .clone()
    });
    assert!(code.contains("'https://api.test/users'"), "{code}");
    assert!(code.contains("Authorization: Bearer T"), "{code}");
}

/// 保存到文件夹的请求：后置提取到「文件夹」作用域，写进直接所在文件夹的变量表并落盘。
#[gpui_kit::test]
fn post_ops_extract_into_the_saved_folder(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, _rx) = echo_server(r#"{"data":{"token":"T"}}"#);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (parent, g) = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let parent = ws.create_folder(None, "p", cx).unwrap();
            (parent, ws.create_folder(Some(parent), "g", cx).unwrap())
        })
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    change_url(&tab, &base, cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.post_ops.update(cx, |o, cx| {
                o.set_post_ops(
                    &[PostOp {
                        enabled: true,
                        kind: PostOpKind::Extract {
                            scope: VarScope::Folder,
                            key: "token".into(),
                            source: ResponseSource::JsonPath {
                                path: "$.data.token".into(),
                            },
                        },
                    }],
                    window,
                    cx,
                )
            });
        })
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "login".into(), Some(g), cx)
        })
    })
    .unwrap();
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.read(|app| {
        let t = tab.read(app);
        match &t.response {
            ResponseState::Done {
                ops: Some(report), ..
            } => {
                assert_eq!(report.post.results[0].1, OpOutcome::Passed);
                assert_eq!(report.post.extracted.len(), 1);
            }
            _ => panic!("expected Done with ops, got {:?}", t.response.error()),
        }
        let sets = variables::variables(app);
        assert_eq!(sets.folder_vars(g), [Variable::new("token", "T")]);
        assert!(sets.folder_vars(parent).is_empty());
        assert!(sets.globals.is_empty());
    });
    assert!(store.flush());
    let on_disk = store.load_all().variables.unwrap();
    assert_eq!(on_disk.folder_vars(g), [Variable::new("token", "T")]);
}

/// 前后置操作表是子实体：程序化载入草稿不置脏，但用户在表格里改动（发出 `Changed`）要置脏，
/// 且改动经 `draft()` 能读回来。
#[gpui_kit::test]
fn editing_ops_marks_the_tab_dirty_and_round_trips_through_draft(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let ops = vec![PreOp {
        enabled: true,
        kind: PreOpKind::SetVariable {
            scope: VarScope::Global,
            key: "a".into(),
            value: "1".into(),
        },
    }];
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.load_draft(
                &RequestDraft {
                    pre_ops: ops.clone(),
                    ..Default::default()
                },
                window,
                cx,
            );
            assert!(!t.dirty, "程序化载入不置脏");
            assert_eq!(t.draft(cx).pre_ops, ops);
            // 模拟用户改动：表格发 Changed → Tab 置脏
            t.pre_ops.update(cx, |_, cx| {
                cx.emit(crate::ui::ops_table::OpsTableEvent::Changed)
            });
        })
    });
    cx.read(|app| assert!(tab.read(app).dirty));
}

/// 改 URL / 重新载入草稿时，上一次发送留下的未定义变量提示与校验错误一起清掉。
#[gpui_kit::test]
fn url_edits_and_load_draft_clear_unresolved_vars(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let send_bad = |cx: &mut VisualTestContext| {
        set_url_and_send(&tab, "ftp://{{nope}}/", cx);
        cx.read(|app| {
            let t = tab.read(app);
            assert!(t.prepare_error.is_some());
            assert!(t.unresolved_vars.contains("nope"));
        });
    };
    send_bad(cx);
    change_url(&tab, "https://api.test/", cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.prepare_error.is_none());
        assert!(t.unresolved_vars.is_empty(), "{:?}", t.unresolved_vars);
    });

    send_bad(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.load_draft(&RequestDraft::default(), window, cx)
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.prepare_error.is_none());
        assert!(t.unresolved_vars.is_empty(), "{:?}", t.unresolved_vars);
    });
}

/// Auth 面板：四种鉴权模式往返草稿、敏感字段掩码切换、同名 Header 覆盖提示，以及完整渲染不 panic。
#[gpui_kit::test]
fn auth_section_round_trips_masks_and_renders_all_modes(cx: &mut TestAppContext) {
    use crate::state::request_tab::AuthMode;
    use getcat_core::model::{ApiKeyLocation, AuthConfig};

    let cx = init(cx);
    let tab = new_tab(cx);

    let cases = [
        AuthConfig::Inherit,
        AuthConfig::None,
        AuthConfig::Bearer {
            token: "{{api_token}}".into(),
        },
        AuthConfig::Basic {
            username: "cat".into(),
            password: "secret".into(),
        },
        AuthConfig::Digest {
            username: "dig".into(),
            password: "est".into(),
        },
        AuthConfig::AwsSigV4 {
            access_key: "AK".into(),
            secret_key: "SK".into(),
            session_token: "ST".into(),
            region: "eu-west-1".into(),
            service: "s3".into(),
        },
        AuthConfig::OAuth2 {
            grant: getcat_core::model::OAuth2Grant::AuthorizationCode,
            token_url: "https://auth.test/token".into(),
            auth_url: "https://auth.test/authorize".into(),
            client_id: "{{cid}}".into(),
            client_secret: "sec".into(),
            scope: "read".into(),
            redirect_port: 8899,
            username: String::new(),
            password: String::new(),
            device_auth_url: String::new(),
            audience: String::new(),
            client_auth_in_body: false,
            use_id_token: false,
        },
        AuthConfig::ApiKey {
            key: "X-API-Key".into(),
            value: "k-99".into(),
            location: ApiKeyLocation::Header,
        },
        AuthConfig::ApiKey {
            key: "api_key".into(),
            value: "k-query".into(),
            location: ApiKeyLocation::Query,
        },
    ];

    for auth in cases {
        let expected = RequestDraft {
            url: "https://api.test/auth".into(),
            auth: auth.clone(),
            ..Default::default()
        };
        cx.update(|window, cx| {
            tab.update(cx, |t, cx| {
                t.load_draft(&expected, window, cx);
                t.request_section = RequestSection::Auth;
                assert_eq!(t.draft(cx).auth, auth);
            });
        });
        // 未手动设置同名 Header 时不报覆盖（检查要回读 Tab，必须在 Tab 的 update 之外）
        cx.read(|app| {
            assert!(
                tab.read(app)
                    .auth
                    .read(app)
                    .overridden_header(app)
                    .is_none()
            )
        });
        cx.draw(
            gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
            gpui_kit::size(gpui_kit::px(1100.), gpui_kit::px(760.)),
            |_, _| tab.clone().into_any_element(),
        );
    }

    // 敏感字段默认掩码，切换后变为明文；在 Headers 中加同名头后能识别覆盖
    let auth = cx.read(|app| tab.read(app).auth.clone());
    cx.update(|window, cx| {
        auth.update(cx, |a, cx| {
            a.set_mode(AuthMode::Bearer, cx);
            let bearer = a.ensure_bearer(window, cx).clone();
            assert!(!a.reveal_secret);
            assert!(bearer.read(cx).presentation().is_masked());
            a.toggle_secret(window, cx);
            assert!(a.reveal_secret);
            assert!(!bearer.read(cx).presentation().is_masked());
        });
        tab.update(cx, |t, cx| {
            t.headers.update(cx, |h, cx| {
                h.set_values(&[KeyValue::new("Authorization", "Manual")], window, cx);
            });
        });
    });
    cx.read(|app| {
        assert_eq!(
            auth.read(app).overridden_header(app).as_deref(),
            Some("Authorization")
        );
    });
}

/// 历史记录：请求完成后自动入库并落盘、保留原文 `{{var}}` 模板、支持新 Tab 重开 / 单删 / 清空与侧栏渲染。
#[gpui_kit::test]
fn history_records_persists_opens_and_clears(cx: &mut TestAppContext) {
    use getcat_core::model::HistoryEntry;

    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    let entry = HistoryEntry {
        id: Ulid::generate(),
        timestamp: 1_700_000_000_000,
        draft: RequestDraft {
            method: Method::Post,
            url: "https://api.test/{{env}}/orders".into(),
            auth: getcat_core::model::AuthConfig::Bearer {
                token: "{{secret_tok}}".into(),
            },
            ..Default::default()
        },
        status: Some(201),
        duration_ms: 120,
        body_len: Some(256),
        error: None,
        folder: None,
        response: None,
        saved_id: None,
        saved_name: None,
        env_id: None,
        env_name: None,
        is_sse: false,
        schedule_id: None,
        schedule_name: None,
        status_label: None,
        detail: None,
    };

    cx.update(|_, cx| {
        cx.default_global::<crate::state::request_tab::CompletedRequest>()
            .0
            .borrow_mut()
            .push(entry.clone());
    });
    cx.run_until_parked();

    cx.read(|app| {
        assert_eq!(ws.read(app).history().len(), 1);
        assert_eq!(*ws.read(app).history()[0], entry);
    });
    assert!(store.flush());
    assert_eq!(store.load_all().history, vec![entry.clone()]);

    // 切到历史侧栏渲染 + 打开历史条目到新 Tab
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section(SidebarSection::History, cx);
            ws.open_history_entry(entry.id, window, cx);
        });
    });
    cx.draw(
        gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
        gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(760.)),
        |_, _| ws.clone().into_any_element(),
    );
    cx.read(|app| {
        assert_eq!(ws.read(app).tab_count(), 2);
        let active_draft = ws.read(app).active_tab().read(app).draft(app);
        assert_eq!(active_draft.url, "https://api.test/{{env}}/orders");
        assert_eq!(
            active_draft.auth,
            getcat_core::model::AuthConfig::Bearer {
                token: "{{secret_tok}}".into()
            }
        );
    });

    // 单删与清空同步落盘
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.delete_history_entry(entry.id, cx));
    });
    cx.read(|app| assert!(ws.read(app).history().is_empty()));
    assert!(store.flush());
    assert!(store.load_all().history.is_empty());

    // 再次记录后一键清空
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.record_history(entry.clone(), cx);
            ws.clear_history(cx);
        });
    });
    cx.read(|app| assert!(ws.read(app).history().is_empty()));
}

/// 连续服务 `count` 个连接：每个连接把请求原文送回测试，响应里下发 `Set-Cookie`。
fn cookie_server(
    count: usize,
    set_cookie: &'static str,
) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..count {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 8192];
            let mut got = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&got).to_ascii_lowercase());
            let head = format!(
                "HTTP/1.1 200 OK\r\nSet-Cookie: {set_cookie}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), rx)
}

fn send_and_capture(
    tab: &Entity<RequestTab>,
    rx: &std::sync::mpsc::Receiver<String>,
    cx: &mut VisualTestContext,
) -> String {
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    let raw = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    raw
}

/// 切换环境就换罐：A 环境拿到的 cookie 不会在 B 环境发出去，切回 A 又带上；并且会落盘。
#[gpui_kit::test]
fn switching_environment_switches_jar(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, rx) = cookie_server(3, "sid=a; Path=/");
    let (a, b) = cx.update(|_, app| {
        let a = Environment::new("A");
        let b = Environment::new("B");
        let ids = (a.id, b.id);
        variables::update(app, |s| {
            s.environments.push(a);
            s.environments.push(b);
            s.active_environment = Some(ids.0);
        });
        ids
    });
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab().clone());
    change_url(&tab, &format!("{base}/login"), cx);

    let first = send_and_capture(&tab, &rx, cx);
    assert!(!first.contains("\r\ncookie:"), "{first}");

    cx.update(|_, app| variables::set_active_environment(app, Some(b)));
    let in_b = send_and_capture(&tab, &rx, cx);
    assert!(
        !in_b.contains("\r\ncookie:"),
        "B 环境不能带 A 的 cookie：{in_b}"
    );

    cx.update(|_, app| variables::set_active_environment(app, Some(a)));
    let back_in_a = send_and_capture(&tab, &rx, cx);
    assert!(back_in_a.contains("\r\ncookie: sid=a"), "{back_in_a}");

    assert!(store.flush());
    let saved = store.load_all().cookies.expect("cookies.json 应已写出");
    assert_eq!(saved.jars[&a.to_string()][0].name, "sid");
    // B 环境也收到过 Set-Cookie（同一服务器每次都下发），各存各的
    assert!(saved.jars.contains_key(&b.to_string()));
    assert!(!saved.jars.contains_key(getcat_core::cookies::GLOBAL_SCOPE));
}

/// 设置里关掉 cookie：既不存也不发；重新打开后照常工作。
#[gpui_kit::test]
fn disabled_cookies_neither_store_nor_send(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let (cx, _store, _dir) = init_with_store(cx);
    let (base, rx) = cookie_server(4, "sid=x; Path=/");
    cx.update(|_, app| {
        settings::install(app, None);
        settings::update(app, |s| s.request.cookies_enabled = false);
    });
    let tab = new_tab(cx);
    change_url(&tab, &format!("{base}/a"), cx);
    send_and_capture(&tab, &rx, cx);
    let jar = cx.read(|app| crate::state::cookies::jar(app).unwrap());
    assert!(
        jar.list(getcat_core::cookies::GLOBAL_SCOPE).is_empty(),
        "关闭时不存"
    );

    cx.update(|_, app| settings::update(app, |s| s.request.cookies_enabled = true));
    send_and_capture(&tab, &rx, cx);
    assert_eq!(jar.list(getcat_core::cookies::GLOBAL_SCOPE).len(), 1);

    cx.update(|_, app| settings::update(app, |s| s.request.cookies_enabled = false));
    let raw = send_and_capture(&tab, &rx, cx);
    assert!(!raw.contains("\r\ncookie:"), "关闭时不发：{raw}");

    cx.update(|_, app| settings::update(app, |s| s.request.cookies_enabled = true));
    let raw = send_and_capture(&tab, &rx, cx);
    assert!(raw.contains("\r\ncookie: sid=x"), "{raw}");
}

/// 删掉一个环境，它的 cookie 一并清掉。
#[gpui_kit::test]
fn deleting_environment_drops_its_cookies(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let env = Environment::new("A");
    let id = env.id;
    cx.update(|_, app| {
        variables::update(app, |s| {
            s.environments.push(env);
            s.active_environment = Some(id);
        })
    });
    let jar = cx.read(|app| crate::state::cookies::jar(app).unwrap());
    jar.upsert(
        &id.to_string(),
        getcat_core::cookies::CookieRecord {
            name: "sid".into(),
            value: "1".into(),
            domain: "example.com".into(),
            path: "/".into(),
            host_only: true,
            secure: false,
            http_only: false,
            expires_ms: None,
        },
        None,
    )
    .unwrap();
    cx.update(|_, app| {
        variables::update(app, |s| {
            s.environments.clear();
            s.active_environment = None;
        })
    });
    assert!(jar.list(&id.to_string()).is_empty());
}

/// Cookies 抽屉：新增、编辑（改名替换旧条目）、删除、清空都直接作用于当前环境的罐并落盘。
#[gpui_kit::test]
fn cookies_sheet_edits_the_active_jar(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let sheet = cx
        .update(|window, cx| cx.new(|cx| crate::ui::cookies_sheet::CookiesSheet::new(window, cx)));
    let fill = |cx: &mut VisualTestContext, name: &str, domain: &str| {
        let (name, domain) = (name.to_string(), domain.to_string());
        cx.update(|window, cx| {
            sheet.update(cx, |s, cx| {
                s.name_input()
                    .update(cx, |i, cx| i.set_value(name, window, cx));
                s.domain_input()
                    .update(cx, |i, cx| i.set_value(domain, window, cx));
                s.save(cx);
            })
        });
    };
    cx.update(|window, cx| sheet.update(cx, |s, cx| s.start_edit(None, window, cx)));
    // 域名为空：报错、不写入
    fill(cx, "sid", "");
    assert!(cx.read(|app| sheet.read(app).records(app)).is_empty());
    assert!(cx.read(|app| sheet.read(app).form_error().is_some()));
    fill(cx, "sid", "example.com");
    let records = cx.read(|app| sheet.read(app).records(app));
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].path, "/");

    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.start_edit(Some(records[0].clone()), window, cx)
        })
    });
    fill(cx, "token", "example.com");
    let records = cx.read(|app| sheet.read(app).records(app));
    assert_eq!(
        records.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["token"]
    );
    assert!(store.flush());
    let saved = store.load_all().cookies.unwrap();
    assert_eq!(
        saved.jars[getcat_core::cookies::GLOBAL_SCOPE][0].name,
        "token"
    );

    cx.update(|_, cx| sheet.update(cx, |s, cx| s.remove(&records[0].key(), cx)));
    assert!(cx.read(|app| sheet.read(app).records(app)).is_empty());
    cx.update(|window, cx| sheet.update(cx, |s, cx| s.start_edit(None, window, cx)));
    fill(cx, "a", "example.com");
    cx.update(|_, cx| sheet.update(cx, |s, cx| s.clear(cx)));
    assert!(cx.read(|app| sheet.read(app).records(app)).is_empty());
    assert!(store.flush());
    assert!(store.load_all().cookies.unwrap().jars.is_empty());
}

/// 令牌端点 + API 合一的测试服务器：`/token` 回一个令牌，其余路径把请求原文交给测试。
fn oauth_server(count: usize) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..count {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 8192];
            let mut got = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&got).to_ascii_lowercase();
            let body = if text.starts_with("post /token") {
                r#"{"access_token":"AT","token_type":"bearer","expires_in":3600}"#
            } else {
                let _ = tx.send(text);
                "{}"
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), rx)
}

fn oauth_draft(base: &str, grant: getcat_core::model::OAuth2Grant) -> RequestDraft {
    RequestDraft {
        url: format!("{base}/api"),
        auth: AuthConfig::OAuth2 {
            grant,
            token_url: format!("{base}/token"),
            auth_url: format!("{base}/authorize"),
            client_id: "cid".into(),
            client_secret: "sec".into(),
            scope: String::new(),
            redirect_port: 0,
            username: String::new(),
            password: String::new(),
            device_auth_url: String::new(),
            audience: String::new(),
            client_auth_in_body: false,
            use_id_token: false,
        },
        ..Default::default()
    }
}

/// 客户端凭证：发送时自动取令牌、以 Bearer 发出，令牌写进 oauth_tokens.json；
/// 编辑器的令牌状态随之显示「有效期至」，清除后消失。
#[gpui_kit::test]
fn oauth2_client_credentials_token_is_fetched_and_persisted(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, rx) = oauth_server(2);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab().clone());
    let draft = oauth_draft(&base, getcat_core::model::OAuth2Grant::ClientCredentials);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.load_draft(&draft, window, cx)));
    let raw = send_and_capture(&tab, &rx, cx);
    assert!(raw.contains("\r\nauthorization: bearer at\r\n"), "{raw}");
    assert!(store.flush());
    assert_eq!(store.load_all().oauth_tokens.unwrap().tokens.len(), 1);

    let auth = cx.read(|app| tab.read(app).auth.clone());
    let config = cx.read(|app| auth.read(app).oauth_config(app)).unwrap();
    assert!(
        cx.read(|app| crate::state::oauth::cached(app, &config))
            .is_some()
    );
    cx.update(|_, cx| auth.update(cx, |a, cx| a.clear_oauth_token(cx)));
    assert!(
        cx.read(|app| crate::state::oauth::cached(app, &config))
            .is_none()
    );
    assert!(store.flush());
    assert!(store.load_all().oauth_tokens.unwrap().tokens.is_empty());
}

/// 授权码模式还没有令牌：不发请求，错误说明提示去获取令牌。
#[gpui_kit::test]
fn oauth2_authorization_code_without_token_explains_what_to_do(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let (base, rx) = oauth_server(1);
    let tab = new_tab(cx);
    let draft = oauth_draft(&base, getcat_core::model::OAuth2Grant::AuthorizationCode);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.load_draft(&draft, window, cx);
            t.send(window, cx);
        })
    });
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    let error = cx
        .read(|app| tab.read(app).response.error().cloned())
        .unwrap();
    assert_eq!(
        error,
        RequestError::OAuth(getcat_core::auth::oauth2::OAuthError::NeedsAuthorization)
    );
    assert_eq!(
        crate::ui::text::error_detail(&error),
        crate::i18n::tr!("error.detail.oauth_needs_token")
    );
    assert!(rx.try_recv().is_err(), "没有令牌时不应发出请求");
}

/// 用原始 TCP 对回调地址发一个 GET（模拟浏览器被重定向回来）。
fn browser_get(url: &str) -> String {
    let url = url::Url::parse(url).unwrap();
    let mut stream =
        std::net::TcpStream::connect((url.host_str().unwrap(), url.port().unwrap())).unwrap();
    let target = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut out = String::new();
    let _ = stream.read_to_string(&mut out);
    out
}

/// 「获取新令牌」（授权码 + PKCE）：打开系统浏览器到授权页，回调后换到令牌并落盘。
#[gpui_kit::test]
fn oauth2_get_new_token_runs_the_browser_flow(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, _rx) = oauth_server(1);
    let tab = new_tab(cx);
    let draft = oauth_draft(&base, getcat_core::model::OAuth2Grant::AuthorizationCode);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.load_draft(&draft, window, cx)));
    let auth = cx.read(|app| tab.read(app).auth.clone());
    cx.update(|_, cx| auth.update(cx, |a, cx| a.get_oauth_token(cx)));
    assert!(cx.read(|app| auth.read(app).oauth_busy()));
    wait_until(cx, |cx| cx.opened_url().is_some());
    let opened = url::Url::parse(&cx.opened_url().unwrap()).unwrap();
    assert!(opened.as_str().starts_with(&format!("{base}/authorize?")));
    let q = |k: &str| {
        opened
            .query_pairs()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.into_owned())
            .unwrap()
    };
    assert_eq!(q("code_challenge_method"), "S256");
    let callback = format!("{}?code=C&state={}", q("redirect_uri"), q("state"));
    let reply = std::thread::spawn(move || browser_get(&callback))
        .join()
        .unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    wait_until(cx, |cx| cx.read(|app| !auth.read(app).oauth_busy()));
    let message = cx.read(|app| auth.read(app).oauth_message.clone()).unwrap();
    assert!(message.0, "{message:?}");
    let config = cx.read(|app| auth.read(app).oauth_config(app)).unwrap();
    assert_eq!(
        cx.read(|app| crate::state::oauth::cached(app, &config))
            .unwrap()
            .access_token,
        "AT"
    );
    assert!(store.flush());
    assert_eq!(store.load_all().oauth_tokens.unwrap().tokens.len(), 1);
}

/// 设置里的客户端证书：主机为空 / 文件读不出来时不加入并提示；有效 PEM 加入设置，删除后移除。
#[gpui_kit::test]
fn client_cert_editor_validates_before_adding(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let (cx, store, dir) = init_with_store(cx);
    cx.update(|_, app| settings::install(app, None));
    let editor = cx.update(|window, cx| {
        cx.new(|cx| crate::ui::client_certs_editor::ClientCertsEditor::new(window, cx))
    });
    let certs =
        |cx: &mut VisualTestContext| cx.read(|app| settings::settings(app).request.client_certs);
    let pem = |cert: &str, key: &str| getcat_core::model::ClientCertKind::Pem {
        cert: dir.path().join(cert),
        key: dir.path().join(key),
    };

    cx.update(|window, cx| {
        editor.update(cx, |e, cx| {
            e.set_form("", pem("c.pem", "k.pem"), window, cx);
            e.add(window, cx);
        })
    });
    assert!(cx.read(|app| editor.read(app).error()).is_some());
    cx.update(|window, cx| {
        editor.update(cx, |e, cx| {
            e.set_form("api.test", pem("missing.pem", "missing.key"), window, cx);
            e.add(window, cx);
        })
    });
    let error = cx.read(|app| editor.read(app).error()).unwrap();
    assert!(error.contains("missing.pem"), "{error}");
    assert!(certs(cx).is_empty());

    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["client".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    std::fs::write(dir.path().join("c.pem"), cert.pem()).unwrap();
    std::fs::write(dir.path().join("k.pem"), key.serialize_pem()).unwrap();
    cx.update(|window, cx| {
        editor.update(cx, |e, cx| {
            e.set_form("*.api.test", pem("c.pem", "k.pem"), window, cx);
            e.add(window, cx);
        })
    });
    assert_eq!(cx.read(|app| editor.read(app).error()), None);
    assert_eq!(certs(cx).len(), 1);
    assert!(store.flush());
    assert_eq!(
        read_settings(&store).unwrap().request.client_certs[0].host,
        "*.api.test"
    );
    cx.update(|_, cx| editor.update(cx, |e, cx| e.remove(0, cx)));
    assert!(certs(cx).is_empty());
}

/// 匹配到的客户端证书读不出来：请求明确报错，而不是不带证书发出。
#[gpui_kit::test]
fn unreadable_client_cert_fails_the_request_explicitly(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let (cx, _store, _dir) = init_with_store(cx);
    let (base, rx) = echo_server("{}");
    cx.update(|_, app| {
        settings::install(app, None);
        settings::update(app, |s| {
            s.request.client_certs.push(getcat_core::model::ClientCert {
                host: "127.0.0.1".into(),
                kind: getcat_core::model::ClientCertKind::Pem {
                    cert: "/missing/client.crt".into(),
                    key: "/missing/client.key".into(),
                },
            })
        });
    });
    let tab = new_tab(cx);
    change_url(&tab, &format!("{base}/x"), cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    let error = cx
        .read(|app| tab.read(app).response.error().cloned())
        .unwrap();
    assert!(
        matches!(&error, RequestError::ClientCert(m) if m.contains("client.crt")),
        "{error:?}"
    );
    assert!(rx.try_recv().is_err(), "不能不带证书就发出去");
}

const POSTMAN_FIXTURE: &str =
    include_str!("../../../getcat-core/tests/fixtures/postman_sample.json");

/// 导入集合：根文件夹 + 子文件夹 + 请求 + 文件夹变量一次落地，并展开根文件夹。
#[gpui_kit::test]
fn import_collection_creates_folders_requests_and_vars(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (_, bundle) = getcat_core::import::import_collection(POSTMAN_FIXTURE, None).unwrap();
    let root = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.apply_import(bundle, cx)))
        .unwrap();
    cx.read(|app| {
        let tree = collections::collections(app);
        assert_eq!(tree.get(root).unwrap().name, "Sample API");
        let subs: Vec<String> = tree
            .children(Some(root))
            .iter()
            .map(|f| f.name.clone())
            .collect();
        assert_eq!(subs, ["Auth", "Users"]);
        let saved = ws.read(app).saved();
        assert_eq!(saved.len(), 6);
        let login = saved.iter().find(|r| r.name == "Login").unwrap();
        assert_eq!(tree.get(login.folder.unwrap()).unwrap().name, "Auth");
        let vars = variables::variables(app).folder_vars(root);
        assert_eq!(vars.len(), 2);
        assert!(ws.read(app).is_folder_expanded(root));
    });
    assert!(store.flush());
    let loaded = store.load_all();
    assert_eq!(loaded.requests.len(), 6);
    assert_eq!(loaded.collections.unwrap().folders.len(), 3);
    assert_eq!(loaded.variables.unwrap().folders[&root].len(), 2);
}

/// 根文件夹与已有的同名时自动加序号，不覆盖、不合并。
#[gpui_kit::test]
fn import_root_name_is_deduplicated(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "Sample API", cx)))
        .unwrap();
    let mut roots = Vec::new();
    for _ in 0..2 {
        let (_, bundle) = getcat_core::import::import_collection(POSTMAN_FIXTURE, None).unwrap();
        roots.push(
            cx.update(|_, cx| ws.update(cx, |ws, cx| ws.apply_import(bundle, cx)))
                .unwrap(),
        );
    }
    cx.read(|app| {
        let tree = collections::collections(app);
        assert_eq!(tree.get(roots[0]).unwrap().name, "Sample API (2)");
        assert_eq!(tree.get(roots[1]).unwrap().name, "Sample API (3)");
        assert_eq!(ws.read(app).saved().len(), 12);
    });
}

/// 导入抽屉：读不出 / 认不出的文件给出错误；认出来的给出摘要，「导入」后清空。
#[gpui_kit::test]
fn import_sheet_previews_and_reports_errors(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let sheet = cx.update(|_, cx| ws.update(cx, |ws, cx| ws.ensure_import_sheet(cx)));
    cx.update(|_, cx| {
        sheet.update(cx, |s, cx| {
            s.load_text_for_test(r#"{"hello":1}"#, "a.json", cx)
        })
    });
    cx.read(|app| {
        let s = sheet.read(app);
        assert!(s.bundle().is_none());
        assert!(s.error_text().is_some());
    });
    cx.update(|_, cx| {
        sheet.update(cx, |s, cx| {
            s.load_text_for_test(POSTMAN_FIXTURE, "c.json", cx)
        })
    });
    cx.read(|app| {
        let s = sheet.read(app);
        assert_eq!(s.bundle().unwrap().requests.len(), 6);
        assert!(s.error_text().is_none());
    });
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.import_collection(window, cx)));
    cx.read(|app| {
        assert_eq!(ws.read(app).saved().len(), 6);
        assert!(sheet.read(app).bundle().is_none(), "导入后清空");
    });
}

const PETSTORE_FIXTURE: &str = include_str!("../../../getcat-core/tests/fixtures/petstore.yaml");

/// 导出文件夹为 Postman 集合：导出的 JSON 再导入回来结构一致。
#[gpui_kit::test]
fn export_folder_produces_postman_collection(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (_, bundle) = getcat_core::import::import_collection(POSTMAN_FIXTURE, None).unwrap();
    let root = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.apply_import(bundle, cx)))
        .unwrap();
    let export = cx
        .read(|app| ws.read(app).postman_export(root, app))
        .unwrap();
    assert!(export.ops_skipped.is_empty());
    let (_, back) = getcat_core::import::import_collection(&export.json, None).unwrap();
    assert_eq!(back.folders[0].name, "Sample API");
    assert_eq!(back.requests.len(), 6);
    assert!(
        cx.read(|app| ws.read(app).postman_export(Ulid::generate(), app))
            .is_none()
    );
}

/// 从规范重新同步：新增的请求落进对应文件夹，变更的请求原地更新，base URL 跟着变。
#[gpui_kit::test]
fn resync_applies_plan(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (_, bundle) =
        getcat_core::import::import_collection(PETSTORE_FIXTURE, Some("/specs/petstore.yaml"))
            .unwrap();
    let root = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.apply_import(bundle, cx)))
        .unwrap();
    let next = PETSTORE_FIXTURE
        .replace(
            "https://{env}.petstore.example.com/v1",
            "https://{env}.petstore.example.com/v2",
        )
        .replace(
            "  /health:\n",
            "  /stats:\n    get:\n      tags: [store]\n      operationId: stats\n      responses:\n        '200': { description: ok }\n  /health:\n",
        )
        .replace("      operationId: deletePet\n", "      operationId: deletePet\n      parameters:\n        - { name: force, in: query }\n");
    let plan = cx
        .read(|app| ws.read(app).resync_plan_from_text(root, &next, app))
        .unwrap();
    assert_eq!(plan.added.len(), 1);
    assert_eq!(plan.changed.len(), 1);
    assert!(plan.removed.is_empty());
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.apply_sync_plan(plan, window, cx)));
    cx.read(|app| {
        let tree = collections::collections(app);
        assert_eq!(
            tree.get(root).unwrap().config.base_url,
            "https://api.petstore.example.com/v2"
        );
        // 记下新的规范地址：下次同步不再把它当差异
        assert_eq!(
            tree.get(root)
                .unwrap()
                .source
                .as_ref()
                .unwrap()
                .server
                .as_deref(),
            Some("https://api.petstore.example.com/v2")
        );
        let saved = ws.read(app).saved();
        assert_eq!(saved.len(), 8);
        let stats = saved.iter().find(|r| r.name == "stats").unwrap();
        assert_eq!(tree.get(stats.folder.unwrap()).unwrap().name, "store");
        let delete = saved.iter().find(|r| r.name == "deletePet").unwrap();
        assert!(delete.draft.params.iter().any(|p| p.key == "force"));
    });
    assert!(store.flush());
    assert_eq!(store.load_all().requests.len(), 8);
    // 不是 OpenAPI 的内容不能拿来同步
    assert!(
        cx.read(|app| ws
            .read(app)
            .resync_plan_from_text(root, POSTMAN_FIXTURE, app))
            .is_err()
    );
}

/// 规范文件不见了：给出带路径的错误，而不是静默什么都不做。
#[gpui_kit::test]
fn resync_missing_spec_reports_error(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (_, bundle) = getcat_core::import::import_collection(
        PETSTORE_FIXTURE,
        Some("/definitely/missing/petstore.yaml"),
    )
    .unwrap();
    let root = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.apply_import(bundle, cx)))
        .unwrap();
    let path = cx
        .read(|app| Workspace::resync_spec_path(root, app))
        .unwrap();
    let err = crate::state::workspace::read_spec(&path).unwrap_err();
    assert!(err.contains("/definitely/missing/petstore.yaml"), "{err}");
    // 非 OpenAPI 来源的文件夹没有可同步的规范
    let plain = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "Plain", cx)))
        .unwrap();
    assert!(
        cx.read(|app| Workspace::resync_spec_path(plain, app))
            .is_none()
    );
}

/// 规范解析是纯函数，不碰 App：可以整个放到后台线程跑（大规范不卡界面）。
#[test]
fn spec_parsing_runs_without_app_context() {
    let bundle = crate::state::workspace::parse_spec(PETSTORE_FIXTURE, Some("/s.yaml")).unwrap();
    assert_eq!(bundle.requests.len(), 7);
    assert!(crate::state::workspace::parse_spec(POSTMAN_FIXTURE, None).is_err());
}

/// 同步后，打开着且没改动的标签跟着更新；有未保存修改的标签不动（用户的草稿优先）。
#[gpui_kit::test]
fn resync_refreshes_clean_tabs_and_leaves_dirty_ones(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let (_, bundle) =
        getcat_core::import::import_collection(PETSTORE_FIXTURE, Some("/s.yaml")).unwrap();
    let root = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.apply_import(bundle, cx)))
        .unwrap();
    let id_of = |name: &str, cx: &mut VisualTestContext| {
        cx.read(|app| {
            ws.read(app)
                .saved()
                .iter()
                .find(|r| r.name == name)
                .unwrap()
                .id
        })
    };
    let list = id_of("List all pets", cx);
    let create = id_of("Create a pet", cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_saved(list, window, cx);
            ws.open_saved(create, window, cx);
        })
    });
    // 把 create 的标签改脏
    let create_tab = cx.read(|app| {
        let ws = ws.read(app);
        (0..ws.tab_count())
            .map(|i| ws.tab_at(i))
            .find(|t| t.read(app).saved_id == Some(create))
            .unwrap()
    });
    change_url(&create_tab, "/pets?mine=1", cx);
    let next = PETSTORE_FIXTURE.replace("  /pets:\n", "  /animals:\n");
    let plan = cx
        .read(|app| ws.read(app).resync_plan_from_text(root, &next, app))
        .unwrap();
    assert_eq!(plan.changed.len(), 2, "list 与 create 的 URL 都变了");
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.apply_sync_plan(plan, window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        let tab_url = |id: Ulid| {
            (0..ws.tab_count())
                .map(|i| ws.tab_at(i))
                .find(|t| t.read(app).saved_id == Some(id))
                .map(|t| t.read(app).draft(app).url)
                .unwrap()
        };
        assert_eq!(tab_url(list), "/animals");
        assert_eq!(tab_url(create), "/pets?mine=1", "脏标签保留用户的草稿");
        let list_tab = (0..ws.tab_count())
            .map(|i| ws.tab_at(i))
            .find(|t| t.read(app).saved_id == Some(list))
            .unwrap();
        assert!(!list_tab.read(app).dirty, "刷新后的标签仍是干净的");
    });
}

fn history_fixture(
    method: Method,
    url: &str,
    status: Option<u16>,
) -> getcat_core::model::HistoryEntry {
    getcat_core::model::HistoryEntry {
        id: Ulid::generate(),
        timestamp: getcat_core::model::now_ms(),
        draft: RequestDraft {
            method,
            url: url.into(),
            ..Default::default()
        },
        status,
        duration_ms: 5,
        body_len: None,
        error: None,
        folder: None,
        response: None,
        saved_id: None,
        saved_name: None,
        env_id: None,
        env_name: None,
        is_sse: false,
        schedule_id: None,
        schedule_name: None,
        status_label: None,
        detail: None,
    }
}

/// 历史搜索框：输入即过滤（URL 词 / 方法 / 状态），清空恢复全量；新记录进来时过滤结果同步更新。
#[gpui_kit::test]
fn history_filter_narrows_rows(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let users = history_fixture(Method::Get, "https://api.test/users", Some(200));
    let orders = history_fixture(Method::Post, "https://api.test/orders", Some(500));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.record_history(users.clone(), cx);
            ws.record_history(orders.clone(), cx);
            ws.open_sidebar_section(SidebarSection::History, cx);
            ws.set_history_filter("users", window, cx);
        });
    });
    let ids = |cx: &mut gpui_kit::VisualTestContext| {
        cx.read(|app| {
            ws.read(app)
                .visible_history()
                .iter()
                .map(|h| h.id)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(ids(cx), vec![users.id]);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.set_history_filter("5xx", window, cx)));
    assert_eq!(ids(cx), vec![orders.id]);
    // 新记录：命中的进来，不命中的不进来
    let more = history_fixture(Method::Get, "https://api.test/x", Some(503));
    let ok = history_fixture(Method::Get, "https://api.test/y", Some(200));
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.record_history(more.clone(), cx);
            ws.record_history(ok.clone(), cx);
        })
    });
    assert_eq!(ids(cx), vec![more.id, orders.id]);
    // 删除同步
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.delete_history_entry(more.id, cx)));
    assert_eq!(ids(cx), vec![orders.id]);
    // 无结果时渲染空态不崩
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_filter("nothing-here", window, cx)
        })
    });
    assert!(ids(cx).is_empty());
    cx.draw(
        gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
        gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(760.)),
        |_, _| ws.clone().into_any_element(),
    );
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.set_history_filter("  ", window, cx)));
    assert_eq!(ids(cx).len(), 3);
}

/// 历史行「保存到集合」：开成新标签后存进指定文件夹，历史本身不变。
#[gpui_kit::test]
fn save_history_entry_to_collection(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let entry = history_fixture(Method::Delete, "https://api.test/items/{{id}}", Some(204));
    let saved = cx
        .update(|window, cx| {
            ws.update(cx, |ws, cx| {
                let folder = ws.create_folder(None, "Items", cx).unwrap();
                ws.record_history(entry.clone(), cx);
                let tab = ws.open_history_for_save(entry.id, window, cx).unwrap();
                ws.finish_save(tab, "Delete item".into(), Some(folder), cx)
            })
        })
        .unwrap();
    cx.read(|app| {
        let ws = ws.read(app);
        let req = ws.saved().iter().find(|r| r.id == saved).unwrap();
        assert_eq!(req.draft.url, "https://api.test/items/{{id}}");
        assert_eq!(req.draft.method, Method::Delete);
        assert!(req.folder.is_some());
        assert_eq!(ws.history().len(), 1);
        assert_eq!(ws.active_tab().read(app).saved_id, Some(saved));
    });
    assert!(store.flush());
    assert!(store.load_all().requests.iter().any(|r| r.id == saved));
    // 不存在的条目
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            assert!(
                ws.open_history_for_save(Ulid::generate(), window, cx)
                    .is_none()
            )
        })
    });
}

/// 「保留条数」设置：记录时按它截断；调小时立刻截断、落盘，并删掉被淘汰条目的正文文件。
#[gpui_kit::test]
fn history_respects_max_entries_setting(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| settings::update(cx, |s| s.history.max_entries = 12));
    let mut entries = Vec::new();
    for i in 0..15 {
        let mut e = history_fixture(Method::Get, &format!("https://a/{i}"), Some(200));
        e.response = Some(getcat_core::model::HistoryResponse {
            content_type: None,
            headers: Vec::new(),
            body_file: true,
            truncated: false,
        });
        store.write_history_body(e.id, b"x".to_vec());
        entries.push(e);
    }
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            for e in &entries {
                ws.record_history(e.clone(), cx);
            }
        })
    });
    cx.read(|app| {
        let h = ws.read(app).history();
        assert_eq!(h.len(), 12);
        assert_eq!(h[0].id, entries[14].id);
    });
    assert!(store.flush());
    assert!(
        store.read_history_body(entries[2].id).is_err(),
        "被淘汰的正文要删"
    );
    assert!(store.read_history_body(entries[3].id).is_ok());
    // 调小：停手后（去抖）截断并落盘
    cx.update(|_, cx| settings::update(cx, |s| s.history.max_entries = 10));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.read(|app| assert_eq!(ws.read(app).history().len(), 10));
    assert!(store.flush());
    assert_eq!(store.load_all().history.len(), 10);
    assert!(store.read_history_body(entries[4].id).is_err());
    assert!(store.read_history_body(entries[5].id).is_ok());
}

fn send_from_workspace(ws: &Entity<Workspace>, url: &str, cx: &mut VisualTestContext) {
    let tab = cx.read(|app| ws.read(app).active_tab());
    set_url_and_send(&tab, url, cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    cx.run_until_parked();
}

/// 开了「保存响应」：历史条目带响应头摘要，正文写进 history/<id>.body；没开时什么都不存。
#[gpui_kit::test]
fn history_saves_response_body_when_enabled(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    send_from_workspace(&ws, &fake_json_server(r#"{"off":1}"#), cx);
    cx.read(|app| assert!(ws.read(app).history()[0].response.is_none()));

    cx.update(|_, cx| settings::update(cx, |s| s.history.save_responses = true));
    send_from_workspace(&ws, &fake_json_server(r#"{"on":2}"#), cx);
    let entry = cx.read(|app| ws.read(app).history()[0].clone());
    let resp = entry.response.clone().expect("开了保存响应");
    assert_eq!(resp.content_type.as_deref(), Some("application/json"));
    assert!(
        resp.headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-length"))
    );
    assert!(resp.body_file && !resp.truncated);
    assert!(store.flush());
    assert_eq!(store.read_history_body(entry.id).unwrap(), br#"{"on":2}"#);
    assert_eq!(store.load_all().history[0].response, Some(resp));
}

/// 正文超过上限：只存前 max_body_kb，标记截断。
#[gpui_kit::test]
fn history_body_is_truncated_at_limit(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| {
        settings::update(cx, |s| {
            s.history.save_responses = true;
            s.history.max_body_kb = 16;
        })
    });
    let big: &'static str = Box::leak(format!("\"{}\"", "z".repeat(20 * 1024)).into_boxed_str());
    send_from_workspace(&ws, &fake_json_server(big), cx);
    let entry = cx.read(|app| ws.read(app).history()[0].clone());
    assert!(entry.response.as_ref().unwrap().truncated);
    assert!(store.flush());
    assert_eq!(store.read_history_body(entry.id).unwrap().len(), 16 * 1024);
}

/// 单删 / 清空历史时同步删正文文件；启动时清理孤儿正文。
#[gpui_kit::test]
fn deleting_history_removes_body_file(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| settings::update(cx, |s| s.history.save_responses = true));
    send_from_workspace(&ws, &fake_json_server(r#"{"a":1}"#), cx);
    send_from_workspace(&ws, &fake_json_server(r#"{"b":2}"#), cx);
    let (first, second) = cx.read(|app| {
        let h = ws.read(app).history();
        (h[0].id, h[1].id)
    });
    assert!(store.flush());
    assert!(store.read_history_body(first).is_ok());
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.delete_history_entry(first, cx)));
    assert!(store.flush());
    assert!(store.read_history_body(first).is_err());
    assert!(store.read_history_body(second).is_ok());
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.clear_history(cx)));
    assert!(store.flush());
    assert!(store.read_history_body(second).is_err());

    // Orphan body left on disk without a history.json entry (e.g. crash before flush) must be
    // pruned on startup. Backdate the ULID so fast runners do not land in the same millisecond
    // as Workspace::new's cutoff guard.
    let orphan_ms = u64::try_from(getcat_core::model::now_ms())
        .unwrap_or(1_000)
        .saturating_sub(1_000);
    let orphan = Ulid::from_parts(orphan_ms, 1);
    store.write_history_body(orphan, b"o".to_vec());
    assert!(store.flush());
    let _ws2 = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.run_until_parked();
    assert!(store.flush());
    assert!(store.read_history_body(orphan).is_err());
}

/// 响应 JSONPath 过滤：命中时正文区换成美化后的结果；清空表达式恢复；重新发送后对新响应重跑。
#[gpui_kit::test]
fn response_filter_shows_matches(cx: &mut TestAppContext) {
    use crate::state::response_filter::FilterStatus;
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    // 发送前：没有响应，不可用
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_response_filter("$.a", window, cx)));
    cx.read(|app| {
        assert!(matches!(
            tab.read(app).filter.status,
            FilterStatus::Unavailable(_)
        ))
    });
    set_url_and_send(
        &tab,
        &fake_json_server(r#"{"items":[{"id":1},{"id":2}],"a":"x"}"#),
        cx,
    );
    wait_until(cx, |cx| cx.read(|app| tab.read(app).response.is_done()));
    // 已有的表达式在响应到达时自动重跑
    cx.read(|app| assert_eq!(tab.read(app).filter.status, FilterStatus::Matches(1)));
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_response_filter("$.items[*].id", window, cx)
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.filter.status, FilterStatus::Matches(2));
        assert_eq!(
            t.filter.output.as_ref().unwrap().read(app).value().as_ref(),
            "[\n  1,\n  2\n]"
        );
        // 通配表达式不能写成后置操作路径
        assert!(t.filter.simple_path(app).is_none());
    });
    draw_tab(&tab, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_response_filter("  ", window, cx)));
    cx.read(|app| assert_eq!(tab.read(app).filter.status, FilterStatus::Off));
}

/// 表达式写错：报错，不替换正文；非 JSON 响应：不可用。
#[gpui_kit::test]
fn response_filter_error_is_reported(cx: &mut TestAppContext) {
    use crate::state::response_filter::FilterStatus;
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    set_url_and_send(&tab, &fake_json_server(r#"{"a":1}"#), cx);
    wait_until(cx, |cx| cx.read(|app| tab.read(app).response.is_done()));
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_response_filter("$.a[", window, cx)));
    cx.read(|app| {
        assert!(matches!(
            tab.read(app).filter.status,
            FilterStatus::Error(_)
        ))
    });
    draw_tab(&tab, cx);
    // 清空响应后同一个表达式变成不可用（不会拿旧响应的解析结果）
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_response_filter("$.a", window, cx);
            t.clear_response(window, cx);
        })
    });
    cx.read(|app| {
        assert!(matches!(
            tab.read(app).filter.status,
            FilterStatus::Unavailable(_)
        ))
    });
}

/// 「提取为变量」：简单路径追加成一条提取后置操作，标签置脏；复杂表达式拒绝。
#[gpui_kit::test]
fn extract_filter_as_variable_adds_post_op(cx: &mut TestAppContext) {
    use getcat_core::model::{PostOpKind, ResponseSource, VarScope};
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    set_url_and_send(
        &tab,
        &fake_json_server(r#"{"data":{"token":"t"},"list":[1]}"#),
        cx,
    );
    wait_until(cx, |cx| cx.read(|app| tab.read(app).response.is_done()));
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.dirty = false;
            t.set_response_filter("$.list[*]", window, cx);
            assert!(!t.extract_filter_as_variable("x", VarScope::Global, window, cx));
            t.set_response_filter("$.data.token", window, cx);
            assert!(!t.extract_filter_as_variable("  ", VarScope::Global, window, cx));
            assert!(t.extract_filter_as_variable(" token ", VarScope::Environment, window, cx));
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.dirty);
        let ops = t.draft(app).post_ops;
        assert_eq!(ops.len(), 1);
        assert_eq!(
            ops[0].kind,
            PostOpKind::Extract {
                scope: VarScope::Environment,
                key: "token".into(),
                source: ResponseSource::JsonPath {
                    path: "$.data.token".into()
                },
            }
        );
    });
}

fn compare_status_text(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Result<(usize, usize), String> {
    use crate::ui::compare_sheet::CompareStatus;
    wait_until(cx, |cx| {
        cx.read(|app| {
            !matches!(
                ws.read(app)
                    .compare_sheet
                    .as_ref()
                    .unwrap()
                    .read(app)
                    .status,
                CompareStatus::Loading | CompareStatus::Idle
            )
        })
    });
    cx.read(|app| {
        match &ws
            .read(app)
            .compare_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .status
        {
            CompareStatus::Ready {
                deleted, inserted, ..
            } => Ok((*deleted, *inserted)),
            CompareStatus::Failed(e) => Err(e.to_string()),
            _ => unreachable!(),
        }
    })
}

/// 历史条目（保存了正文）与当前标签的响应对比：JSON 美化后逐行比。
#[gpui_kit::test]
fn compare_history_with_current_response(cx: &mut TestAppContext) {
    use crate::state::workspace::CompareSource;
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| settings::update(cx, |s| s.history.save_responses = true));
    send_from_workspace(&ws, &fake_json_server(r#"{"a":1,"b":2}"#), cx);
    let old = cx.read(|app| ws.read(app).history()[0].id);
    send_from_workspace(&ws, &fake_json_server(r#"{"a":1,"b":3}"#), cx);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.start_compare(CompareSource::History(old), CompareSource::Current, cx)
        })
    });
    assert_eq!(compare_status_text(&ws, cx), Ok((1, 1)));
    cx.read(|app| {
        let sheet = ws.read(app).compare_sheet.as_ref().unwrap().read(app);
        assert!(sheet.left.contains("GET"));
        assert!(sheet.right.contains("200"));
    });
    // 渲染抽屉内容不崩
    let sheet = cx.read(|app| ws.read(app).compare_sheet.as_ref().unwrap().clone());
    cx.draw(
        gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
        gpui_kit::size(gpui_kit::px(760.), gpui_kit::px(600.)),
        |_, _| sheet.clone().into_any_element(),
    );
}

/// 标记一条，再与另一条对比：较早的放左边；相同内容报「完全相同」。
#[gpui_kit::test]
fn compare_two_history_entries(cx: &mut TestAppContext) {
    use crate::state::workspace::CompareSource;
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| settings::update(cx, |s| s.history.save_responses = true));
    send_from_workspace(&ws, &fake_json_server("line1\nline2\n"), cx);
    send_from_workspace(&ws, &fake_json_server("line1\nline2\nline3\n"), cx);
    let (newer, older) = cx.read(|app| {
        let h = ws.read(app).history();
        (h[0].id, h[1].id)
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.mark_history_for_compare(older, cx);
            ws.start_compare(
                CompareSource::History(older),
                CompareSource::History(newer),
                cx,
            )
        })
    });
    assert_eq!(compare_status_text(&ws, cx), Ok((0, 1)));
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.start_compare(
                CompareSource::History(newer),
                CompareSource::History(newer),
                cx,
            )
        })
    });
    assert_eq!(compare_status_text(&ws, cx), Ok((0, 0)));
    cx.read(|app| assert_eq!(ws.read(app).compare_mark, Some(older)));
}

/// 没保存正文的历史条目、没有响应的当前标签：直接报原因。
#[gpui_kit::test]
fn compare_requires_saved_body(cx: &mut TestAppContext) {
    use crate::state::workspace::CompareSource;
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let bare = history_fixture(Method::Get, "https://a", Some(200));
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.record_history(bare.clone(), cx);
            ws.start_compare(CompareSource::History(bare.id), CompareSource::Current, cx)
        })
    });
    let err = compare_status_text(&ws, cx).unwrap_err();
    assert!(
        err.contains("Save responses") || err.contains("保存响应"),
        "{err}"
    );
    // 历史有正文但当前标签没有响应
    cx.update(|_, cx| settings::update(cx, |s| s.history.save_responses = true));
    send_from_workspace(&ws, &fake_json_server(r#"{"a":1}"#), cx);
    let saved = cx.read(|app| ws.read(app).history()[0].id);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.new_tab(window, cx);
            ws.start_compare(CompareSource::History(saved), CompareSource::Current, cx)
        })
    });
    assert!(compare_status_text(&ws, cx).is_err());
}

fn open_palette(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<crate::ui::command_palette::CommandPalette> {
    // 对话框要求窗口根是 Root，测试窗口不是：直接走「快照候选项 + reset」这半段
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            let candidates = ws.palette_candidates(cx);
            let palette = ws.ensure_palette(window, cx);
            palette.update(cx, |p, cx| p.reset(candidates, window, cx));
            palette
        })
    })
}

fn save_named(ws: &Entity<Workspace>, name: &str, url: &str, cx: &mut VisualTestContext) -> Ulid {
    let name = name.to_string();
    let url = url.to_string();
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.new_tab(window, cx);
            let tab = ws.active_tab();
            tab.update(cx, |t, cx| {
                t.url.update(cx, |u, cx| u.set_value(url, window, cx))
            });
            ws.finish_save(tab, name, None, cx).unwrap()
        })
    })
}

/// 模糊查询把对的已保存请求排到第一；回车执行 = 切到该请求的标签。
#[gpui_kit::test]
fn palette_ranks_and_executes_saved_request(cx: &mut TestAppContext) {
    use crate::state::palette::PaletteItem;
    use crate::ui::command_palette::PaletteEvent;
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let list = save_named(&ws, "List users", "https://a/users", cx);
    let _create = save_named(&ws, "Create order", "https://a/orders", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    let palette = open_palette(&ws, cx);
    cx.update(|window, cx| palette.update(cx, |p, cx| p.set_query("lsus", window, cx)));
    cx.read(|app| {
        assert_eq!(
            palette.read(app).selected_item(),
            Some(PaletteItem::Saved(list))
        )
    });
    // 回车 → 事件 → Workspace 执行
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = events.clone();
    let _sub = cx.update(|_, cx| {
        cx.subscribe(&palette, move |_, ev: &PaletteEvent, _| {
            if let PaletteEvent::Run(item) = ev {
                sink.borrow_mut().push(*item);
            }
        })
    });
    cx.update(|_, cx| palette.update(cx, |p, cx| p.confirm(cx)));
    cx.run_until_parked();
    assert_eq!(*events.borrow(), vec![PaletteItem::Saved(list)]);
    cx.read(|app| assert_eq!(ws.read(app).active_tab().read(app).saved_id, Some(list)));
    cx.draw(
        gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
        gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(760.)),
        |_, _| ws.clone().into_any_element(),
    );
}

/// 环境项：执行即切换激活环境；「不使用环境」切回 None。
#[gpui_kit::test]
fn palette_switches_environment(cx: &mut TestAppContext) {
    use crate::state::palette::PaletteItem;
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let env = getcat_core::model::Environment {
        id: Ulid::generate(),
        name: "Staging".into(),
        variables: Vec::new(),
        color: None,
        protected: false,
        parent_id: None,
    };
    let id = env.id;
    cx.update(|_, cx| variables::update(cx, |s| s.environments.push(env)));
    let palette = open_palette(&ws, cx);
    cx.update(|window, cx| palette.update(cx, |p, cx| p.set_query("staging", window, cx)));
    let item = cx.read(|app| palette.read(app).selected_item());
    assert_eq!(item, Some(PaletteItem::Environment(Some(id))));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.run_palette_item(item.unwrap(), window, cx)));
    cx.read(|app| assert_eq!(variables::variables(app).active_environment, Some(id)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.run_palette_item(PaletteItem::Environment(None), window, cx)
        })
    });
    cx.read(|app| assert_eq!(variables::variables(app).active_environment, None));
}

/// 命令项：新标签、切换侧栏；文件夹项：展开到该文件夹。
#[gpui_kit::test]
fn palette_runs_command(cx: &mut TestAppContext) {
    use crate::state::palette::{PaletteCommand, PaletteItem};
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tabs = cx.read(|app| ws.read(app).tab_count());
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.run_palette_item(PaletteItem::Command(PaletteCommand::NewTab), window, cx)
        })
    });
    cx.read(|app| assert_eq!(ws.read(app).tab_count(), tabs + 1));
    let collapsed = cx.read(|app| ws.read(app).sidebar_collapsed());
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.run_palette_item(
                PaletteItem::Command(PaletteCommand::ToggleSidebar),
                window,
                cx,
            )
        })
    });
    cx.read(|app| assert_eq!(ws.read(app).sidebar_collapsed(), !collapsed));
    let (root, child) = cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let root = ws.create_folder(None, "Orders", cx).unwrap();
            let child = ws.create_folder(Some(root), "Refunds", cx).unwrap();
            (root, child)
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            if ws.is_folder_expanded(root) {
                ws.toggle_folder(root, cx);
            }
            ws.run_palette_item(PaletteItem::Folder(child), window, cx)
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.sidebar_section(), SidebarSection::Saved);
        assert!(ws.is_folder_expanded(root) && ws.is_folder_expanded(child));
    });
    // 空查询列出全部命令
    let palette = open_palette(&ws, cx);
    cx.read(|app| {
        let n = palette
            .read(app)
            .results
            .iter()
            .filter(|e| matches!(e.candidate.item, PaletteItem::Command(_)))
            .count();
        assert_eq!(n, PaletteCommand::ALL.len());
    });
}

#[gpui_kit::test]
fn palette_finds_and_opens_template(cx: &mut TestAppContext) {
    use crate::state::palette::PaletteItem;

    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let palette = open_palette(&ws, cx);

    cx.update(|window, cx| palette.update(cx, |p, cx| p.set_query("jsonc", window, cx)));
    let item = cx.read(|app| {
        palette
            .read(app)
            .results
            .iter()
            .find(|e| e.candidate.item == PaletteItem::Template("feature-jsonc-body"))
            .map(|e| e.candidate.item)
    });
    assert_eq!(item, Some(PaletteItem::Template("feature-jsonc-body")));

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.run_palette_item(item.unwrap(), window, cx)));
    cx.read(|app| {
        let tab = ws.read(app).active_tab().clone();
        assert_eq!(tab.read(app).request_section, RequestSection::Body);
        assert!(tab.read(app).draft(app).url.contains("httpbin.org/post"));
    });
}

/// 键盘：↓↑ 移动选中、到头不绕回；没有结果时回车什么都不做。
#[gpui_kit::test]
fn palette_keyboard_navigation(cx: &mut TestAppContext) {
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let palette = open_palette(&ws, cx);
    let sel = |cx: &mut VisualTestContext| cx.read(|app| palette.read(app).selected);
    assert_eq!(sel(cx), 0);
    cx.update(|_, cx| palette.update(cx, |p, cx| p.move_selection(-1, cx)));
    assert_eq!(sel(cx), 0);
    cx.update(|_, cx| {
        palette.update(cx, |p, cx| {
            p.move_selection(1, cx);
            p.move_selection(1, cx);
        })
    });
    assert_eq!(sel(cx), 2);
    cx.update(|_, cx| palette.update(cx, |p, cx| p.move_selection(1000, cx)));
    let last = cx.read(|app| palette.read(app).results.len() - 1);
    assert_eq!(sel(cx), last);
    // 改查询 → 选中回到第一项
    cx.update(|window, cx| palette.update(cx, |p, cx| p.set_query("new", window, cx)));
    assert_eq!(sel(cx), 0);
    cx.update(|window, cx| palette.update(cx, |p, cx| p.set_query("qqqqzzzz", window, cx)));
    cx.read(|app| {
        assert!(palette.read(app).results.is_empty());
        assert!(palette.read(app).selected_item().is_none());
    });
    // capture_key_down 截获的按键：上下移动、Esc 发关闭事件、其它键放给输入框
    cx.update(|window, cx| palette.update(cx, |p, cx| p.set_query("", window, cx)));
    let dismissed = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = dismissed.clone();
    let _sub = cx.update(|_, cx| {
        cx.subscribe(
            &palette,
            move |_, ev: &crate::ui::command_palette::PaletteEvent, _| {
                if matches!(ev, crate::ui::command_palette::PaletteEvent::Dismiss) {
                    flag.set(true);
                }
            },
        )
    });
    cx.update(|_, cx| {
        palette.update(cx, |p, cx| {
            assert!(p.handle_key("down", cx));
            assert!(p.handle_key("down", cx));
            assert!(p.handle_key("up", cx));
            assert!(!p.handle_key("a", cx));
            assert!(p.handle_key("escape", cx));
        })
    });
    cx.run_until_parked();
    assert_eq!(sel(cx), 1);
    assert!(dismissed.get());
    let p2 = palette.clone();
    cx.draw(
        gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
        gpui_kit::size(gpui_kit::px(560.), gpui_kit::px(500.)),
        move |_, _| p2.clone().into_any_element(),
    );
}

/// 评审修复：在「保留条数」里逐键输入（200 → 5 被夹到 10 → 50 → 500）不能在中途删历史；
/// 只有停手后的最终值才生效。
#[gpui_kit::test]
fn typing_history_limit_does_not_drop_entries_midway(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            for i in 0..15 {
                ws.record_history(
                    history_fixture(Method::Get, &format!("https://a/{i}"), Some(200)),
                    cx,
                );
            }
        })
    });
    for v in [5, 50, 500] {
        cx.update(|_, cx| {
            settings::update(cx, |s| {
                s.history.max_entries = v;
                s.history = s.history.clamped();
            })
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
    }
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.read(|app| assert_eq!(ws.read(app).history().len(), 15));
    assert!(store.flush());
    assert_eq!(store.load_all().history.len(), 15);
}

/// 评审修复：启动时按上限截断的结果要写回 history.json（否则被启动清理删掉正文的条目会在
/// 调大上限后带着「有正文」的标记回来）。
#[gpui_kit::test]
fn startup_truncation_is_persisted(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    cx.update(|_, cx| settings::update(cx, |s| s.history.max_entries = 10));
    let history: Vec<_> = (0..14)
        .map(|i| history_fixture(Method::Get, &format!("https://a/{i}"), Some(200)))
        .collect();
    let loaded = getcat_core::store::Loaded {
        history,
        ..Default::default()
    };
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.run_until_parked();
    cx.read(|app| assert_eq!(ws.read(app).history().len(), 10));
    assert!(store.flush());
    assert_eq!(store.load_all().history.len(), 10);
}

/// 评审修复：单条正文上限不超过对比上限；截断的一侧在对比标题里标出来。
#[gpui_kit::test]
fn compare_marks_truncated_side(cx: &mut TestAppContext) {
    use crate::state::workspace::CompareSource;
    assert!(
        *getcat_core::model::HISTORY_BODY_KB_RANGE.end() as usize * 1024
            <= getcat_core::diff::MAX_DIFF_BYTES
    );
    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|_, cx| {
        settings::update(cx, |s| {
            s.history.save_responses = true;
            s.history.max_body_kb = 16;
        })
    });
    let big: &'static str = Box::leak(format!("\"{}\"", "q".repeat(20 * 1024)).into_boxed_str());
    send_from_workspace(&ws, &fake_json_server(big), cx);
    let id = cx.read(|app| ws.read(app).history()[0].id);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.start_compare(CompareSource::History(id), CompareSource::Current, cx)
        })
    });
    let _ = compare_status_text(&ws, cx);
    cx.read(|app| {
        let sheet = ws.read(app).compare_sheet.as_ref().unwrap().read(app);
        assert!(sheet.left_note.is_some(), "截断的一侧要有说明");
        assert!(sheet.right_note.is_none());
    });
}

// ---- 集合运行器 ----

/// 一直应答的 JSON 服务；返回基址与按到达顺序记录的请求路径。
fn recording_json_server(body: &'static str) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let line = String::from_utf8_lossy(&got);
            let path = line.split(' ').nth(1).unwrap_or("").to_string();
            log.lock().unwrap().push(path);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), seen)
}

/// 文件夹 `Run` + 若干请求（名字 → URL），装进全局集合；返回文件夹 id 与保存的请求。
fn runner_fixture(
    cx: &mut VisualTestContext,
    requests: &[(&str, String)],
) -> (Ulid, Vec<SavedRequest>) {
    let folder = Folder::new("Run", None);
    let id = folder.id;
    cx.update(|_, cx| {
        collections::install(
            cx,
            Some(getcat_core::folders::Collections {
                folders: vec![folder],
            }),
            false,
        );
        variables::install(cx, None, false);
    });
    let saved = requests
        .iter()
        .map(|(name, url)| {
            let mut r = SavedRequest::new(
                *name,
                RequestDraft {
                    url: url.clone(),
                    ..Default::default()
                },
            );
            r.folder = Some(id);
            r
        })
        .collect();
    (id, saved)
}

fn new_runner(cx: &mut VisualTestContext) -> Entity<crate::state::runner::RunnerState> {
    cx.update(|_, cx| cx.new(|_| crate::state::runner::RunnerState::default()))
}

fn wait_runner_done(
    runner: &Entity<crate::state::runner::RunnerState>,
    cx: &mut VisualTestContext,
) {
    wait_until(cx, |cx| cx.read(|app| !runner.read(app).is_running()));
}

#[gpui_kit::test]
fn runner_runs_folder_and_collects_results(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let (base, seen) = recording_json_server(r#"{"ok":true}"#);
    let (folder, saved) = runner_fixture(
        cx,
        &[("b", format!("{base}/b")), ("a", format!("{base}/a"))],
    );
    let runner = new_runner(cx);
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.select_folder(folder, &saved, cx);
            r.iterations = 2;
            r.start(&saved, cx);
        })
    });
    assert!(cx.read(|app| runner.read(app).is_running()));
    wait_runner_done(&runner, cx);
    cx.read(|app| {
        let r = runner.read(app);
        let summary = r.summary.as_ref().expect("summary");
        assert_eq!(summary.results.len(), 4);
        assert_eq!(summary.failed(), 0);
        assert_eq!(r.results().len(), 4);
    });
    // 与侧栏同序：按名字
    assert_eq!(*seen.lock().unwrap(), ["/a", "/b", "/a", "/b"]);
}

#[gpui_kit::test]
fn runner_lists_only_http_and_counts_skipped(cx: &mut TestAppContext) {
    let cx = init(cx);
    let (folder, saved) = runner_fixture(
        cx,
        &[
            ("http", "http://127.0.0.1:1/a".to_string()),
            ("feed", "wss://127.0.0.1:1/feed".to_string()),
        ],
    );
    let runner = new_runner(cx);
    cx.update(|_, cx| runner.update(cx, |r, cx| r.select_folder(folder, &saved, cx)));
    cx.read(|app| {
        let r = runner.read(app);
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.skipped_non_http, 1);
    });
}

#[gpui_kit::test]
fn runner_reorder_and_skip(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let (base, seen) = recording_json_server("{}");
    let (folder, mut saved) = runner_fixture(
        cx,
        &[
            ("a", format!("{base}/a")),
            ("b", format!("{base}/b")),
            ("c", format!("{base}/c")),
        ],
    );
    let runner = new_runner(cx);
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.select_folder(folder, &saved, cx);
            r.move_row(2, true, cx); // a c b
            r.move_row(0, true, cx); // 到头：不动
            r.toggle_row(0, cx); // 跳过 a
        })
    });
    // 运行前请求被改了 URL、又新增了一条：用最新草稿，新请求追加在末尾
    saved[1].draft.url = format!("{base}/b2");
    let mut d = SavedRequest::new(
        "d",
        RequestDraft {
            url: format!("{base}/d"),
            ..Default::default()
        },
    );
    d.folder = Some(folder);
    saved.push(d);
    cx.update(|_, cx| runner.update(cx, |r, cx| r.start(&saved, cx)));
    wait_runner_done(&runner, cx);
    assert_eq!(*seen.lock().unwrap(), ["/c", "/b2", "/d"]);
    cx.read(|app| {
        let names: Vec<_> = runner
            .read(app)
            .rows
            .iter()
            .map(|r| (r.item.name.clone(), r.enabled))
            .collect();
        assert_eq!(
            names,
            [
                ("a".to_string(), false),
                ("c".to_string(), true),
                ("b".to_string(), true),
                ("d".to_string(), true)
            ]
        );
    });
}

#[gpui_kit::test]
fn runner_keep_variables_option(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let (base, _) = recording_json_server(r#"{"token":"t1"}"#);
    let (folder, mut saved) = runner_fixture(cx, &[("login", format!("{base}/login"))]);
    saved[0].draft.post_ops.push(PostOp {
        enabled: true,
        kind: PostOpKind::Extract {
            scope: VarScope::Global,
            key: "token".into(),
            source: ResponseSource::JsonPath {
                path: "$.token".into(),
            },
        },
    });
    let runner = new_runner(cx);
    let token = |cx: &mut VisualTestContext| {
        cx.read(|app| {
            variables::variables(app)
                .globals
                .iter()
                .find(|v| v.key == "token")
                .map(|v| v.value.clone())
        })
    };
    // 默认不写回
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.select_folder(folder, &saved, cx);
            r.start(&saved, cx);
        })
    });
    wait_runner_done(&runner, cx);
    assert_eq!(token(cx), None);
    // 勾选后合并回全局；运行期间用户新增的变量保留
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.keep_variables = true;
            r.start(&saved, cx);
        });
        variables::update(cx, |s| s.globals.push(Variable::new("mine", "1")));
    });
    wait_runner_done(&runner, cx);
    assert_eq!(token(cx).as_deref(), Some("t1"));
    assert!(cx.read(|app| {
        variables::variables(app)
            .globals
            .iter()
            .any(|v| v.key == "mine")
    }));
}

#[gpui_kit::test]
fn runner_stop_cancels(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let (folder, mut saved) = runner_fixture(cx, &[("hang", hanging_server())]);
    saved[0].draft.post_ops.push(PostOp {
        enabled: true,
        kind: PostOpKind::Extract {
            scope: VarScope::Global,
            key: "never".into(),
            source: ResponseSource::Status,
        },
    });
    let runner = new_runner(cx);
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.keep_variables = true;
            r.select_folder(folder, &saved, cx);
            r.start(&saved, cx);
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| runner.update(cx, |r, cx| r.stop(cx)));
    cx.read(|app| {
        let r = runner.read(app);
        assert!(!r.is_running());
        assert!(r.summary.as_ref().is_some_and(|s| s.cancelled));
    });
    cx.run_until_parked();
    assert!(cx.read(|app| variables::variables(app).globals.is_empty()));
}

#[gpui_kit::test]
fn runner_data_file_sets_iterations_and_reports_errors(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let runner = new_runner(cx);
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("rows.csv");
    std::fs::write(&good, "id\n1\n2\n3\n").unwrap();
    let good2 = dir.path().join("rows2.csv");
    std::fs::write(&good2, "id\n10\n20\n").unwrap();
    let bad = dir.path().join("rows.json");
    std::fs::write(&bad, "{\"not\":\"array\"}").unwrap();

    // 1. Background load populates rows asynchronously.
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.iterations = 7;
            r.load_data_file(&good, cx);
            assert!(r.data_loading);
        })
    });
    wait_until(cx, |cx| cx.read(|app| !runner.read(app).data_loading));
    cx.read(|app| {
        let r = runner.read(app);
        assert_eq!(r.planned_iterations(), 3);
        assert!(r.data_error.is_none());
    });

    // 2. Failing load preserves previous data and records error.
    cx.update(|_, cx| runner.update(cx, |r, cx| r.load_data_file(&bad, cx)));
    wait_until(cx, |cx| cx.read(|app| !runner.read(app).data_loading));
    cx.read(|app| {
        let r = runner.read(app);
        assert!(r.data_error.is_some());
        assert_eq!(r.data.as_ref().unwrap().rows.len(), 3);
    });

    // 3. Stale read cancellation: kicking off `good` then immediately superseding with `good2`
    //    must end on `good2` (2 rows), and superseding with `clear_data` must stay cleared.
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.load_data_file(&good, cx);
            r.load_data_file(&good2, cx);
        })
    });
    wait_until(cx, |cx| cx.read(|app| !runner.read(app).data_loading));
    cx.read(|app| {
        let r = runner.read(app);
        assert_eq!(r.planned_iterations(), 2);
        assert_eq!(r.data.as_ref().unwrap().path, good2);
    });

    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.load_data_file(&good, cx);
            r.clear_data(cx);
            assert!(!r.data_loading);
            assert_eq!(r.planned_iterations(), 7);
        })
    });
    cx.run_until_parked();
    cx.read(|app| {
        let r = runner.read(app);
        assert!(r.data.is_none());
        assert_eq!(r.planned_iterations(), 7);
    });
}

#[gpui_kit::test]
fn runner_sheet_renders_idle_and_results(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let sheet =
        cx.update(|window, cx| cx.new(|cx| crate::ui::runner_sheet::RunnerSheet::new(window, cx)));
    let draw = |cx: &mut VisualTestContext| {
        let sheet = sheet.clone();
        cx.draw(point(px(0.), px(0.)), size(px(620.), px(800.)), |_, _| {
            sheet.into_any_element()
        });
    };
    // 空状态：没有文件夹
    draw(cx);
    let (base, _) = recording_json_server("{}");
    let (folder, mut saved) = runner_fixture(
        cx,
        &[("one", format!("{base}/1")), ("two", format!("{base}/2"))],
    );
    saved[1].draft.post_ops.push(PostOp {
        enabled: true,
        kind: PostOpKind::Assert {
            subject: ResponseSource::Status,
            op: AssertOp::Equals,
            expected: "201".into(),
        },
    });
    let runner = cx.read(|app| sheet.read(app).state.clone());
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.select_folder(folder, &saved, cx);
            r.start(&saved, cx);
        })
    });
    // 运行中也能画
    draw(cx);
    wait_runner_done(&runner, cx);
    draw(cx);
    cx.read(|app| {
        let r = runner.read(app);
        assert_eq!(r.results().len(), 2);
        assert_eq!(r.summary.as_ref().unwrap().failed(), 1);
        let json = sheet
            .read(app)
            .report_text(crate::ui::runner_sheet::ReportFormat::Json, app)
            .unwrap();
        assert!(json.contains("\"total\": 2"), "{json}");
        let xml = sheet
            .read(app)
            .report_text(crate::ui::runner_sheet::ReportFormat::Junit, app)
            .unwrap();
        assert!(xml.contains("<testsuites name=\"Run\""), "{xml}");
    });
}

/// 文件夹右键「运行文件夹…」：抽屉打开并选中该文件夹，列表来自工作区里最新保存的请求。
#[gpui_kit::test]
fn folder_menu_opens_runner_with_folder(cx: &mut TestAppContext) {
    init_globals(cx);
    let folder = Folder::new("Run", None);
    let id = folder.id;
    let mut req = SavedRequest::new(
        "ping",
        RequestDraft {
            url: "http://127.0.0.1:9/ping".into(),
            ..Default::default()
        },
    );
    req.folder = Some(id);
    cx.update(|cx| {
        collections::install(
            cx,
            Some(getcat_core::folders::Collections {
                folders: vec![folder],
            }),
            false,
        );
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let loaded = getcat_core::store::Loaded {
            requests: vec![req],
            ..Default::default()
        };
        let ws = cx.new(|cx| Workspace::restore(loaded, window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot.borrow_mut().take().unwrap();
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_runner(Some(id), window, cx)));
    cx.run_until_parked();
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.open_tool(), Some(ToolSection::Runner));
        let runner = ws.runner_sheet.as_ref().unwrap().read(app).state.read(app);
        assert_eq!(runner.folder, Some(id));
        assert_eq!(runner.rows.len(), 1);
        assert_eq!(runner.rows[0].item.name, "ping");
    });
}

/// 回 `Set-Cookie: sid=<value>` 的服务（一直应答）。
fn set_cookie_server(value: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nSet-Cookie: sid={value}; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://{addr}")
}

/// 运行中收到的 cookie 落在开始运行时那个环境的罐里（中途切环境不影响），并且会落盘。
#[gpui_kit::test]
fn runner_cookies_stay_in_the_starting_environment_and_persist(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let base = set_cookie_server("abc");
    let (folder, saved) = runner_fixture(cx, &[("login", format!("{base}/login"))]);
    let dev = Environment {
        id: Ulid::generate(),
        name: "dev".into(),
        variables: vec![],
        color: None,
        protected: false,
        parent_id: None,
    };
    let prod = Environment {
        id: Ulid::generate(),
        name: "prod".into(),
        variables: vec![],
        color: None,
        protected: false,
        parent_id: None,
    };
    let (dev_id, prod_id) = (dev.id, prod.id);
    cx.update(|_, cx| {
        variables::install(
            cx,
            Some(getcat_core::model::VariableSets {
                environments: vec![dev, prod],
                active_environment: Some(dev_id),
                ..Default::default()
            }),
            true,
        );
        crate::state::cookies::load(cx, None, true);
    });
    let runner = new_runner(cx);
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.select_folder(folder, &saved, cx);
            r.start(&saved, cx);
        });
        // 运行刚开始就切到 prod
        variables::set_active_environment(cx, Some(prod_id));
    });
    wait_runner_done(&runner, cx);
    cx.run_until_parked();
    let (in_dev, in_prod) = cx.read(|app| {
        let jar = crate::state::cookies::jar(app).unwrap();
        (
            jar.list(&dev_id.to_string()),
            jar.list(&prod_id.to_string()),
        )
    });
    assert_eq!(in_dev.len(), 1, "{in_dev:?}");
    assert_eq!(in_dev[0].value, "abc");
    assert!(in_prod.is_empty(), "{in_prod:?}");
    assert!(store.flush());
    let file = std::fs::read_to_string(store.layout().cookies_path()).unwrap();
    assert!(file.contains("\"abc\""), "{file}");
}

/// 运行中取到 / 刷新的 OAuth 令牌在运行结束时落盘（运行器的请求不经过单请求的完成回调）。
#[gpui_kit::test]
fn runner_persists_oauth_tokens_obtained_during_the_run(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let (base, _) = recording_json_server("{}");
    let (folder, saved) = runner_fixture(cx, &[("x", format!("{base}/x"))]);
    cx.update(|_, cx| crate::state::oauth::load(cx, None, true));
    let runner = new_runner(cx);
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.select_folder(folder, &saved, cx);
            r.start(&saved, cx);
        });
        // 模拟运行中某个请求刷新了令牌（tokio 线程直接写共享缓存）
        crate::state::oauth::tokens(cx).unwrap().put(
            "fp",
            getcat_core::auth::oauth2::StoredToken {
                access_token: "fresh-token".into(),
                refresh_token: None,
                id_token: None,
                expires_at_ms: None,
                token_type: "Bearer".into(),
                scope: String::new(),
            },
        );
    });
    wait_runner_done(&runner, cx);
    cx.run_until_parked();
    assert!(store.flush());
    let file = std::fs::read_to_string(store.layout().oauth_tokens_path()).unwrap_or_default();
    assert!(file.contains("fresh-token"), "{file}");
}

/// 「获取 Schema」用当前请求的地址发 introspection，结果装进补全提供者共享的槽。
#[gpui_kit::test]
fn fetch_schema_populates_completions(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    let url = fake_json_server(
        r#"{"data":{"__schema":{"queryType":{"name":"Query"},"types":[
            {"kind":"OBJECT","name":"Query","fields":[
                {"name":"users","args":[],"type":{"kind":"LIST","ofType":{"kind":"OBJECT","name":"User"}}}
            ]},
            {"kind":"OBJECT","name":"User","fields":[{"name":"id","args":[],"type":{"kind":"SCALAR","name":"ID"}}]}
        ]}}}"#,
    );
    change_url(&tab, &url, cx);
    cx.update(|_, cx| tab.update(cx, |t, cx| t.fetch_graphql_schema(cx)));
    assert!(matches!(
        cx.read(|app| tab.read(app).gql_schema.clone()),
        crate::state::graphql::SchemaStatus::Loading
    ));
    wait_until(cx, |cx| {
        cx.read(|app| {
            !matches!(
                tab.read(app).gql_schema,
                crate::state::graphql::SchemaStatus::Loading
            )
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            matches!(
                t.gql_schema,
                crate::state::graphql::SchemaStatus::Ready { types: 2 }
            ),
            "{:?}",
            t.gql_schema
        );
        let schema = t.graphql_schema().unwrap();
        let rope = gpui_kit::component::input::Rope::from("{ users { i");
        let items = crate::state::graphql::completion_items(&schema, &rope, rope.len());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "id");
        // 获取 Schema 不改动请求本身
        assert_eq!(t.body_mode, crate::state::request_tab::BodyMode::None);
    });
}

#[gpui_kit::test]
fn fetch_schema_reports_errors(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    change_url(
        &tab,
        &fake_json_server(r#"{"errors":[{"message":"introspection disabled"}]}"#),
        cx,
    );
    cx.update(|_, cx| tab.update(cx, |t, cx| t.fetch_graphql_schema(cx)));
    wait_until(cx, |cx| {
        cx.read(|app| {
            !matches!(
                tab.read(app).gql_schema,
                crate::state::graphql::SchemaStatus::Loading
            )
        })
    });
    let status = cx.read(|app| tab.read(app).gql_schema.clone());
    let crate::state::graphql::SchemaStatus::Failed(e) = status else {
        panic!("{status:?}")
    };
    assert!(e.contains("introspection disabled"), "{e}");
}

/// 同步 WebSocket 回显服务器（只接一个连接）；连接结束（收到 Close 或断开）时往 `closed` 发信号。
fn ws_echo_server() -> (String, std::sync::mpsc::Receiver<()>) {
    use tokio_tungstenite::tungstenite;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let Ok(mut ws) = tungstenite::accept(stream) else {
            return;
        };
        loop {
            match ws.read() {
                Ok(msg @ (tungstenite::Message::Text(_) | tungstenite::Message::Binary(_))) => {
                    if ws.send(msg).is_err() {
                        break;
                    }
                }
                Ok(tungstenite::Message::Close(_)) => {
                    let _ = ws.flush();
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(());
    });
    (format!("ws://{addr}/live"), rx)
}

fn ws_connect_tab(
    cx: &mut VisualTestContext,
) -> (Entity<RequestTab>, std::sync::mpsc::Receiver<()>) {
    let tab = new_tab(cx);
    let (url, closed) = ws_echo_server();
    set_kind(&tab, RequestKind::WebSocket, cx);
    change_url(&tab, &url, cx);
    assert!(cx.read(|app| tab.read(app).is_websocket(app)));
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| {
            matches!(
                tab.read(app).ws.phase,
                crate::state::websocket::WsPhase::Open { .. }
            )
        })
    });
    (tab, closed)
}

fn set_kind(tab: &Entity<RequestTab>, kind: RequestKind, cx: &mut VisualTestContext) {
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_kind(kind, window, cx)));
}

#[gpui_kit::test]
fn legacy_ws_draft_loads_as_websocket_and_saves_kind(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let draft = RequestDraft {
        url: "wss://h/x".into(),
        ..Default::default()
    };
    cx.update(|window, cx| tab.update(cx, |t, cx| t.load_draft(&draft, window, cx)));
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.kind, RequestKind::WebSocket);
        assert!(t.is_websocket(app));
        assert_eq!(t.draft(app).kind, RequestKind::WebSocket);
    });
}

#[gpui_kit::test]
fn switching_kind_keeps_body_and_marks_dirty(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let draft = RequestDraft {
        method: Method::Post,
        url: "https://h/orders".into(),
        body: BodyKind::Raw {
            format: RawFormat::Json,
            text: "{\"sku\":1}".into(),
        },
        ..Default::default()
    };
    cx.update(|window, cx| tab.update(cx, |t, cx| t.load_draft(&draft, window, cx)));
    set_kind(&tab, RequestKind::WebSocket, cx);
    cx.read(|app| assert!(tab.read(app).dirty));
    set_kind(&tab, RequestKind::Http, cx);
    cx.read(|app| {
        let d = tab.read(app).draft(app);
        assert_eq!(d.kind, RequestKind::Http);
        assert_eq!(d.method, Method::Post);
        assert_eq!(d.body, draft.body);
    });
}

#[gpui_kit::test]
fn switching_kind_while_ws_connected_disconnects(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let (tab, closed) = ws_connect_tab(cx);
    set_kind(&tab, RequestKind::Http, cx);
    cx.read(|app| assert!(!tab.read(app).ws.is_active()));
    wait_until(cx, |cx| {
        cx.run_until_parked();
        closed.try_recv().is_ok()
    });
    cx.read(|app| assert!(tab.read(app).ws.messages.is_empty()));
}

#[gpui_kit::test]
fn primary_action_dispatches_by_kind(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    // An HTTP tab with a ws:// URL must not open a WebSocket: the URL is invalid for HTTP.
    let tab = new_tab(cx);
    change_url(&tab, "ws://127.0.0.1:1/live", cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    cx.read(|app| {
        let t = tab.read(app);
        assert!(!t.ws.is_active());
        assert!(t.prepare_error.is_some());
    });
    // The same URL on a WebSocket tab connects.
    set_kind(&tab, RequestKind::WebSocket, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    cx.read(|app| assert!(tab.read(app).ws.is_active()));
}

#[gpui_kit::test]
fn url_kind_hint_and_dismiss(cx: &mut TestAppContext) {
    use crate::state::request_tab::UrlKindHint;
    let cx = init(cx);
    let tab = new_tab(cx);
    change_url(&tab, "wss://h", cx);
    cx.read(|app| {
        assert_eq!(
            tab.read(app).url_kind_hint(app),
            Some(UrlKindHint::WsUrlInHttp)
        )
    });
    cx.update(|_, cx| tab.update(cx, |t, cx| t.dismiss_url_hint(cx)));
    cx.read(|app| assert_eq!(tab.read(app).url_kind_hint(app), None));
    change_url(&tab, "wss://h/other", cx);
    cx.read(|app| {
        assert_eq!(
            tab.read(app).url_kind_hint(app),
            Some(UrlKindHint::WsUrlInHttp)
        )
    });

    set_kind(&tab, RequestKind::WebSocket, cx);
    cx.read(|app| assert_eq!(tab.read(app).url_kind_hint(app), None));
    change_url(&tab, "https://h", cx);
    cx.read(|app| {
        assert_eq!(
            tab.read(app).url_kind_hint(app),
            Some(UrlKindHint::HttpUrlInWs)
        )
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.fix_ws_scheme(window, cx)));
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.url.read(app).value().to_string(), "wss://h");
        assert_eq!(t.url_kind_hint(app), None);
    });
    // MCP never hints.
    set_kind(&tab, RequestKind::Mcp, cx);
    change_url(&tab, "wss://h", cx);
    cx.read(|app| assert_eq!(tab.read(app).url_kind_hint(app), None));
}

#[gpui_kit::test]
fn sse_preset_sets_get_and_accept_once(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    set_kind(&tab, RequestKind::Mcp, cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_method(Method::Post, cx);
            t.apply_sse_preset(window, cx);
            t.apply_sse_preset(window, cx);
        })
    });
    cx.read(|app| {
        let d = tab.read(app).draft(app);
        assert_eq!(d.kind, RequestKind::Http);
        assert_eq!(d.method, Method::Get);
        let accepts: Vec<_> = d
            .headers
            .iter()
            .filter(|h| h.enabled && h.key.eq_ignore_ascii_case("accept"))
            .collect();
        assert_eq!(accepts.len(), 1);
        assert_eq!(accepts[0].value, "text/event-stream");
    });
}

#[gpui_kit::test]
fn get_cat_preset_configures_http_get_and_query_params(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    set_kind(&tab, RequestKind::Mcp, cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_method(Method::Post, cx);
            t.apply_get_cat_preset(window, cx);
        })
    });
    cx.read(|app| {
        let d = tab.read(app).draft(app);
        assert_eq!(d.kind, RequestKind::Http);
        assert_eq!(d.method, Method::Get);
        assert_eq!(d.url, "https://getcat.io/cat");
        let kv: Vec<(&str, &str)> = d
            .params
            .iter()
            .filter(|p| p.enabled)
            .map(|p| (p.key.as_str(), p.value.as_str()))
            .collect();
        assert_eq!(
            kv,
            vec![("breed", "auto"), ("treat", "fish"), ("format", "ascii")]
        );
    });
}

#[gpui_kit::test]
fn kind_menu_actions_update_tab(cx: &mut TestAppContext) {
    use crate::ui::kind_menu::KindPick;
    let cx = init(cx);
    let tab = new_tab(cx);
    let pick = |p: KindPick, cx: &mut VisualTestContext| {
        cx.update(|window, cx| tab.update(cx, |t, cx| t.apply_kind_pick(p, window, cx)))
    };
    pick(KindPick::Mcp, cx);
    cx.read(|app| assert_eq!(tab.read(app).kind, RequestKind::Mcp));
    pick(KindPick::Method(Method::Put), cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.kind, RequestKind::Http);
        assert_eq!(t.method, Method::Put);
    });
    pick(KindPick::WebSocket, cx);
    cx.read(|app| assert!(tab.read(app).is_websocket(app)));
    pick(KindPick::Sse, cx);
    cx.read(|app| {
        let d = tab.read(app).draft(app);
        assert_eq!((d.kind, d.method), (RequestKind::Http, Method::Get));
        assert!(
            d.headers
                .iter()
                .any(|h| h.key == "Accept" && h.value == "text/event-stream")
        );
    });
    pick(KindPick::Diagnostics, cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.is_diagnostics());
        assert_eq!(t.badge(app), getcat_core::model::RequestBadge::Diagnostics);
    });
    pick(KindPick::GraphQl, cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.kind, RequestKind::Http);
        assert_eq!(t.method, Method::Post);
    });
    pick(KindPick::Grpc, cx);
    cx.read(|app| assert_eq!(tab.read(app).kind, RequestKind::Grpc));
    pick(KindPick::SocketIo, cx);
    cx.read(|app| assert_eq!(tab.read(app).kind, RequestKind::SocketIo));
    pick(KindPick::Mqtt, cx);
    cx.read(|app| assert_eq!(tab.read(app).kind, RequestKind::Mqtt));
    pick(KindPick::WebRtc, cx);
    cx.read(|app| assert_eq!(tab.read(app).kind, RequestKind::WebRtc));
    pick(KindPick::StunTurn, cx);
    cx.read(|app| assert_eq!(tab.read(app).kind, RequestKind::StunTurn));
    pick(KindPick::GetCat, cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.kind, RequestKind::Http);
        assert_eq!(t.method, Method::Get);
    });
    // The URL bar with the kind button draws for every kind.
    for kind in [
        RequestKind::Http,
        RequestKind::WebSocket,
        RequestKind::Mcp,
        RequestKind::Diagnostics,
        RequestKind::Grpc,
        RequestKind::SocketIo,
        RequestKind::Mqtt,
        RequestKind::WebRtc,
        RequestKind::StunTurn,
    ] {
        set_kind(&tab, kind, cx);
        draw_tab(&tab, cx);
    }
}

#[gpui_kit::test]
fn kind_menu_panel_renders_across_themes_and_viewports(cx: &mut TestAppContext) {
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::{Context, Render, WeakEntity, Window};

    struct PanelHost {
        tab: WeakEntity<RequestTab>,
        current: (RequestKind, Method),
        viewport_width: f32,
    }

    impl Render for PanelHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            crate::ui::kind_menu::render_panel_for_test(
                self.tab.clone(),
                self.current,
                self.viewport_width,
                cx,
            )
        }
    }

    let cx = init(cx);
    let tab = new_tab(cx);
    let prev_dark = cx.read(|app| Theme::global(app).is_dark());
    let prev_mode = if prev_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };

    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        cx.update(|_, cx| Theme::change(mode, None, cx));
        for (w, h) in [(800., 520.), (1280., 820.)] {
            for current in [
                (RequestKind::Http, Method::Post),
                (RequestKind::WebSocket, Method::Get),
            ] {
                let host = cx.new(|_| PanelHost {
                    tab: tab.downgrade(),
                    current,
                    viewport_width: w,
                });
                cx.draw(point(px(0.), px(0.)), size(px(w), px(h)), |_, _| {
                    host.into_any_element()
                });
            }
        }
    }

    cx.update(|_, cx| Theme::change(prev_mode, None, cx));
}

#[gpui_kit::test]
fn ws_tab_connects_sends_and_receives(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let (tab, _closed) = ws_connect_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value("hello", window, cx));
            t.ws_send(window, cx);
        })
    });
    wait_until(cx, |cx| cx.read(|app| tab.read(app).ws.messages.len() == 2));
    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            t.ws_composer
                .as_ref()
                .unwrap()
                .read(app)
                .text()
                .to_string()
                .is_empty(),
            "composer should clear immediately after sending"
        );
        let msgs = &t.ws.messages;
        assert_eq!(msgs[0].dir, getcat_core::ws::WsDir::Sent);
        assert_eq!(msgs[1].dir, getcat_core::ws::WsDir::Received);
        assert_eq!(msgs[1].data.as_ref(), b"hello");
    });
    // 连接中再点「发送」（⌘⏎）发的是消息，不会重复连接，发完同样清空输入框
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value("world", window, cx));
            t.send(window, cx);
        })
    });
    wait_until(cx, |cx| cx.read(|app| tab.read(app).ws.messages.len() == 4));
    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            t.ws_composer
                .as_ref()
                .unwrap()
                .read(app)
                .text()
                .to_string()
                .is_empty()
        );
        assert_eq!(t.ws.messages[3].data.as_ref(), b"world");
    });
    // 主动断开：收到服务器的关闭回应后进入 Closed
    cx.update(|_, cx| tab.update(cx, |t, cx| t.ws_toggle(cx)));
    wait_until(cx, |cx| {
        cx.read(|app| {
            matches!(
                tab.read(app).ws.phase,
                crate::state::websocket::WsPhase::Closed { .. }
            )
        })
    });
}

#[gpui_kit::test]
fn ws_templates_round_trip_in_draft(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    change_url(&tab, "wss://example.com/socket", cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value("{\"op\":\"ping\"}", window, cx));
            t.ws_save_template(cx);
        })
    });
    let draft = cx.read(|app| tab.read(app).draft(app));
    assert_eq!(draft.ws_messages.len(), 1);
    assert_eq!(draft.ws_messages[0].text, "{\"op\":\"ping\"}");
    assert!(!draft.ws_messages[0].name.is_empty());

    let other = new_tab(cx);
    cx.update(|window, cx| other.update(cx, |t, cx| t.load_draft(&draft, window, cx)));
    cx.update(|window, cx| {
        other.update(cx, |t, cx| t.ws_apply_template(0, window, cx));
    });
    cx.read(|app| {
        let t = other.read(app);
        assert_eq!(t.draft(app).ws_messages, draft.ws_messages);
        assert_eq!(
            t.ws_composer.as_ref().unwrap().read(app).text().to_string(),
            "{\"op\":\"ping\"}"
        );
    });
    cx.update(|_, cx| other.update(cx, |t, cx| t.ws_delete_template(0, cx)));
    cx.read(|app| {
        let t = other.read(app);
        assert!(t.draft(app).ws_messages.is_empty());
        assert!(t.dirty);
    });
}

#[gpui_kit::test]
fn ws_disconnect_on_url_change_and_close(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    // 改 URL：连接关闭，状态回到未连接
    let (tab, closed) = ws_connect_tab(cx);
    change_url(&tab, "ws://127.0.0.1:1/other", cx);
    wait_until(cx, |cx| {
        cx.run_until_parked();
        closed.try_recv().is_ok()
    });
    cx.read(|app| {
        assert!(matches!(
            tab.read(app).ws.phase,
            crate::state::websocket::WsPhase::Idle
        ))
    });
    // 关 Tab（实体被释放）：后台任务随之结束，服务器看到连接关闭
    let (tab, closed) = ws_connect_tab(cx);
    drop(tab);
    // update 结束时 flush effects，释放最后一个强引用
    wait_until(cx, |cx| {
        cx.update(|_, _| {});
        closed.try_recv().is_ok()
    });
}

#[gpui_kit::test]
fn ws_tab_draws_composer_templates_and_timeline(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let (tab, _closed) = ws_connect_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.request_section = RequestSection::Body;
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value("ping", window, cx));
            t.ws_save_template(cx);
            t.ws_send(window, cx);
        })
    });
    wait_until(cx, |cx| cx.read(|app| tab.read(app).ws.messages.len() == 2));
    cx.update(|_, cx| tab.update(cx, |t, cx| t.ws_select(1, cx)));
    cx.update(|window, cx| window.blur(cx));
    let element = tab.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
    cx.read(|app| assert_eq!(tab.read(app).ws.selected, Some(1)));
}

fn ws_msg(
    dir: getcat_core::ws::WsDir,
    text: Option<&str>,
    len: usize,
) -> getcat_core::ws::WsMessage<bytes::Bytes> {
    use getcat_core::ws::{WsKind, WsMessage};
    match text {
        Some(t) => WsMessage {
            dir,
            kind: WsKind::Text,
            data: bytes::Bytes::copy_from_slice(t.as_bytes()),
            at_ms: 0,
        },
        None => WsMessage {
            dir,
            kind: WsKind::Binary,
            data: vec![0; len].into(),
            at_ms: 0,
        },
    }
}

#[test]
fn ws_visible_messages_filters_by_direction_and_text() {
    use crate::state::websocket::{WsConn, WsDirFilter};
    use getcat_core::ws::WsDir;
    let mut conn = WsConn::default();
    conn.messages = vec![
        ws_msg(WsDir::Sent, Some("subscribe"), 0),
        ws_msg(WsDir::Received, Some("ACK"), 0),
        ws_msg(WsDir::Received, None, 4),
    ];
    assert_eq!(conn.visible_messages(WsDirFilter::All, ""), vec![0, 1, 2]);
    assert_eq!(conn.visible_messages(WsDirFilter::Received, ""), vec![1, 2]);
    assert_eq!(conn.visible_messages(WsDirFilter::Sent, ""), vec![0]);
    assert_eq!(conn.visible_messages(WsDirFilter::All, "ack"), vec![1]);
    assert_eq!(
        conn.visible_messages(WsDirFilter::Sent, "ack"),
        Vec::<usize>::new()
    );
}

#[test]
fn ws_stats_count_bytes_per_direction() {
    use crate::state::websocket::{WsConn, WsStats};
    use getcat_core::ws::WsDir;
    let mut conn = WsConn::default();
    conn.messages = vec![
        ws_msg(WsDir::Sent, Some("abc"), 0),
        ws_msg(WsDir::Received, Some("hello"), 0),
        ws_msg(WsDir::Received, None, 10),
    ];
    assert_eq!(
        conn.stats(),
        WsStats {
            sent: 1,
            sent_bytes: 3,
            received: 2,
            received_bytes: 15,
        }
    );
}

#[gpui_kit::test]
fn ws_session_layout_draws_idle_and_filtered(cx: &mut TestAppContext) {
    use crate::state::websocket::WsDirFilter;
    let cx = init(cx);
    let tab = new_tab(cx);
    set_kind(&tab, RequestKind::WebSocket, cx);
    // Idle and empty: the empty state draws.
    draw_tab(&tab, cx);
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.ws.messages = vec![ws_msg(getcat_core::ws::WsDir::Received, Some("hi"), 0)];
            t.set_ws_dir_filter(WsDirFilter::Sent, cx);
        })
    });
    draw_tab(&tab, cx);
    cx.read(|app| assert_eq!(tab.read(app).ws.dir_filter, WsDirFilter::Sent));
}

/// 极简 MCP 服务器（无状态版）：按 JSON-RPC method 应答，支持 keep-alive 的多次请求。
/// `tools/call` 回显 `arguments` 的 JSON 文本；`fail` 工具回 JSON-RPC 错误。
fn mcp_fake_server() -> String {
    mcp_fake_server_logged().0
}

/// Same server; also records each request's lower-cased head (request line + headers).
fn mcp_fake_server_logged() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    fn handle(body: &serde_json::Value) -> (u16, serde_json::Value) {
        let id = body["id"].clone();
        let ok = |result: serde_json::Value| {
            (
                200,
                serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}),
            )
        };
        match body["method"].as_str().unwrap_or("") {
            "tools/list" => ok(serde_json::json!({"tools": [
                {"name": "add", "description": "Add numbers", "inputSchema": {
                    "type": "object",
                    "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}, "note": {"type": "string"}},
                    "required": ["a", "b"]
                }},
                {"name": "fail", "inputSchema": {"type": "object"}}
            ]})),
            "tools/call" if body["params"]["name"] == "fail" => (
                200,
                serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "boom"}}),
            ),
            "tools/call" => ok(serde_json::json!({"content": [
                {"type": "text", "text": body["params"]["arguments"].to_string()}
            ]})),
            "resources/list" => {
                ok(serde_json::json!({"resources": [{"uri": "mem://a", "name": "a"}]}))
            }
            "resources/read" => {
                ok(serde_json::json!({"contents": [{"uri": "mem://a", "text": "A"}]}))
            }
            _ => (
                404,
                serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "not found"}}),
            ),
        }
    }
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let server_log = log.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let log = server_log.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    // 读到一个完整请求（头 + Content-Length 正文）
                    let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                    log.lock().unwrap().push(head.clone());
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + 4 + len {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let body: serde_json::Value =
                        serde_json::from_slice(&buf[head_end + 4..head_end + 4 + len])
                            .unwrap_or_default();
                    buf.drain(..head_end + 4 + len);
                    let (status, reply) = handle(&body);
                    let text = reply.to_string();
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}",
                        text.len()
                    );
                    if stream.write_all(resp.as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (format!("http://{addr}/mcp"), log)
}

fn mcp_target(url: &str) -> getcat_core::mcp::McpTarget {
    getcat_core::mcp::McpTarget::StreamableHttp {
        url: url.to_string(),
        headers: vec![],
        version: getcat_core::mcp::McpVersion::Stateless2026,
    }
}

fn mcp_connected_sheet(cx: &mut VisualTestContext) -> Entity<crate::state::mcp::McpSession> {
    use crate::state::mcp::{McpPhase, McpSession};
    let url = mcp_fake_server();
    let sheet = cx.update(|window, cx| cx.new(|cx| McpSession::new(window, cx)));
    cx.update(|_, cx| sheet.update(cx, |s, cx| s.connect(mcp_target(&url), cx)));
    wait_until(cx, |cx| {
        cx.read(|app| !matches!(sheet.read(app).phase, McpPhase::Connecting))
    });
    sheet
}

#[gpui_kit::test]
fn mcp_sheet_connects_and_lists_tools(cx: &mut TestAppContext) {
    use crate::state::mcp::{ListSlot, McpPhase, McpTab};
    cx.executor().allow_parking();
    let cx = init(cx);
    let sheet = mcp_connected_sheet(cx);
    cx.read(|app| {
        let s = sheet.read(app);
        assert!(
            matches!(s.phase, McpPhase::Connected { .. }),
            "{:?}",
            s.phase
        );
        let ListSlot::Ready(tools) = &s.tools else {
            panic!("{:?}", s.tools)
        };
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].name, "add");
        assert!(matches!(&s.resources, ListSlot::Ready(r) if r.len() == 1));
        // 服务器不支持 prompts：只有这一页报错，不影响连接
        assert!(matches!(&s.prompts, ListSlot::Failed(_)));
        assert_eq!(s.tab, McpTab::Tools);
    });
    // 资源页：选中后读取
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.select_tab(McpTab::Resources, cx);
            s.select(0, window, cx);
            s.invoke(cx);
        })
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            matches!(
                sheet.read(app).call,
                crate::state::mcp::CallState::Done { .. }
            )
        })
    });
    cx.update(|window, cx| window.blur(cx));
    let element = sheet.clone();
    cx.draw(point(px(0.), px(0.)), size(px(640.), px(900.)), |_, _| {
        element.into_any_element()
    });
}

#[gpui_kit::test]
fn mcp_tool_form_calls_with_arguments(cx: &mut TestAppContext) {
    use crate::state::mcp::CallState;
    cx.executor().allow_parking();
    let cx = init(cx);
    let sheet = mcp_connected_sheet(cx);
    cx.update(|window, cx| sheet.update(cx, |s, cx| s.select(0, window, cx)));
    cx.read(|app| {
        let names: Vec<_> = sheet
            .read(app)
            .form
            .iter()
            .map(|r| r.spec.name.clone())
            .collect();
        assert_eq!(names, ["a", "b", "note"]);
    });
    // 类型不对：不发请求，表单报错
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.form[0]
                .input
                .update(cx, |i, cx| i.set_value("x", window, cx));
            s.form[1]
                .input
                .update(cx, |i, cx| i.set_value("2", window, cx));
            s.invoke(cx);
        })
    });
    cx.read(|app| {
        let s = sheet.read(app);
        assert!(s.form_error.is_some());
        assert!(matches!(s.call, CallState::Idle));
    });
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.form[0]
                .input
                .update(cx, |i, cx| i.set_value("1", window, cx));
            s.invoke(cx);
        })
    });
    wait_until(cx, |cx| {
        cx.read(|app| !matches!(sheet.read(app).call, CallState::Running))
    });
    cx.read(|app| {
        let s = sheet.read(app);
        assert!(s.form_error.is_none());
        let CallState::Done { outcome } = &s.call else {
            panic!("{:?}", s.call)
        };
        assert_eq!(outcome.texts(), vec![r#"{"a":1,"b":2}"#.to_string()]);
        assert_eq!(outcome.request["method"], "tools/call");
        assert_eq!(outcome.response["result"], outcome.result);
        // Result tab defaults to Pretty JSON for JSON text blocks.
        let displayed = s.current_displayed_text().expect("displayed result");
        assert!(displayed.contains("\"a\": 1"));
    });
}

#[gpui_kit::test]
fn mcp_error_is_shown(cx: &mut TestAppContext) {
    use crate::state::mcp::{CallState, McpPhase, McpSession};
    cx.executor().allow_parking();
    let cx = init(cx);
    let sheet = mcp_connected_sheet(cx);
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.select(1, window, cx);
            s.invoke(cx);
        })
    });
    wait_until(cx, |cx| {
        cx.read(|app| !matches!(sheet.read(app).call, CallState::Running))
    });
    cx.read(|app| {
        let CallState::Failed {
            message,
            request,
            response,
        } = &sheet.read(app).call
        else {
            panic!()
        };
        assert!(message.contains("boom"), "{message}");
        assert!(
            request.is_some(),
            "failed call retains raw JSON-RPC request"
        );
        assert!(response.is_some(), "failed call retains raw JSON-RPC error");
    });
    // 连不上的地址：连接失败
    let other = cx.update(|window, cx| cx.new(|cx| McpSession::new(window, cx)));
    cx.update(|_, cx| {
        other.update(cx, |s, cx| {
            s.connect(mcp_target("http://127.0.0.1:1/mcp"), cx)
        })
    });
    wait_until(cx, |cx| {
        cx.read(|app| !matches!(other.read(app).phase, McpPhase::Connecting))
    });
    cx.read(|app| assert!(matches!(other.read(app).phase, McpPhase::Failed(_))));
}

#[gpui_kit::test]
fn mcp_reset_discards_late_results(cx: &mut TestAppContext) {
    use crate::state::mcp::{ListSlot, McpPhase, McpSession};
    cx.executor().allow_parking();
    let cx = init(cx);
    let url = mcp_fake_server();
    let session = cx.update(|window, cx| cx.new(|cx| McpSession::new(window, cx)));
    cx.update(|_, cx| {
        session.update(cx, |s, cx| {
            s.connect(mcp_target(&url), cx);
            s.reset(cx);
        })
    });
    for _ in 0..20 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(10));
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.read(|app| {
        let s = session.read(app);
        assert_eq!(s.phase, McpPhase::Idle);
        assert!(matches!(s.tools, ListSlot::Empty));
        assert!(!s.is_connected());
    });
}

#[gpui_kit::test]
fn mcp_visible_items_filters_by_name_and_description(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let session = mcp_connected_sheet(cx);
    cx.read(|app| assert_eq!(session.read(app).visible_items(app), vec![0, 1]));
    cx.update(|window, cx| {
        session.update(cx, |s, cx| {
            s.list_filter
                .update(cx, |i, cx| i.set_value("ADD NUM", window, cx))
        })
    });
    // "add" by name; the description "Add numbers" also matches the full phrase.
    cx.read(|app| assert_eq!(session.read(app).visible_items(app), vec![0]));
    cx.update(|window, cx| {
        session.update(cx, |s, cx| {
            s.list_filter
                .update(cx, |i, cx| i.set_value("zzz", window, cx))
        })
    });
    cx.read(|app| assert!(session.read(app).visible_items(app).is_empty()));
}

fn wait_mcp_settled(tab: &Entity<RequestTab>, cx: &mut VisualTestContext) {
    use crate::state::mcp::McpPhase;
    wait_until(cx, |cx| {
        cx.read(|app| {
            tab.read(app).mcp.as_ref().is_some_and(|mcp| {
                !matches!(mcp.read(app).phase, McpPhase::Connecting | McpPhase::Idle)
            })
        })
    });
}

#[gpui_kit::test]
fn mcp_tab_connects_with_folder_auth_and_vars(cx: &mut TestAppContext) {
    use crate::state::mcp::McpPhase;
    let (cx, _store, _dir) = init_with_store(cx);
    let (url, log) = mcp_fake_server_logged();
    cx.update(|_, app| {
        variables::update(app, |s| {
            let mut env = Environment::new("dev");
            env.variables.push(Variable::new("tok", "abc"));
            s.active_environment = Some(env.id);
            s.environments.push(env);
        });
    });
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let folder = cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "mcp", cx)))
        .unwrap();
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_folder_config(
                folder,
                FolderConfig {
                    auth: AuthConfig::Bearer {
                        token: "{{tok}}".into(),
                    },
                    ..FolderConfig::default()
                },
                cx,
            )
        })
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    set_kind(&tab, RequestKind::Mcp, cx);
    change_url(&tab, &url, cx);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "fs".into(), Some(folder), cx)
        })
    })
    .unwrap();
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_mcp_settled(&tab, cx);
    cx.read(|app| {
        let phase = tab.read(app).mcp.as_ref().unwrap().read(app).phase.clone();
        assert!(matches!(phase, McpPhase::Connected { .. }), "{phase:?}");
    });
    let heads = log.lock().unwrap().clone();
    assert!(!heads.is_empty());
    assert!(
        heads
            .iter()
            .all(|h| h.contains("authorization: bearer abc")),
        "{heads:?}"
    );
}

#[gpui_kit::test]
fn mcp_primary_connects_then_invokes(cx: &mut TestAppContext) {
    use crate::state::mcp::CallState;
    cx.executor().allow_parking();
    let cx = init(cx);
    let url = mcp_fake_server();
    let tab = new_tab(cx);
    set_kind(&tab, RequestKind::Mcp, cx);
    change_url(&tab, &url, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_mcp_settled(&tab, cx);
    // Select "add" and fill the required fields, then ⌘⏎ calls it.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let mcp = t.ensure_mcp(window, cx);
            mcp.update(cx, |s, cx| {
                s.select(0, window, cx);
                s.form[0]
                    .input
                    .update(cx, |i, cx| i.set_value("1", window, cx));
                s.form[1]
                    .input
                    .update(cx, |i, cx| i.set_value("2", window, cx));
            })
        })
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    cx.read(|app| {
        assert!(matches!(
            tab.read(app).mcp.as_ref().unwrap().read(app).call,
            CallState::Running
        ))
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            matches!(
                tab.read(app).mcp.as_ref().unwrap().read(app).call,
                CallState::Done { .. }
            )
        })
    });
    // The console draws in every state: each result view, and with the settings band open.
    draw_tab(&tab, cx);
    for view in crate::state::mcp::McpResultView::ALL {
        cx.update(|_, cx| {
            tab.update(cx, |t, cx| {
                t.mcp_settings_open = true;
                t.mcp
                    .as_ref()
                    .unwrap()
                    .update(cx, |s, cx| s.set_result_view(view, cx));
            })
        });
        draw_tab(&tab, cx);
    }
}

#[gpui_kit::test]
fn mcp_url_or_version_change_resets_session(cx: &mut TestAppContext) {
    use crate::state::mcp::McpPhase;
    cx.executor().allow_parking();
    let cx = init(cx);
    let url = mcp_fake_server();
    let tab = new_tab(cx);
    set_kind(&tab, RequestKind::Mcp, cx);
    draw_tab(&tab, cx);
    change_url(&tab, &url, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_mcp_settled(&tab, cx);
    change_url(&tab, &format!("{url}/"), cx);
    cx.read(|app| {
        assert_eq!(
            tab.read(app).mcp.as_ref().unwrap().read(app).phase,
            McpPhase::Idle
        )
    });
    change_url(&tab, &url, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_mcp_settled(&tab, cx);
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.set_mcp_version(getcat_core::mcp::McpVersion::Session2025, cx)
        })
    });
    cx.read(|app| {
        assert_eq!(
            tab.read(app).mcp.as_ref().unwrap().read(app).phase,
            McpPhase::Idle
        )
    });
    // Leaving the MCP kind ends the session too.
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    set_kind(&tab, RequestKind::Http, cx);
    cx.read(|app| {
        assert_eq!(
            tab.read(app).mcp.as_ref().unwrap().read(app).phase,
            McpPhase::Idle
        )
    });
}

#[gpui_kit::test]
fn mcp_kind_round_trips_version_in_draft(cx: &mut TestAppContext) {
    use getcat_core::mcp::McpVersion;
    let cx = init(cx);
    let tab = new_tab(cx);
    set_kind(&tab, RequestKind::Mcp, cx);
    cx.update(|_, cx| tab.update(cx, |t, cx| t.set_mcp_version(McpVersion::Session2025, cx)));
    let draft = cx.read(|app| tab.read(app).draft(app));
    assert_eq!(draft.kind, RequestKind::Mcp);
    assert_eq!(draft.mcp.version, McpVersion::Session2025);
    let other = new_tab(cx);
    cx.update(|window, cx| other.update(cx, |t, cx| t.load_draft(&draft, window, cx)));
    cx.read(|app| {
        let t = other.read(app);
        assert!(t.is_mcp());
        assert_eq!(t.mcp_settings.version, McpVersion::Session2025);
    });
}

#[gpui_kit::test]
fn mcp_transport_switching_stdio_draft_and_json_import(cx: &mut TestAppContext) {
    use getcat_core::mcp::{McpTransport, McpVersion};

    let cx = init(cx);
    let tab = new_tab(cx);
    set_kind(&tab, RequestKind::Mcp, cx);

    // Default StreamableHttp uses Auto protocol negotiation.
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.mcp_settings.transport, McpTransport::StreamableHttp);
        assert_eq!(t.mcp_settings.version, McpVersion::Auto);
    });

    // Switch to Stdio, set command/cwd/env via mcp_inputs, round-trip draft, and draw UI.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_mcp_transport(McpTransport::Stdio, window, cx);
            t.mcp_settings_open = true;
            t.ensure_mcp_inputs(window, cx);
        });
    });
    draw_tab(&tab, cx);

    // Import Claude mcp.json snippet into the tab.
    let claude_json = r#"{
        "mcpServers": {
            "fs": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"],
                "cwd": "/tmp",
                "env": {"DEBUG": "1"}
            }
        }
    }"#;
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let ed = t.mcp_inputs.as_ref().unwrap().import_json.clone();
            ed.update(cx, |e, cx| e.set_value(claude_json, window, cx));
            t.apply_mcp_json_import(window, cx);
        });
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.mcp_settings.transport, McpTransport::Stdio);
        assert_eq!(t.mcp_settings.stdio.command, "npx");
        assert_eq!(
            t.mcp_settings.stdio.args,
            vec!["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]
        );
        assert_eq!(t.mcp_settings.stdio.cwd, "/tmp");
        assert_eq!(t.mcp_settings.stdio.env.len(), 1);
    });

    let draft = cx.read(|app| tab.read(app).draft(app));
    let other = new_tab(cx);
    cx.update(|window, cx| other.update(cx, |t, cx| t.load_draft(&draft, window, cx)));
    cx.read(|app| {
        let t = other.read(app);
        assert_eq!(t.mcp_settings.transport, McpTransport::Stdio);
        assert_eq!(t.mcp_settings.stdio.command, "npx");
        assert!(
            t.mcp_inputs
                .as_ref()
                .unwrap()
                .command_line
                .read(app)
                .value()
                .contains("server-filesystem")
        );
    });
}

#[gpui_kit::test]
fn mcp_code_sheet_defaults_to_mcp_json_and_switches_back_for_http(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());

    // Switch tab to MCP with a remote URL -> CodeSheet opens on MCP JSON.
    set_kind(&tab, RequestKind::Mcp, cx);
    change_url(&tab, "https://mcp.example.com/mcp", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    cx.read(|app| {
        let sheet = ws.read(app).code_sheet.as_ref().unwrap().read(app);
        assert_eq!(sheet.target(), CodeTarget::McpConfigJson);
        assert!(sheet.text().contains("\"mcpServers\""));
        assert!(sheet.text().contains("https://mcp.example.com/mcp"));
    });

    // Switch target to Claude Code CLI.
    cx.update(|window, cx| {
        let sheet = ws.read(cx).code_sheet.as_ref().unwrap().clone();
        sheet.update(cx, |s, cx| {
            s.set_target_for_test(CodeTarget::ClaudeCli, window, cx)
        });
    });
    cx.read(|app| {
        let sheet = ws.read(app).code_sheet.as_ref().unwrap().read(app);
        assert!(sheet.text().contains("claude mcp add --transport http"));
    });

    // Switch tab back to HTTP -> CodeSheet switches back to cURL automatically.
    set_kind(&tab, RequestKind::Http, cx);
    change_url(&tab, "https://api.example.com/v1/ping", cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    cx.read(|app| {
        let sheet = ws.read(app).code_sheet.as_ref().unwrap().read(app);
        assert_eq!(sheet.target(), CodeTarget::Curl);
        assert!(sheet.text().starts_with("curl -X GET"));
    });
}

#[gpui_kit::test]
fn mcp_disconnect_resets_connected_session(cx: &mut TestAppContext) {
    use crate::state::mcp::McpPhase;
    cx.executor().allow_parking();
    let cx = init(cx);
    let url = mcp_fake_server();
    let tab = new_tab(cx);
    set_kind(&tab, RequestKind::Mcp, cx);
    change_url(&tab, &url, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_mcp_settled(&tab, cx);
    cx.read(|app| {
        assert!(tab.read(app).mcp.as_ref().unwrap().read(app).is_connected());
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.mcp_toggle(window, cx)));
    cx.read(|app| {
        assert_eq!(
            tab.read(app).mcp.as_ref().unwrap().read(app).phase,
            McpPhase::Idle
        );
    });
}

/// MCP lives in the request kind menu only: the tool rail has no MCP drawer any more.
#[test]
fn tool_rail_has_no_mcp_entry() {
    assert!(ToolSection::ALL.iter().all(|s| !s.title().contains("MCP")));
}

/// 只应答一次的 HTTP 服务器：返回给定的 Content-Type 与正文，并把收到的请求正文发回给测试
fn fake_llm_server(
    content_type: &'static str,
    body: &'static str,
) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                if buf.len() >= end + 4 + len {
                    let _ = tx.send(String::from_utf8_lossy(&buf[end + 4..end + 4 + len]).into());
                    break;
                }
            }
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
    });
    (format!("http://{addr}/v1/chat"), rx)
}

#[gpui_kit::test]
fn model_compare_runs_requests_in_parallel(cx: &mut TestAppContext) {
    use crate::ui::model_compare_sheet::{ColumnRun, ModelCompareSheet};
    use getcat_core::model::SavedRequest;
    cx.executor().allow_parking();
    let cx = init(cx);
    let (sse_url, sse_seen) = fake_llm_server(
        "text/event-stream",
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",
    );
    let (json_url, json_seen) = fake_llm_server(
        "application/json",
        r#"{"content":[{"type":"text","text":"Hello"}],"usage":{"input_tokens":5,"output_tokens":3}}"#,
    );
    let saved = |name: &str, url: String| {
        SavedRequest::new(
            name,
            RequestDraft {
                method: Method::Post,
                url,
                body: BodyKind::Raw {
                    format: RawFormat::Json,
                    text: r#"{"messages":[{"role":"user","content":"{{prompt}}"}]}"#.into(),
                },
                ..Default::default()
            },
        )
    };
    let a = saved("gpt", sse_url);
    let b = saved("claude", json_url);
    let (ida, idb) = (a.id, b.id);
    let sheet = cx.update(|window, cx| cx.new(|cx| ModelCompareSheet::new(window, cx)));
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.refresh(&[a, b], window, cx);
            s.toggle(ida, window, cx);
            s.toggle(idb, window, cx);
            s.prompt
                .update(cx, |p, cx| p.set_value("say \"hi\"\nnow", window, cx));
            s.run(cx);
        })
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            sheet
                .read(app)
                .columns
                .iter()
                .all(|c| !matches!(c.run, ColumnRun::Idle | ColumnRun::Running { .. }))
        })
    });
    // 带引号与换行的提示按 JSON 转义插入：请求体仍是合法 JSON，内容就是原提示
    for seen in [sse_seen, json_seen] {
        let body: serde_json::Value = serde_json::from_str(&seen.try_recv().unwrap()).unwrap();
        assert_eq!(body["messages"][0]["content"], "say \"hi\"\nnow");
    }
    cx.read(|app| {
        let cols = &sheet.read(app).columns;
        assert_eq!(cols.len(), 2);
        let ColumnRun::Done { metrics, status } = &cols[0].run else {
            panic!("{:?}", cols[0].run)
        };
        assert_eq!(*status, 200);
        assert_eq!(metrics.text, "Hi");
        assert!(metrics.ttft_ms.is_some());
        assert_eq!(metrics.output_tokens, Some(2));
        let ColumnRun::Done { metrics, .. } = &cols[1].run else {
            panic!("{:?}", cols[1].run)
        };
        assert_eq!(metrics.text, "Hello");
        assert_eq!(metrics.ttft_ms, None);
        assert_eq!(metrics.input_tokens, Some(5));
    });
    // 价格填上后能估成本
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            let col = &s.columns[1];
            col.price_in
                .update(cx, |i, cx| i.set_value("1000000", window, cx));
            col.price_out
                .update(cx, |i, cx| i.set_value("0", window, cx));
        })
    });
    cx.read(|app| {
        let s = sheet.read(app);
        assert_eq!(s.column_cost(1, app), Some(5.0));
    });
    cx.update(|window, cx| window.blur(cx));
    let element = sheet.clone();
    cx.draw(point(px(0.), px(0.)), size(px(900.), px(800.)), |_, _| {
        element.into_any_element()
    });
}

/// 绑定后从不 accept 也不关闭的端口：连接停在 backlog 里，请求一直挂着（可反复连）
#[allow(clippy::mem_forget)]
fn blackhole_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::mem::forget(listener);
    format!("http://{addr}/")
}

#[gpui_kit::test]
fn closing_model_compare_abandons_requests(cx: &mut TestAppContext) {
    use crate::ui::model_compare_sheet::ColumnRun;
    use getcat_core::model::SavedRequest;
    cx.executor().allow_parking();
    init_globals(cx);
    let a = SavedRequest::new(
        "a",
        RequestDraft {
            url: blackhole_server(),
            ..Default::default()
        },
    );
    let b = SavedRequest::new(
        "b",
        RequestDraft {
            url: blackhole_server(),
            ..Default::default()
        },
    );
    let ids = [a.id, b.id];
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let loaded = getcat_core::store::Loaded {
            requests: vec![a, b],
            ..Default::default()
        };
        let ws = cx.new(|cx| Workspace::restore(loaded, window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot.borrow_mut().take().unwrap();
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::ModelCompare, window, cx);
            let sheet = ws.model_compare_sheet.as_ref().unwrap().clone();
            sheet.update(cx, |s, cx| {
                for id in ids {
                    s.toggle(id, window, cx);
                }
                s.run(cx);
            });
        })
    });
    let sheet = cx.read(|app| ws.read(app).model_compare_sheet.as_ref().unwrap().clone());
    cx.read(|app| assert!(sheet.read(app).is_running()));
    // 再点一次图标 = 收起抽屉：在途请求被放弃
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::ModelCompare, window, cx)
        })
    });
    cx.run_until_parked();
    cx.read(|app| {
        let s = sheet.read(app);
        assert!(!s.is_running());
        assert!(s.columns.iter().all(|c| matches!(c.run, ColumnRun::Idle)));
    });

    // 运行中直接点另一个工具（抽屉换内容，不经过收起）：同样放弃
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::ModelCompare, window, cx);
            ws.model_compare_sheet
                .as_ref()
                .unwrap()
                .update(cx, |s, cx| s.run(cx));
        })
    });
    cx.read(|app| assert!(sheet.read(app).is_running()));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::Cookies, window, cx)
        })
    });
    cx.run_until_parked();
    cx.read(|app| assert!(!sheet.read(app).is_running()));

    // Esc 关闭抽屉（走 Sheet 的 on_close）：同样放弃
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::ModelCompare, window, cx);
            ws.model_compare_sheet
                .as_ref()
                .unwrap()
                .update(cx, |s, cx| s.run(cx));
        })
    });
    cx.run_until_parked();
    cx.read(|app| assert!(sheet.read(app).is_running()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.read(|app| assert!(!sheet.read(app).is_running()));
}

/// 一份完整的网络诊断数据：多跳时间轴、TLS 参数、主动检测结果与实际发出的请求，
/// 「基本信息」「高级信息」与展开 / 折叠的时间轴都要能画出来。
#[gpui_kit::test]
fn diagnostics_pages_and_timeline_draw(cx: &mut TestAppContext) {
    use getcat_core::http::{
        Hop, Phase, PhaseKind, ProbeOutcome, ProbeReport, Timeline, TlsDetails,
    };
    use getcat_core::model::ConnectionInfo;

    let cx = init(cx);
    let tab = new_tab(cx);
    let body = BodyStore::in_memory(&b"{}"[..]);
    let mut m = meta("application/json", body.len());
    m.headers = vec![
        ("content-encoding".into(), "gzip".into()),
        ("set-cookie".into(), "a=1".into()),
        // 宣告了 HTTP/3：基本信息页多一行提示
        ("alt-svc".into(), "h3=\":443\"; ma=86400".into()),
    ];
    let ms = Duration::from_millis;
    let phase = |kind, start, dur, hop| Phase {
        kind,
        start: ms(start),
        duration: ms(dur),
        hop,
    };
    m.timeline = Some(Box::new(Timeline {
        phases: vec![
            phase(PhaseKind::Dns, 0, 5, 0),
            phase(PhaseKind::Connect, 5, 10, 0),
            phase(PhaseKind::Tls, 15, 20, 0),
            phase(PhaseKind::Wait, 35, 30, 0),
            phase(PhaseKind::Wait, 65, 10, 1),
            phase(PhaseKind::Download, 75, 5, 1),
        ],
        hops: vec![
            Hop {
                url: "https://a.test/old".into(),
                status: Some(301),
                reused: false,
            },
            Hop {
                url: "https://a.test/new".into(),
                status: Some(200),
                reused: true,
            },
        ],
        total: ms(80),
        failed_at: None,
        finished: true,
    }));
    m.connection = Some(Box::new(ConnectionInfo {
        remote_addr: Some("127.0.0.1:443".into()),
        final_url: "https://a.test/new".into(),
        tls: Some(TlsDetails {
            version: "TLS 1.3".into(),
            cipher_suite: "TLS13_AES_128_GCM_SHA256".into(),
            key_exchange: "X25519MLKEM768".into(),
            post_quantum: true,
            from_earlier_handshake: true,
        }),
    }));
    let view = ResponseView::prepare(m, &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.generation += 1;
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            t.probe = ProbeState::Done(Ok(ProbeReport {
                target: "a.test:443".into(),
                tls12: ProbeOutcome::Supported("TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256".into()),
                tls13: ProbeOutcome::Supported("TLS13_AES_128_GCM_SHA256".into()),
                post_quantum: ProbeOutcome::Unsupported("handshake failure".into()),
                http2: ProbeOutcome::Failed("timed out".into()),
            }));
        })
    });

    let draw = |section: ResponseSection, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            tab.update(cx, |t, cx| {
                t.response_section = section;
                cx.notify();
            })
        });
        cx.update(|window, cx| window.blur(cx));
        let element = tab.clone();
        cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
            element.into_any_element()
        });
    };
    draw(ResponseSection::Headers, cx);
    draw(ResponseSection::Advanced, cx);

    // 展开时间轴是全局偏好：切换一次就记住
    let before = cx.read(|app| settings::settings(app).timeline_expanded);
    cx.update(|_, cx| tab.update(cx, |t, cx| t.toggle_timeline(cx)));
    assert_eq!(
        cx.read(|app| settings::settings(app).timeline_expanded),
        !before
    );
    draw(ResponseSection::Advanced, cx);

    // 检测进行中 / 失败两种状态也要能画
    cx.update(|_, cx| tab.update(cx, |t, _| t.probe = ProbeState::Done(Err("proxied".into()))));
    draw(ResponseSection::Advanced, cx);
}

/// 「立即检测」顺手打开请求选项里的开关（随请求保存，所以置脏），并开始检测。
#[gpui_kit::test]
fn enable_probe_now_turns_the_option_on(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let body = BodyStore::in_memory(&b"{}"[..]);
    install_done(&tab, body, cx);
    cx.update(|_, cx| tab.update(cx, |t, cx| t.enable_probe_now(cx)));
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.options.security_probe);
        assert!(
            t.draft(app).options.security_probe,
            "选项进了草稿，会随请求保存"
        );
    });
}

#[gpui_kit::test]
fn header_presets_panel_opens_right_of_headers_and_upserts(cx: &mut TestAppContext) {
    use crate::header_presets::{self, HeaderCategory};

    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let tab = cx.read(|app| ws.read(app).active_tab());

    // 切到 Headers 页签并打开常用请求头浮层（默认左右分栏）
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            assert_eq!(t.split, SplitDirection::Horizontal);
            t.request_section = RequestSection::Headers;
            t.toggle_header_presets(window, cx);
        })
    });
    cx.update(|window, cx| window.blur(cx));
    draw_window(cx);
    // 推进过 140 ms 滑出动画，并再次 blur（上一帧的 on_next_frame 会聚焦搜索框）
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.update(|window, cx| window.blur(cx));
    draw_window(cx);

    let headers_bounds = cx
        .debug_bounds("request-headers-region")
        .expect("Headers 编辑区应当已渲染");
    let panel_bounds = cx
        .debug_bounds("header-presets-panel")
        .expect("常用请求头浮层面板应当已渲染");
    assert!(headers_bounds.size.width > px(0.));
    assert!(panel_bounds.size.width > px(0.));
    assert!(
        panel_bounds.left() >= headers_bounds.right() - px(0.5),
        "左右分栏下浮层面板（left={:?}）必须弹出在 Headers 区右侧（right={:?}），不能遮挡现有 Headers",
        panel_bounds.left(),
        headers_bounds.right(),
    );

    // 点选预设写入 Headers 表，同时面板保持打开方便连选
    let sse = header_presets::all()
        .iter()
        .find(|p| p.id == "accept-sse")
        .unwrap();
    let json = header_presets::all()
        .iter()
        .find(|p| p.id == "accept-json")
        .unwrap();
    let req_id = header_presets::all()
        .iter()
        .find(|p| p.id == "x-request-id")
        .unwrap();

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.apply_header_preset(sse, window, cx));
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.header_presets_open, "点选后浮层保持打开以便连续添加");
        assert!(t.dirty, "写入预设头后 Tab 应标记为已修改");
        let rows = t.headers.read(app).values(app);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, "Accept");
        assert_eq!(rows[0].value, "text/event-stream");
        assert!(rows[0].enabled);
    });

    // 同名头再次点选其他预设值：原地替换值，不产生重复行
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.apply_header_preset(json, window, cx));
    });
    cx.read(|app| {
        let rows = tab.read(app).headers.read(app).values(app);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, "Accept");
        assert_eq!(rows[0].value, "application/json");
        assert!(rows[0].enabled);
    });

    // 同名头被用户取消勾选后再点选：重新启用并更新值
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.headers.update(cx, |table, cx| {
                table.set_values(
                    &[getcat_core::model::KeyValue {
                        key: "accept".into(),
                        value: "old".into(),
                        description: String::new(),
                        enabled: false,
                    }],
                    window,
                    cx,
                );
            });
            t.apply_header_preset(sse, window, cx);
        });
    });
    cx.read(|app| {
        let rows = tab.read(app).headers.read(app).values(app);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].value, "text/event-stream");
        assert!(rows[0].enabled);
    });

    // 再点一个不同名的预设：追加为第二行
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.apply_header_preset(req_id, window, cx));
    });
    cx.read(|app| {
        let rows = tab.read(app).headers.read(app).values(app);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].key, "X-Request-ID");
        assert_eq!(rows[1].value, "{{$randomUUID}}");
    });

    // 切换分类与搜索词后绘制无异常
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.select_header_preset_category(Some(HeaderCategory::Streaming), cx);
            let search = t.ensure_header_preset_search(window, cx);
            search.update(cx, |s, cx| s.set_value("sse", window, cx));
        });
        window.blur(cx);
    });
    draw_window(cx);
    assert!(cx.debug_bounds("header-presets-panel").is_some());

    // 切到上下分栏：浮层改在下方弹出，同样不遮挡上方的 Headers 区
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_split(SplitDirection::Vertical, cx);
        });
        window.blur(cx);
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.update(|window, cx| window.blur(cx));
    draw_window(cx);
    let v_headers = cx
        .debug_bounds("request-headers-region")
        .expect("上下分栏下 Headers 区仍应渲染");
    let v_panel = cx
        .debug_bounds("header-presets-panel")
        .expect("上下分栏下浮层面板仍应渲染");
    assert!(
        v_panel.top() >= v_headers.bottom() - px(0.5),
        "上下分栏下浮层面板（top={:?}）应在 Headers 区下方（bottom={:?}）",
        v_panel.top(),
        v_headers.bottom(),
    );

    // 关闭后先进入退场动画，时钟推进完成后浮层卸载
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.close_header_presets(cx));
        window.blur(cx);
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(200));
    draw_window(cx);
    assert!(cx.debug_bounds("header-presets-panel").is_none());
}

#[gpui_kit::test]
fn headers_tab_supports_drag_selection_and_copy(cx: &mut TestAppContext) {
    let (tab, cx) = tab_in_root_window(cx);
    let body = BodyStore::in_memory(b"ok".to_vec());
    let mut m = meta("text/plain", body.len());
    m.headers = vec![
        ("x-trace".into(), "trace-123".into()),
        ("x-server".into(), "getcat-edge".into()),
    ];
    let view = ResponseView::prepare(m, &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            t.response_section = ResponseSection::Headers;
            cx.notify();
        });
        let _ = window.draw(cx);
    });
    let bounds = tab.read_with(cx, |t, _| t.headers_scroll.bounds());
    let start = point(bounds.left() + px(14.), bounds.top() + px(12.));
    let end = point(bounds.left() + px(500.), bounds.top() + px(50.));
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        let _ = window.draw(cx);
        let selected = TextSelection::selected_text(window, cx);
        assert!(
            selected.contains("x-trace") && selected.contains("trace-123"),
            "Headers 页拖选应选中名称与值：selected={selected:?}"
        );
    });
}

#[gpui_kit::test]
fn advanced_tab_supports_drag_selection_and_final_url(cx: &mut TestAppContext) {
    use getcat_core::http::TlsDetails;
    use getcat_core::model::ConnectionInfo;

    let (tab, cx) = tab_in_root_window(cx);
    let body = BodyStore::in_memory(b"{}".to_vec());
    let mut m = meta("application/json", body.len());
    m.http_version = Some("HTTP/2".into());
    m.connection = Some(Box::new(ConnectionInfo {
        remote_addr: Some("127.0.0.1:443".into()),
        final_url: "https://a.test/final".into(),
        tls: Some(TlsDetails {
            version: "TLS 1.3".into(),
            cipher_suite: "TLS13_AES_128_GCM_SHA256".into(),
            key_exchange: "X25519MLKEM768".into(),
            post_quantum: true,
            from_earlier_handshake: false,
        }),
    }));
    m.certificate = Some(Box::new(cert_info(vec![])));
    let view = ResponseView::prepare(m, &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            t.response_section = ResponseSection::Advanced;
            cx.notify();
        });
        let _ = window.draw(cx);
    });
    let bounds = tab.read_with(cx, |t, _| t.advanced_scroll.bounds());
    let start = point(bounds.left() + px(14.), bounds.top() + px(12.));
    let end = point(bounds.left() + px(600.), bounds.top() + px(160.));
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        let _ = window.draw(cx);
        let selected = TextSelection::selected_text(window, cx);
        assert!(
            selected.contains("127.0.0.1:443") && selected.contains("https://a.test/final"),
            "高级信息页拖选应包含远端地址与最终 URL：selected={selected:?}"
        );
    });
}

#[gpui_kit::test]
fn response_diagnostics_disclosure_works_in_both_themes(cx: &mut TestAppContext) {
    use getcat_core::http::{HstsInfo, HstsStatus, ResponseDiagnostics};
    use getcat_core::model::ConnectionInfo;
    use gpui_kit::component::ThemeMode;
    use gpui_kit::test::TestWindowExt;

    let (tab, cx) = tab_in_root_window(cx);
    let body = BodyStore::in_memory(b"ok".to_vec());
    let mut m = meta("text/plain", body.len());
    m.connection = Some(Box::new(ConnectionInfo {
        final_url: "https://example.test/final".into(),
        ..Default::default()
    }));
    m.diagnostics = Some(Box::new(ResponseDiagnostics {
        hsts: HstsInfo {
            status: HstsStatus::Declared {
                max_age: 31536000,
                include_subdomains: true,
                preload: true,
            },
            raw: Some("max-age=31536000; includeSubDomains; preload".into()),
            multiple_headers: false,
        },
        headers: vec![("Cache-Status", "edge; hit".into())],
        tls_verification_disabled: false,
    }));
    let view = ResponseView::prepare(m, &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let generation = t.generation;
            t.apply_outcome(generation, Ok((body, view, None)), window, cx);
            t.response_section = ResponseSection::Advanced;
            cx.notify();
        });

        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            Theme::change(mode, None, cx);
            window.render_frame(cx);
            let mut diagnostics = window.within("response-diagnostics");
            let trigger = ("trigger", 0usize);
            let closed = diagnostics.find(trigger);
            assert!(closed.label().is_some_and(|label| !label.is_empty()));
            assert_eq!(closed.expanded(), Some(false));
            diagnostics.click(trigger, cx);
            assert_eq!(
                window
                    .within("response-diagnostics")
                    .find(trigger)
                    .expanded(),
                Some(true)
            );
            window.press("enter", cx);
            assert_eq!(
                window
                    .within("response-diagnostics")
                    .find(trigger)
                    .expanded(),
                Some(false)
            );
        }
    });
}

#[gpui_kit::test]
fn sse_markdown_rendering_toggles_and_find_switches_to_raw(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    let (tab, cx) = tab_in_root_window(cx);
    let sse_raw = b"data: {\"choices\":[{\"delta\":{\"content\":\"# Heading\\n\\n**bold**\"}}]}\n\ndata: [DONE]\n\n";
    let body = BodyStore::in_memory(sse_raw.to_vec());
    let view = ResponseView::prepare(meta("text/event-stream", body.len()), &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let generation = t.generation;
            t.apply_outcome(generation, Ok((body, view, None)), window, cx);
            assert!(t.sse_markdown);
            assert!(t.is_http_markdown_active());
            assert!(!t.response_wrap_available());
        });
        window.render_frame(cx);

        tab.update(cx, |t, cx| {
            t.toggle_active_pretty(window, cx);
            assert!(!t.sse_markdown);
            assert!(!t.is_http_markdown_active());
            assert!(t.response_wrap_available());
        });
        window.render_frame(cx);

        // Switching back to Markdown, then invoking Find flips SSE back to Raw Editor.
        tab.update(cx, |t, cx| {
            t.toggle_active_pretty(window, cx);
            assert!(t.is_http_markdown_active());
            t.find_in_response(window, cx);
            assert!(!t.sse_markdown);
            assert!(!t.is_http_markdown_active());
        });
        window.render_frame(cx);
    });
}

#[gpui_kit::test]
fn cross_protocol_shortcuts_copy_wrap_and_pretty_work_uniformly(cx: &mut TestAppContext) {
    use crate::state::mcp::{McpResultView, McpWireSide};
    use crate::ui::result_viewer::ViewMode;
    use getcat_core::ws::{WsDir, WsKind, WsMessage};
    use gpui_kit::ClipboardItem;
    use gpui_kit::test::TestWindowExt as _;

    cx.executor().allow_parking();
    let (tab, cx) = tab_in_root_window(cx);

    // 1. HTTP text/markdown: Markdown render by default, toggle to Raw, copy, and wrap toggle.
    let md_body = BodyStore::in_memory(b"# Hello\n\nWorld".to_vec());
    let md_view = ResponseView::prepare(
        meta("text/markdown; charset=utf-8", md_body.len()),
        &md_body,
    );
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let generation = t.generation;
            t.apply_outcome(generation, Ok((md_body, md_view, None)), window, cx);
            assert!(t.is_http_markdown_active());
            assert!(!t.response_wrap_available());
        });
        window.render_frame(cx);
        tab.update(cx, |t, cx| {
            t.copy_active_response(cx);
            assert_eq!(
                cx.read_from_clipboard(),
                Some(ClipboardItem::new_string("# Hello\n\nWorld".to_string()))
            );
            t.toggle_active_pretty(window, cx);
            assert!(!t.is_http_markdown_active());
            assert!(t.response_wrap_available());
            let before_wrap = settings::settings(cx).wrap_response_body;
            t.toggle_response_wrap(cx);
            assert_eq!(settings::settings(cx).wrap_response_body, !before_wrap);
        });
        window.render_frame(cx);
    });

    // 2. WebSocket: WYSIWYC copy switches between Pretty JSON and Raw JSON, and renders resizable view.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::WebSocket, window, cx);
            t.ws.messages.push(WsMessage {
                dir: WsDir::Received,
                kind: WsKind::Text,
                data: bytes::Bytes::from_static(br#"{"z":1,"a":2}"#),
                at_ms: 42,
            });
            t.ws_select(0, cx);
            assert_eq!(t.ws_detail_mode, ViewMode::Formatted);
            t.copy_active_response(cx);
            assert_eq!(
                cx.read_from_clipboard(),
                Some(ClipboardItem::new_string(
                    "{\n  \"z\": 1,\n  \"a\": 2\n}".to_string()
                ))
            );
            t.toggle_active_pretty(window, cx);
            assert_eq!(t.ws_detail_mode, ViewMode::Raw);
            t.copy_active_response(cx);
            assert_eq!(
                cx.read_from_clipboard(),
                Some(ClipboardItem::new_string(r#"{"z":1,"a":2}"#.to_string()))
            );
        });
        window.render_frame(cx);
    });

    // 3. MCP: 3-pane resizable view, JSON-RPC Request & Response switching, and WYSIWYC copy.
    let url = mcp_fake_server();
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::Mcp, window, cx);
        });
    });
    change_url(&tab, &url, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_mcp_settled(&tab, cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let mcp = t.ensure_mcp(window, cx);
            mcp.update(cx, |s, cx| {
                s.select(0, window, cx);
                s.form[0]
                    .input
                    .update(cx, |i, cx| i.set_value("3", window, cx));
                s.form[1]
                    .input
                    .update(cx, |i, cx| i.set_value("4", window, cx));
                s.invoke(cx);
            });
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            matches!(
                tab.read(app).mcp.as_ref().unwrap().read(app).call,
                crate::state::mcp::CallState::Done { .. }
            )
        })
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        tab.update(cx, |t, cx| {
            t.copy_active_response(cx);
            assert_eq!(
                cx.read_from_clipboard(),
                Some(ClipboardItem::new_string(
                    "{\n  \"a\": 3,\n  \"b\": 4\n}".to_string()
                ))
            );
            t.toggle_active_pretty(window, cx);
            t.copy_active_response(cx);
            assert_eq!(
                cx.read_from_clipboard(),
                Some(ClipboardItem::new_string(r#"{"a":3,"b":4}"#.to_string()))
            );
            // Switch to JSON-RPC tab: check Response vs Request WYSIWYC copy and Pretty/Raw toggle.
            t.mcp.as_ref().unwrap().update(cx, |s, cx| {
                s.set_result_view(McpResultView::Raw, cx);
                s.set_wire_side(McpWireSide::Response, cx);
            });
            t.copy_active_response(cx);
            let resp_pretty = cx
                .read_from_clipboard()
                .unwrap()
                .text()
                .unwrap()
                .to_string();
            assert!(resp_pretty.contains("\"result\""), "{resp_pretty}");
            assert!(resp_pretty.contains('\n'), "{resp_pretty}");

            t.mcp
                .as_ref()
                .unwrap()
                .update(cx, |s, cx| s.set_wire_side(McpWireSide::Request, cx));
            t.toggle_active_pretty(window, cx);
            t.copy_active_response(cx);
            let req_raw = cx
                .read_from_clipboard()
                .unwrap()
                .text()
                .unwrap()
                .to_string();
            assert!(req_raw.contains("\"method\":\"tools/call\""), "{req_raw}");
            assert!(!req_raw.contains('\n'), "{req_raw}");
        });
        window.render_frame(cx);
    });
}

#[gpui_kit::test]
fn failed_post_request_shortcut_opens_diagnostics_tab(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let target_url = format!("{}v1/orders", refused_url());

    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let source_tab = cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            let tab0 = ws.active_tab();
            tab0.update(cx, |t, cx| {
                t.set_method(Method::Post, cx);
                t.url
                    .update(cx, |u, cx| u.set_value(target_url.clone(), window, cx));
            });
            // Add a trailing tab so we verify the new diagnostics tab inserts at source_ix + 1.
            ws.new_tab(window, cx);
            ws.activate(0, window, cx);
            tab0.update(cx, |t, cx| t.send(window, cx));
            tab0
        })
    });

    wait_until(cx, |cx| {
        cx.read(|app| matches!(source_tab.read(app).response, ResponseState::Failed { .. }))
    });

    // Failed response view (including the "Open network diagnostics" button) renders cleanly.
    draw_tab(&source_tab, cx);

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_diagnostics_for_active(window, cx));
    });

    let diag_tab = cx.read(|app| {
        let w = ws.read(app);
        assert_eq!(w.tab_count(), 3);
        assert_eq!(w.active_index(), 1);
        let tab = w.active_tab();
        let t = tab.read(app);
        assert_eq!(t.kind, RequestKind::Diagnostics);
        assert_eq!(t.draft(app).url, target_url);
        assert!(t.saved_id.is_none());
        // Must stay idle so the user explicitly clicks Start to run diagnostics.
        assert_eq!(t.diag.phase, crate::state::diagnostics::DiagPhase::Idle);
        tab
    });

    draw_tab(&diag_tab, cx);
}

#[gpui_kit::test]
fn diagnostics_tab_runs_against_local_server_and_renders_all_views(cx: &mut TestAppContext) {
    use crate::state::diagnostics::{DiagPhase, DiagSubTab};
    use gpui_kit::component::{Theme, ThemeMode};

    cx.executor().allow_parking();
    let cx = init(cx);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..6 {
            let _ = listener.accept();
        }
    });

    let tab = new_tab(cx);
    let url = format!("http://127.0.0.1:{port}/v1/check");
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::Diagnostics, window, cx);
            t.url
                .update(cx, |u, cx| u.set_value(url.clone(), window, cx));
            t.send(window, cx);
        });
    });

    wait_until(cx, |cx| {
        cx.read(|app| matches!(tab.read(app).diag.phase, DiagPhase::Done { .. }))
    });

    cx.read(|app| {
        let snap = &tab.read(app).diag.snapshot;
        assert_eq!(
            snap.chosen_ip,
            Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        );
        assert_eq!(
            snap.egress.as_ref().and_then(|e| e.target_ip_tag),
            Some(getcat_core::diag::IpClassTag::Loopback)
        );
        assert_eq!(
            snap.reachability
                .as_ref()
                .and_then(|r| r.tcp_v4.as_ref())
                .map(|s| s.received),
            Some(3)
        );
        assert!(snap.trace_reached);
        assert!(snap.hops.get(&1).is_some_and(|h| h.reached_dest));
    });

    // Verify every diagnostics sub-tab draws cleanly in both Light and Dark themes.
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        cx.update(|_, cx| Theme::change(mode, None, cx));
        for sub in DiagSubTab::ALL {
            cx.update(|_, cx| {
                tab.update(cx, |t, cx| {
                    t.diag.sub_tab = sub;
                    cx.notify();
                });
            });
            draw_tab(&tab, cx);
        }
    }
}

#[gpui_kit::test]
fn ws_detail_close_hides_detail_panel(cx: &mut TestAppContext) {
    use getcat_core::ws::{WsDir, WsKind, WsMessage};

    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let tab = cx.read(|app| ws.read(app).active_tab());

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::WebSocket, window, cx);
            t.ws.messages.push(WsMessage {
                dir: WsDir::Received,
                kind: WsKind::Text,
                data: bytes::Bytes::from_static(br#"{"ok":true}"#),
                at_ms: 10,
            });
            t.ws_select(0, cx);
        });
        window.blur(cx);
    });
    draw_window(cx);
    assert!(
        cx.debug_bounds("ws-detail-panel").is_some(),
        "selected WebSocket message should show the detail panel"
    );

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.ws_clear_selection(cx));
        window.blur(cx);
    });
    draw_window(cx);
    cx.read(|app| {
        assert_eq!(tab.read(app).ws.selected, None);
        assert!(tab.read(app).ws_selected_prepared().is_none());
    });
    assert!(
        cx.debug_bounds("ws-detail-panel").is_none(),
        "closing the detail panel should remove it from the timeline layout"
    );
}

#[gpui_kit::test]
fn ws_format_composer_reindents_valid_json_and_tracks_invalid_hint(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::WebSocket, window, cx);
            t.dirty = false;
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value(r#"{"z":1,"a":[2,3]}"#, window, cx));
            t.ws_format_composer(window, cx);
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(
            t.ws_composer.as_ref().unwrap().read(app).text().to_string(),
            "{\n  \"z\": 1,\n  \"a\": [\n    2,\n    3\n  ]\n}"
        );
        assert!(!t.ws_composer_invalid_json);
        assert!(
            !t.dirty,
            "formatting the WS composer must not mark the tab dirty"
        );
    });

    // Invalid JSON leaves content untouched and raises the non-blocking hint.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value("{not valid", window, cx));
            t.ws_format_composer(window, cx);
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(
            t.ws_composer.as_ref().unwrap().read(app).text().to_string(),
            "{not valid"
        );
        assert!(t.ws_composer_invalid_json);
    });

    // Subsequent edits emit Change and clear the hint without marking the tab dirty.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.replace_all("{}", window, cx));
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(!t.ws_composer_invalid_json);
        assert!(!t.dirty);
    });

    // Empty composer is a safe no-op and clears any stale hint.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.ws_composer_invalid_json = true;
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value("   ", window, cx));
            t.ws_format_composer(window, cx);
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(
            t.ws_composer.as_ref().unwrap().read(app).text().to_string(),
            "   "
        );
        assert!(!t.ws_composer_invalid_json);
    });
}

#[gpui_kit::test]
fn header_presets_panel_works_in_ws_and_mcp_without_covering_headers(cx: &mut TestAppContext) {
    use crate::header_presets::{self, HeaderCategory};

    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let tab = cx.read(|app| ws.read(app).active_tab());

    // 1. WebSocket tab: panel slides out to the right of the handshake sidebar.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::WebSocket, window, cx);
            t.toggle_header_presets(window, cx);
            t.select_header_preset_category(Some(HeaderCategory::WebSocket), cx);
        });
        window.blur(cx);
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.update(|window, cx| window.blur(cx));
    draw_window(cx);

    let ws_headers = cx
        .debug_bounds("request-headers-region")
        .expect("WS handshake headers should render");
    let ws_panel = cx
        .debug_bounds("header-presets-panel")
        .expect("WS header presets panel should render");
    assert!(
        ws_panel.left() >= ws_headers.right() - px(0.5),
        "WS presets panel (left={:?}) must open to the right of the headers region (right={:?})",
        ws_panel.left(),
        ws_headers.right(),
    );

    let ws_proto = header_presets::all()
        .iter()
        .find(|p| p.id == "ws-subprotocol-graphql")
        .unwrap();
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.apply_header_preset(ws_proto, window, cx));
    });
    cx.read(|app| {
        let rows = tab.read(app).headers.read(app).values(app);
        assert!(
            rows.iter()
                .any(|r| r.key == "Sec-WebSocket-Protocol" && r.value == "graphql-transport-ws")
        );
    });

    // 2. Switching to MCP closes any open picker and resets category; opening it inside MCP
    //    settings slides it below the headers band without covering the Headers table.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::Mcp, window, cx);
            assert!(!t.header_presets_open);
            assert_eq!(t.header_preset_category, None);
            t.mcp_settings_open = true;
            t.toggle_header_presets(window, cx);
            t.select_header_preset_category(Some(HeaderCategory::Mcp), cx);
        });
        window.blur(cx);
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.update(|window, cx| window.blur(cx));
    draw_window(cx);

    let mcp_settings = cx
        .debug_bounds("mcp-settings-band")
        .expect("MCP settings band should render");
    assert!(
        cx.debug_bounds("request-headers-region").is_some(),
        "MCP settings headers should render"
    );
    let mcp_panel = cx
        .debug_bounds("header-presets-panel")
        .expect("MCP header presets panel should render");
    assert!(
        mcp_panel.top() >= mcp_settings.bottom() - px(0.5),
        "MCP presets panel (top={:?}) must open below the MCP settings band (bottom={:?})",
        mcp_panel.top(),
        mcp_settings.bottom(),
    );

    let tenant = header_presets::all()
        .iter()
        .find(|p| p.id == "x-tenant-id")
        .unwrap();
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.apply_header_preset(tenant, window, cx));
    });
    cx.read(|app| {
        let rows = tab.read(app).headers.read(app).values(app);
        assert!(
            rows.iter()
                .any(|r| r.key == "X-Tenant-ID" && r.value == "YOUR_TENANT_ID")
        );
    });
}

#[gpui_kit::test]
fn diagnostics_split_layout_follows_workspace_split_toggle(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let tab = cx.read(|app| ws.read(app).active_tab());

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::Diagnostics, window, cx);
        });
        ws.update(cx, |ws, cx| {
            ws.set_split(SplitDirection::Horizontal, cx);
        });
        window.blur(cx);
    });
    draw_window(cx);
    let summary_h = cx
        .debug_bounds("diag-summary-pane")
        .expect("summary pane should render in horizontal layout");
    let detail_h = cx
        .debug_bounds("diag-detail-pane")
        .expect("detail pane should render in horizontal layout");
    assert!(
        summary_h.right() <= detail_h.left(),
        "horizontal layout should place detail tabs to the right of summary: summary={summary_h:?} detail={detail_h:?}"
    );

    // Clicking the bottom-right split toggle calls Workspace::set_split(Vertical).
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_split(SplitDirection::Vertical, cx);
        });
        window.blur(cx);
    });
    draw_window(cx);
    let summary_v = cx
        .debug_bounds("diag-summary-pane")
        .expect("summary pane should render in vertical layout");
    let detail_v = cx
        .debug_bounds("diag-detail-pane")
        .expect("detail pane should render in vertical layout");
    assert!(
        summary_v.bottom() <= detail_v.top(),
        "vertical layout should place detail tabs below summary: summary={summary_v:?} detail={detail_v:?}"
    );
}

#[gpui_kit::test]
fn ws_composer_and_timeline_support_long_lines_with_scrollbars(cx: &mut TestAppContext) {
    use getcat_core::ws::{WsDir, WsKind, WsMessage};

    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let tab = cx.read(|app| ws.read(app).active_tab());
    let wide_payload = format!("{{\"payload\":\"{}\"}}", "x".repeat(600));

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::WebSocket, window, cx);
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value(wide_payload.clone(), window, cx));
            for i in 0..30 {
                t.ws.messages.push(WsMessage {
                    dir: if i % 2 == 0 {
                        WsDir::Sent
                    } else {
                        WsDir::Received
                    },
                    kind: WsKind::Text,
                    data: bytes::Bytes::copy_from_slice(wide_payload.as_bytes()),
                    at_ms: i * 10,
                });
            }
            t.ws_select(0, cx);
        });
        window.blur(cx);
    });
    draw_window(cx);
    assert!(cx.debug_bounds("ws-detail-panel").is_some());
}

#[gpui_kit::test]
fn ws_timeline_sticky_bottom_pauses_on_scroll_up_and_resumes(cx: &mut TestAppContext) {
    use getcat_core::ws::{WsDir, WsEvent, WsKind, WsMessage};
    use gpui_kit::component::scroll::ScrollbarHandle as _;

    cx.executor().allow_parking();
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let tab = cx.read(|app| ws.read(app).active_tab());
    let (url, _closed) = ws_echo_server();

    set_kind(&tab, RequestKind::WebSocket, cx);
    change_url(&tab, &url, cx);
    cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| {
            matches!(
                tab.read(app).ws.phase,
                crate::state::websocket::WsPhase::Open { .. }
            )
        })
    });

    // Deliver enough frames to overflow the timeline viewport vertically.
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            let generation = t.ws.generation();
            for i in 0..40u64 {
                t.ws_apply(
                    generation,
                    WsEvent::Message(WsMessage {
                        dir: WsDir::Received,
                        kind: WsKind::Text,
                        data: format!("frame-{i}").into_bytes(),
                        at_ms: i * 10,
                    }),
                    cx,
                );
            }
        });
    });
    draw_window(cx);

    let scroll_metrics = |cx: &mut VisualTestContext| {
        cx.read(|app| {
            let base = tab
                .read(app)
                .ws_timeline_scroll
                .0
                .borrow()
                .base_handle
                .clone();
            (base.offset(), base.max_offset())
        })
    };

    let (offset, max) = scroll_metrics(cx);
    let region = cx
        .debug_bounds("ws-timeline-region")
        .expect("ws-timeline-region bounds");
    let content_height = px(crate::ui::ws_view::ROW_HEIGHT * 40.);
    assert!(
        max.y >= (content_height - region.size.height) + px(16.),
        "timeline bottom padding must clear the 16px horizontal scrollbar (max={max:?}, region={region:?})"
    );
    assert!(
        max.y > px(0.),
        "timeline should overflow vertically (max={max:?})"
    );
    assert!(
        (-offset.y - max.y).abs() <= px(2.),
        "timeline should auto-follow to bottom on incoming frames (offset={offset:?}, max={max:?})"
    );

    // Scroll up to inspect older history: new incoming frames must not yank back to bottom.
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.ws_timeline_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        });
    });
    draw_window(cx);
    let prev_max_y = scroll_metrics(cx).1.y;
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            let generation = t.ws.generation();
            t.ws_apply(
                generation,
                WsEvent::Message(WsMessage {
                    dir: WsDir::Received,
                    kind: WsKind::Text,
                    data: b"while-scrolled-up".to_vec(),
                    at_ms: 500,
                }),
                cx,
            );
        });
    });
    draw_window(cx);
    let (offset_paused, max_paused) = scroll_metrics(cx);
    assert!(max_paused.y > prev_max_y);
    assert_eq!(
        offset_paused.y,
        px(0.),
        "incoming message must not interrupt a user scrolled up to read history"
    );

    // Clicking scroll-to-bottom jumps to the latest frame and re-enables auto-follow.
    cx.update(|_, cx| tab.update(cx, |t, cx| t.ws_scroll_to_bottom(cx)));
    draw_window(cx);
    let (offset_resumed, max_resumed) = scroll_metrics(cx);
    assert!(
        (-offset_resumed.y - max_resumed.y).abs() <= px(2.),
        "scroll_to_bottom should jump to the bottom (offset={offset_resumed:?}, max={max_resumed:?})"
    );

    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            let generation = t.ws.generation();
            t.ws_apply(
                generation,
                WsEvent::Message(WsMessage {
                    dir: WsDir::Received,
                    kind: WsKind::Text,
                    data: b"after-resume".to_vec(),
                    at_ms: 600,
                }),
                cx,
            );
        });
    });
    draw_window(cx);
    let (offset_after, max_after) = scroll_metrics(cx);
    assert!(max_after.y > max_resumed.y);
    assert!(
        (-offset_after.y - max_after.y).abs() <= px(2.),
        "auto-follow should stay active after jumping back to bottom (offset={offset_after:?}, max={max_after:?})"
    );

    // Scroll up again, then actively send a message: sending must resume following the bottom.
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.ws_timeline_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        });
    });
    draw_window(cx);
    let before_send = cx.read(|app| tab.read(app).ws.messages.len());
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value("resume-via-send", window, cx));
            t.ws_send(window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| tab.read(app).ws.messages.len() >= before_send + 2)
    });

    for theme in [ThemePref::Dark, ThemePref::Light] {
        cx.update(|window, cx| ws.update(cx, |w, cx| w.set_theme(theme, window, cx)));
        draw_window(cx);
    }
    let (offset_sent, max_sent) = scroll_metrics(cx);
    cx.read(|app| {
        assert!(
            tab.read(app)
                .ws_composer
                .as_ref()
                .unwrap()
                .read(app)
                .text()
                .to_string()
                .is_empty()
        );
    });
    assert!(
        (-offset_sent.y - max_sent.y).abs() <= px(2.),
        "sending a message should snap back to bottom and follow the echo (offset={offset_sent:?}, max={max_sent:?})"
    );
}

/// Two tabs pinned to different environments send concurrently while the workspace follows a
/// third one: each tab resolves `{{base}}` from its own environment, extracts into its own
/// environment, keeps cookies in its own scope, and the workspace's active environment is never
/// touched.
#[gpui_kit::test]
fn tabs_pinned_to_different_environments_stay_isolated(cx: &mut TestAppContext) {
    use getcat_core::model::{
        PostOp, PostOpKind, ResponseSource, TabEnvironment, VarScope, VariableSets,
    };

    cx.executor().allow_parking();
    let cx = init(cx);
    let (dev_base, prod_base) = (set_cookie_server("dev-sid"), set_cookie_server("prod-sid"));
    let env = |name: &str, base: &str| Environment {
        id: Ulid::generate(),
        name: name.into(),
        variables: vec![Variable::new("base", base)],
        color: None,
        protected: false,
        parent_id: None,
    };
    let (dev, prod, staging) = (
        env("dev", &dev_base),
        env("prod", &prod_base),
        env("staging", "http://127.0.0.1:1"),
    );
    let (dev_id, prod_id, staging_id) = (dev.id, prod.id, staging.id);
    cx.update(|_, app| {
        variables::install(
            app,
            Some(VariableSets {
                environments: vec![dev, prod, staging],
                active_environment: Some(staging_id),
                ..Default::default()
            }),
            false,
        );
        crate::state::cookies::load(app, None, false);
    });

    let draft = RequestDraft {
        url: "{{base}}/login".into(),
        post_ops: vec![PostOp {
            enabled: true,
            kind: PostOpKind::Extract {
                scope: VarScope::Environment,
                key: "code".into(),
                source: ResponseSource::Status,
            },
        }],
        ..Default::default()
    };
    let pinned = |env: TabEnvironment, cx: &mut VisualTestContext| {
        let tab = new_tab(cx);
        cx.update(|window, app| {
            tab.update(app, |t, cx| {
                t.load_draft(&draft, window, cx);
                t.set_environment(env, cx);
            })
        });
        tab
    };
    let tab_dev = pinned(TabEnvironment::Selected(dev_id), cx);
    let tab_prod = pinned(TabEnvironment::Selected(prod_id), cx);
    for tab in [&tab_dev, &tab_prod] {
        cx.update(|window, app| tab.update(app, |t, cx| t.send(window, cx)));
    }
    wait_until(cx, |cx| {
        cx.read(|app| {
            !tab_dev.read(app).response.is_in_flight()
                && !tab_prod.read(app).response.is_in_flight()
        })
    });
    cx.read(|app| {
        for tab in [&tab_dev, &tab_prod] {
            assert!(
                matches!(tab.read(app).response, ResponseState::Done { .. }),
                "both tabs reach their own server"
            );
        }
        let sets = variables::variables(app);
        assert_eq!(sets.active_environment, Some(staging_id));
        let code = |id: Ulid| {
            sets.env(Some(id))
                .unwrap()
                .variables
                .iter()
                .find(|v| v.key == "code")
                .map(|v| v.value.clone())
        };
        assert_eq!(code(dev_id).as_deref(), Some("200"));
        assert_eq!(code(prod_id).as_deref(), Some("200"));
        assert_eq!(
            code(staging_id),
            None,
            "the global environment is untouched"
        );

        let jar = crate::state::cookies::jar(app).unwrap();
        let sid = |id: Ulid| jar.list(&id.to_string()).first().map(|c| c.value.clone());
        assert_eq!(sid(dev_id).as_deref(), Some("dev-sid"));
        assert_eq!(sid(prod_id).as_deref(), Some("prod-sid"));
        assert_eq!(sid(staging_id), None);
        assert!(jar.list(getcat_core::cookies::GLOBAL_SCOPE).is_empty());
    });
}

// ---- Split panes (dock area) ----

/// Draws the whole workspace once at a typical window size, so the dock renderer's per-pane
/// chrome, strips and title rows are exercised for real.
fn draw_workspace(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let element = ws.clone();
    cx.draw(point(px(0.), px(0.)), size(px(1200.), px(800.)), |_, _| {
        element.into_any_element()
    });
}

/// A workspace with `count` tabs, each with a distinct URL, the first one active.
fn workspace_with_tabs(count: usize, cx: &mut VisualTestContext) -> Entity<Workspace> {
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            for _ in 1..count {
                ws.new_tab(window, cx);
            }
            for ix in 0..count {
                ws.tab_at(ix).update(cx, |t, cx| {
                    t.url.update(cx, |u, cx| {
                        u.set_value(format!("https://t/{ix}"), window, cx)
                    })
                });
            }
            ws.activate(0, window, cx);
        })
    });
    ws
}

fn tab_id_at(ws: &Entity<Workspace>, ix: usize, cx: &mut VisualTestContext) -> Ulid {
    cx.read(|app| ws.read(app).tab_at(ix).read(app).id)
}

fn url_of_active(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    cx.read(|app| {
        ws.read(app)
            .active_tab()
            .read(app)
            .url
            .read(app)
            .value()
            .to_string()
    })
}

/// Left / right and top / bottom splits compose into a 2×2 grid; the primary pane stays the one
/// it was, and the workspace keeps drawing.
#[gpui_kit::test]
fn splitting_panes_builds_a_two_by_two_grid(cx: &mut TestAppContext) {
    use gpui_kit::component::Placement;

    cx.executor().allow_parking();
    let cx = init(cx);
    let ws = workspace_with_tabs(4, cx);
    let primary = cx.read(|app| ws.read(app).primary_node());
    assert_eq!(cx.read(|app| ws.read(app).pane_count(app)), 1);

    // [0 2 3 | 1]
    let one = tab_id_at(&ws, 1, cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.split_tab(one, Placement::Right, window, cx)));
    assert_eq!(cx.read(|app| ws.read(app).pane_count(app)), 2);
    assert_eq!(
        url_of_active(&ws, cx),
        "https://t/1",
        "the moved tab is active"
    );

    // [0 3 / 2 | 1]
    let two = tab_id_at(&ws, 1, cx); // order is primary-first: [0, 2, 3, 1]
    assert_eq!(
        cx.read(|app| ws
            .read(app)
            .tab_at(1)
            .read(app)
            .url
            .read(app)
            .value()
            .to_string()),
        "https://t/2"
    );
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.split_tab(two, Placement::Bottom, window, cx)
        })
    });
    assert_eq!(cx.read(|app| ws.read(app).pane_count(app)), 3);

    // [0 3 / 2 | 1 / 1-copy]
    let right_tab = cx
        .read(|app| {
            let ws = ws.read(app);
            (0..ws.tab_count())
                .map(|i| {
                    let t = ws.tab_at(i).read(app);
                    (t.id, t.url.read(app).value().to_string())
                })
                .find(|(_, url)| url == "https://t/1")
                .map(|(id, _)| id)
        })
        .expect("tab 1 exists");
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.duplicate_tab_to_split(right_tab, Placement::Bottom, window, cx)
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.pane_count(app), 4);
        assert_eq!(ws.tab_count(), 5);
        assert_eq!(ws.primary_node(), primary, "the primary pane does not move");
    });
    draw_workspace(&ws, cx);
}

/// Closing the last tab of the primary pane hands the primary strip to the pane that is now
/// first, instead of leaving an empty strip.
#[gpui_kit::test]
fn closing_the_primary_panes_last_tab_promotes_the_next_pane(cx: &mut TestAppContext) {
    use gpui_kit::component::Placement;

    cx.executor().allow_parking();
    let cx = init(cx);
    let ws = workspace_with_tabs(2, cx);
    let second = tab_id_at(&ws, 1, cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.split_tab(second, Placement::Right, window, cx)
        })
    });
    let old_primary = cx.read(|app| ws.read(app).primary_node());
    assert_eq!(cx.read(|app| ws.read(app).pane_count(app)), 2);

    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(0, window, cx)));
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.pane_count(app), 1, "the emptied pane collapses");
        assert_eq!(ws.tab_count(), 1);
        assert_ne!(ws.primary_node(), old_primary);
        assert_eq!(
            ws.primary_tabs(app).len(),
            1,
            "the strip shows the survivor"
        );
    });
    assert_eq!(url_of_active(&ws, cx), "https://t/1");
    draw_workspace(&ws, cx);
}

/// Dropping a tab from another pane on the primary strip merges it back; the emptied pane is
/// removed.
#[gpui_kit::test]
fn moving_the_only_tab_of_a_pane_back_to_the_primary_strip_collapses_it(cx: &mut TestAppContext) {
    use gpui_kit::component::Placement;
    use gpui_kit::component::dock::PanelId;

    cx.executor().allow_parking();
    let cx = init(cx);
    let ws = workspace_with_tabs(2, cx);
    let second = tab_id_at(&ws, 1, cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.split_tab(second, Placement::Right, window, cx)
        })
    });
    assert_eq!(cx.read(|app| ws.read(app).pane_count(app)), 2);

    let panel = cx.read(|app| PanelId::from(ws.read(app).tab_at(1).entity_id()));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.drop_panel_on_primary(panel, None, window, cx)
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.pane_count(app), 1);
        assert_eq!(ws.primary_tabs(app).len(), 2);
    });
    assert_eq!(
        url_of_active(&ws, cx),
        "https://t/1",
        "the dropped tab is active"
    );
}

/// The pane that has focus decides which tab `active_tab()` (and so every action) means.
#[gpui_kit::test]
fn focus_follows_the_pane(cx: &mut TestAppContext) {
    use gpui_kit::component::Placement;

    cx.executor().allow_parking();
    let cx = init(cx);
    let ws = workspace_with_tabs(2, cx);
    let second = tab_id_at(&ws, 1, cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.split_tab(second, Placement::Right, window, cx)
        })
    });
    assert_eq!(url_of_active(&ws, cx), "https://t/1");

    let primary = cx.read(|app| ws.read(app).primary_node());
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.focus_pane(primary, window, cx)));
    assert_eq!(url_of_active(&ws, cx), "https://t/0");

    // Opening a tab goes to the focused pane.
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    cx.read(|app| assert_eq!(ws.read(app).primary_tabs(app).len(), 2));
}

/// "Duplicate to the right" copies the request and its environment into a new pane, and the
/// copy is an unsaved tab of its own.
#[gpui_kit::test]
fn duplicate_to_split_keeps_the_environment_and_drops_the_saved_link(cx: &mut TestAppContext) {
    use getcat_core::model::TabEnvironment;
    use gpui_kit::component::Placement;

    cx.executor().allow_parking();
    let cx = init(cx);
    let ws = workspace_with_tabs(1, cx);
    let env = Ulid::generate();
    let source = tab_id_at(&ws, 0, cx);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.tab_at(0).update(cx, |t, cx| {
                t.saved_id = Some(Ulid::generate());
                t.environment = TabEnvironment::Selected(env);
                cx.notify();
            });
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.duplicate_tab_to_split(source, Placement::Right, window, cx)
        })
    });
    cx.read(|app| {
        let ws = ws.read(app);
        assert_eq!(ws.pane_count(app), 2);
        let copy = ws.active_tab().read(app);
        assert_ne!(copy.id, source);
        assert_eq!(copy.saved_id, None);
        assert_eq!(copy.environment, TabEnvironment::Selected(env));
        assert_eq!(copy.url.read(app).value().as_ref(), "https://t/0");
    });
}

/// The pane layout is written to workspace.json and rebuilt on restore: panes, their tabs, the
/// primary pane and the active tab all come back.
#[gpui_kit::test]
fn the_pane_layout_survives_a_restart(cx: &mut TestAppContext) {
    use gpui_kit::component::Placement;

    let (cx, store, _dir) = init_with_store(cx);
    let ws = workspace_with_tabs(3, cx);
    let third = tab_id_at(&ws, 2, cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.split_tab(third, Placement::Right, window, cx)
        })
    });
    let (expected_urls, active_url) = cx.read(|app| {
        let ws = ws.read(app);
        let urls: Vec<String> = (0..ws.tab_count())
            .map(|i| ws.tab_at(i).read(app).url.read(app).value().to_string())
            .collect();
        (
            urls,
            ws.active_tab().read(app).url.read(app).value().to_string(),
        )
    });
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.flush_drafts(cx)));
    assert!(store.flush());

    let saved = store.load_all();
    assert!(saved.errors.is_empty(), "{:?}", saved.errors);
    let layout = saved
        .workspace
        .as_ref()
        .and_then(|w| w.dock_layout.as_ref())
        .expect("a split layout is persisted");
    assert_eq!(layout.pane_count(), 2);

    let restored = cx.update(|window, cx| cx.new(|cx| Workspace::restore(saved, window, cx)));
    cx.read(|app| {
        let ws = restored.read(app);
        assert_eq!(ws.pane_count(app), 2);
        let urls: Vec<String> = (0..ws.tab_count())
            .map(|i| ws.tab_at(i).read(app).url.read(app).value().to_string())
            .collect();
        assert_eq!(urls, expected_urls);
        assert_eq!(
            ws.active_tab().read(app).url.read(app).value().to_string(),
            active_url
        );
        assert_eq!(
            ws.primary_tabs(app).len(),
            2,
            "the primary pane keeps its tabs"
        );
    });
    draw_workspace(&restored, cx);
}

/// A single pane keeps writing the old, flat workspace.json (no layout to confuse older builds).
#[gpui_kit::test]
fn a_single_pane_writes_no_dock_layout(cx: &mut TestAppContext) {
    let (cx, store, _dir) = init_with_store(cx);
    let ws = workspace_with_tabs(3, cx);
    let state = cx.read(|app| ws.read(app).workspace_state(app));
    assert!(state.dock_layout.is_none());
    assert_eq!(state.tab_order.len(), 3);
    drop(store);
}

/// Closing the active tab keeps the right-hand neighbour selected, and the last tab clamps to its
/// left neighbour — the behavior the old tab list had, now carried by the dock area.
#[gpui_kit::test]
fn closing_the_active_tab_selects_its_neighbour(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let ws = workspace_with_tabs(3, cx);
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(1, window, cx)));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(1, window, cx)));
    assert_eq!(url_of_active(&ws, cx), "https://t/2");
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tab(1, window, cx)));
    assert_eq!(url_of_active(&ws, cx), "https://t/0");
}

/// Creating, configuring, and hot-switching local workspaces keeps requests, variables,
/// local overrides, encrypted secrets, and network TLS overrides completely isolated.
#[gpui_kit::test]
fn workspace_hot_switch_isolates_requests_variables_and_overrides(cx: &mut TestAppContext) {
    use crate::state::workspaces;
    use getcat_core::model::VarScope;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = workspaces::open_initial(dir.path().to_path_buf(), false);
    let default_id = initial.handle.registry.active().unwrap().local_state_id;

    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    // Create and hot-switch to "Project B".
    let proj_b = visual_cx.update(|window, cx| {
        workspaces::create_managed("Project B", None, ws.clone(), window, cx).unwrap()
    });
    visual_cx.run_until_parked();

    visual_cx.update(|window, cx| {
        assert_eq!(
            workspaces::active_entry(cx).unwrap().local_state_id,
            proj_b.local_state_id
        );
        // Save a request, a variable, a local override, and a TLS override inside Project B.
        let tab = ws.read(cx).active_tab();
        tab.update(cx, |t, cx| {
            t.load_draft(
                &RequestDraft {
                    url: "https://b.example.com/items".into(),
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        ws.update(cx, |w, cx| {
            w.finish_save(tab, "List Items".into(), None, cx)
        });
        variables::update(cx, |s| {
            s.globals.push(Variable::new("HOST", "b.example.com"));
        });
        workspaces::set_local_var_override(
            cx,
            VarScope::Global,
            None,
            None,
            "HOST".into(),
            Some("localhost:9000".into()),
        );
        workspaces::update_overrides(cx, |o| o.verify_tls = Some(false));
        assert!(!workspaces::effective_request_settings(cx).verify_tls);
        assert_eq!(
            workspaces::effective_variables(cx, None).sets.globals[0].value,
            "localhost:9000"
        );
    });
    visual_cx.run_until_parked();

    // Switch back to Default -> Project B's requests, overrides, and variables must not leak.
    visual_cx.update(|window, cx| {
        workspaces::switch_to(default_id, ws.clone(), window, cx);
    });
    visual_cx.run_until_parked();
    visual_cx.update(|_, cx| {
        assert_eq!(
            workspaces::active_entry(cx).unwrap().local_state_id,
            default_id
        );
        assert!(ws.read(cx).saved().is_empty());
        assert!(variables::variables(cx).globals.is_empty());
        assert!(workspaces::effective_request_settings(cx).verify_tls);
    });

    // Switch back to Project B -> everything is restored cleanly from disk.
    visual_cx.update(|window, cx| {
        workspaces::switch_to(proj_b.local_state_id, ws.clone(), window, cx);
    });
    visual_cx.run_until_parked();
    visual_cx.update(|_, cx| {
        assert_eq!(ws.read(cx).saved().len(), 1);
        assert_eq!(ws.read(cx).saved()[0].name, "List Items");
        assert!(!workspaces::effective_request_settings(cx).verify_tls);
        assert_eq!(
            workspaces::effective_variables(cx, None).sets.globals[0].value,
            "localhost:9000"
        );
    });
}

/// Post-quantum workspace encryption policy defaults ON with valid ML-DSA-65 signature,
/// allows admins to toggle OFF/ON, add recipients, encrypt team secrets with allowed_hosts,
/// and import `.env` into local encrypted secrets.
#[gpui_kit::test]
fn workspace_pq_security_policy_recipients_and_dotenv_import(cx: &mut TestAppContext) {
    use crate::state::workspaces;
    use getcat_core::crypto::{HybridKemKeyPair, vault::TeamSecretEntry};
    use getcat_core::workspace::{PolicyVerification, RecipientRole};

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    let ext_dir = dir.path().join("team-repo/.getcat");
    let created = visual_cx.update(|window, cx| {
        workspaces::create_external("Team API", None, &ext_dir, ws.clone(), window, cx).unwrap()
    });
    visual_cx.run_until_parked();

    visual_cx.update(|_, cx| {
        let h = workspaces::handle(cx).unwrap();
        // Fresh workspace stays unsigned until the user explicitly initializes an identity or
        // configures security policy (never eagerly touches the keystore on creation).
        assert_eq!(h.policy_verification, PolicyVerification::Unsigned);
        assert!(workspaces::should_strip_shared_secrets(cx));
        assert!(workspaces::is_current_user_admin(cx));

        // Admin can toggle encryption off for small teams and back on (lazily creates & caches identity).
        workspaces::toggle_workspace_encryption(cx, false).unwrap();
        assert!(!workspaces::should_strip_shared_secrets(cx));
        assert_eq!(
            workspaces::handle(cx).unwrap().policy_verification,
            PolicyVerification::Valid
        );
        assert!(workspaces::personal_kem_public_info(cx).is_some());
        assert!(workspaces::personal_admin_public_info(cx).is_some());
        assert!(workspaces::is_current_user_admin(cx));
        workspaces::toggle_workspace_encryption(cx, true).unwrap();
        assert!(workspaces::should_strip_shared_secrets(cx));

        // Add teammate PQ key and save a host-restricted team secret.
        let bob = HybridKemKeyPair::generate().unwrap();
        let bob_id =
            workspaces::add_team_recipient(cx, "Bob", &bob.public_key_b64(), RecipientRole::Member)
                .unwrap();
        workspaces::upsert_team_secret(
            cx,
            None,
            TeamSecretEntry {
                key: "TEAM_API_KEY".into(),
                value: "pq-secret-value".into(),
                allowed_hosts: vec!["*.company.com".into()],
                conceal_in_ui: true,
                description: "Shared staging key".into(),
            },
        )
        .unwrap();
        let allowed = workspaces::effective_variables(cx, Some("https://api.company.com/v1"));
        assert!(allowed.blocked_team_secrets.is_empty());
        let blocked = workspaces::effective_variables(cx, Some("https://httpbin.org/anything"));
        assert_eq!(blocked.blocked_team_secrets, vec!["TEAM_API_KEY"]);
        assert!(workspaces::remove_team_recipient(cx, bob_id).unwrap());

        // Import .env into encrypted local vault and rename workspace.
        let imported = workspaces::import_dotenv(cx, None, "STRIPE_KEY=sk_test_123456\n");
        assert_eq!(imported, 1);
        workspaces::rename_workspace(created.local_state_id, "Team API v2", None, cx).unwrap();
        assert_eq!(workspaces::active_entry(cx).unwrap().name, "Team API v2");
    });
    visual_cx.run_until_parked();
}

#[gpui_kit::test]
fn os_keychain_defaults_off_and_lazy_operations_do_not_touch_keystore(cx: &mut TestAppContext) {
    use crate::state::workspaces::{self, VaultUnlockState};
    use getcat_core::crypto::keystore::{FALLBACK_KEYFILE_NAME, IDENTITY_PUBLIC_FILE};
    use getcat_core::model::Variable;
    use getcat_core::workspace::PolicyVerification;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    // Even with `allow_os_keychain = true` (production launch path), OS keychain stays off
    // by default until the user explicitly enables `AppSettings::use_os_keychain`.
    let initial = workspaces::open_initial(dir.path().to_path_buf(), true);
    assert!(!initial.handle.keystore.uses_os_keychain());
    assert_eq!(initial.handle.local_vault_state, VaultUnlockState::Empty);
    assert_eq!(initial.handle.team_vault_state, VaultUnlockState::Empty);
    assert!(!dir.path().join(FALLBACK_KEYFILE_NAME).exists());
    assert!(!dir.path().join(IDENTITY_PUBLIC_FILE).exists());

    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    // Reading public identity info or admin status in UI render never generates keys.
    visual_cx.update(|_, cx| {
        assert!(!crate::state::settings::current(cx).use_os_keychain);
        assert!(workspaces::personal_kem_public_info(cx).is_none());
        assert!(workspaces::personal_admin_public_info(cx).is_none());
        assert!(workspaces::is_current_user_admin(cx));
        assert!(!workspaces::has_locked_vaults(cx));

        // Editing a normal (non-secret) variable must not create a master key or secrets.enc.
        variables::update(cx, |sets| {
            sets.globals.push(Variable {
                key: "BASE_URL".into(),
                value: "https://api.example.com".into(),
                secret: false,
                enabled: true,
                description: String::new(),
            });
        });
    });
    visual_cx.run_until_parked();

    assert!(!dir.path().join(FALLBACK_KEYFILE_NAME).exists());
    let layout = visual_cx.update(|_, cx| workspaces::active_layout(cx).unwrap());
    assert!(!layout.secrets_local_path().exists());

    // Creating a new workspace before generating an identity also avoids touching the keystore.
    visual_cx.update(|window, cx| {
        workspaces::create_managed("Local Sandbox", None, ws.clone(), window, cx).unwrap();
    });
    visual_cx.run_until_parked();
    assert!(!dir.path().join(FALLBACK_KEYFILE_NAME).exists());

    // Explicit identity initialization generates keys and caches public info on disk.
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_flag = done.clone();
    visual_cx.update(|_, cx| {
        workspaces::initialize_personal_identity(cx, move |res, _| {
            assert!(res.is_ok());
            done_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    });
    visual_cx.run_until_parked();
    assert!(done.load(std::sync::atomic::Ordering::SeqCst));
    assert!(dir.path().join(FALLBACK_KEYFILE_NAME).is_file());
    assert!(dir.path().join(IDENTITY_PUBLIC_FILE).is_file());

    // Subsequent workspace creation silently signs using the already-initialized local identity.
    visual_cx.update(|window, cx| {
        assert!(workspaces::personal_kem_public_info(cx).is_some());
        assert!(workspaces::personal_admin_public_info(cx).is_some());
        workspaces::create_managed("Signed Workspace", None, ws.clone(), window, cx).unwrap();
    });
    visual_cx.run_until_parked();
    visual_cx.update(|_, cx| {
        assert_eq!(
            workspaces::handle(cx).unwrap().policy_verification,
            PolicyVerification::Valid
        );
    });
}

#[gpui_kit::test]
fn locked_local_vault_is_never_clobbered_when_master_key_is_missing(cx: &mut TestAppContext) {
    use crate::state::workspaces::{self, VaultUnlockState};
    use getcat_core::crypto::random_bytes;
    use getcat_core::crypto::vault::LocalSecrets;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();

    // First initialize workspace layout so we know where `secrets.enc` lives.
    let first = workspaces::open_initial(dir.path().to_path_buf(), false);
    let active = first.handle.registry.active().unwrap().clone();
    let layout = active.layout(dir.path());
    drop(first);

    // Plant an existing `secrets.enc` encrypted with a key not present in `.keystore.local.json`
    // (simulating a vault previously encrypted with an OS keychain master key).
    let external_master = random_bytes::<32>().unwrap();
    let mut original = LocalSecrets::default();
    original.set_global("EXISTING_TOKEN", "keep-me-safe");
    original
        .save_encrypted(&layout.secrets_local_path(), &external_master)
        .unwrap();
    let original_ciphertext = std::fs::read(layout.secrets_local_path()).unwrap();

    // Reopening with OS keychain disabled marks the vault Locked without touching OS keychain.
    let initial = workspaces::open_initial(dir.path().to_path_buf(), true);
    assert_eq!(initial.handle.local_vault_state, VaultUnlockState::Locked);

    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    // Attempting to save a new secret while the vault is locked must NOT overwrite `secrets.enc`.
    cx.update(|cx| {
        assert!(workspaces::has_locked_vaults(cx));
        let imported = workspaces::import_dotenv(cx, None, "NEW_SECRET=abc\n");
        assert_eq!(imported, 1);
    });
    cx.run_until_parked();

    let after_ciphertext = std::fs::read(layout.secrets_local_path()).unwrap();
    assert_eq!(after_ciphertext, original_ciphertext);
    let decrypted =
        LocalSecrets::load_encrypted(&layout.secrets_local_path(), &external_master).unwrap();
    assert_eq!(decrypted.get_global("EXISTING_TOKEN"), Some("keep-me-safe"));
}

#[gpui_kit::test]
fn settings_reset_preserves_use_os_keychain_choice(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        crate::state::settings::install(cx, None);
        crate::state::settings::update(cx, |s| {
            s.use_os_keychain = true;
            s.editor_font_size = 18;
        });
        assert!(crate::state::settings::current(cx).use_os_keychain);

        crate::state::settings::reset(cx);
        assert_eq!(crate::state::settings::current(cx).editor_font_size, 13);
        assert!(crate::state::settings::current(cx).use_os_keychain);
    });
}

#[gpui_kit::test]
fn workspace_detail_operations_work_directly_on_inactive_workspaces_and_passphrase_mode(
    cx: &mut TestAppContext,
) {
    use crate::state::workspaces;
    use getcat_core::crypto::AdminSigningKeyPair;
    use getcat_core::crypto::vault::TeamSecretEntry;
    use getcat_core::sync::{
        S3ProviderPreset, S3SyncConfig, SyncConfig, SyncCredentials, SyncTriggerMode,
    };
    use getcat_core::workspace::{
        CreateWorkspaceOptions, PolicyVerification, UserWorkspaceRole, WorkspaceEncryptionMode,
        WorkspaceRequestDefaults,
    };

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = workspaces::open_initial(dir.path().to_path_buf(), false);
    let default_id = initial.handle.registry.active().unwrap().local_state_id;
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    // Create a Passphrase-encrypted workspace WITHOUT switching away from Default.
    let pass_entry = visual_cx.update(|window, cx| {
        let opts = CreateWorkspaceOptions {
            name: "OSS Partner".into(),
            description: "Shared via Aliyun OSS".into(),
            color: Some("#10B981".into()),
            creator_label: "Alice".into(),
            encryption_mode: WorkspaceEncryptionMode::Passphrase,
            passphrase: Some("team-secret-pass".into()),
        };
        workspaces::create_workspace_with_options(opts, None, None, false, ws.clone(), window, cx)
            .unwrap()
    });
    visual_cx.run_until_parked();

    visual_cx.update(|_, cx| {
        // Active workspace is still Default!
        assert_eq!(
            workspaces::active_entry(cx).unwrap().local_state_id,
            default_id
        );

        // Inspect & mutate the INACTIVE workspace directly from Details.
        let detail = workspaces::inspect_entry_detail(cx, pass_entry.local_state_id).unwrap();
        assert!(!detail.is_active);
        assert_eq!(
            detail.snapshot.encryption_mode,
            WorkspaceEncryptionMode::Passphrase
        );
        assert!(detail.has_saved_passphrase);

        // 1. Update overview metadata on inactive workspace.
        workspaces::update_workspace_overview(
            pass_entry.local_state_id,
            "OSS Partner v2",
            "Updated description",
            Some("#F59E0B".into()),
            cx,
        )
        .unwrap();

        // 2. Add & remove encrypted team secret in Passphrase mode on inactive workspace.
        workspaces::upsert_workspace_team_secret(
            pass_entry.local_state_id,
            None,
            TeamSecretEntry {
                key: "PARTNER_KEY".into(),
                value: "super-secret".into(),
                allowed_hosts: vec!["*.partner.dev".into()],
                conceal_in_ui: true,
                description: String::new(),
            },
            cx,
        )
        .unwrap();
        let detail_with_secret =
            workspaces::inspect_entry_detail(cx, pass_entry.local_state_id).unwrap();
        assert_eq!(detail_with_secret.team_secrets.globals.len(), 1);
        assert_eq!(
            detail_with_secret.team_secrets.globals[0].key,
            "PARTNER_KEY"
        );
        assert!(
            workspaces::remove_workspace_team_secret(
                pass_entry.local_state_id,
                None,
                "PARTNER_KEY",
                cx
            )
            .unwrap()
        );

        // 3. Configure Aliyun OSS sync (virtual-hosted style path_style = false) on inactive workspace,
        //    then update prefix with creds = None and verify saved credentials remain intact.
        let oss_cfg = SyncConfig::S3(S3SyncConfig {
            provider_preset: S3ProviderPreset::AliyunOss,
            endpoint: "https://oss-cn-hangzhou.aliyuncs.com".into(),
            bucket: "team-api-bucket".into(),
            prefix: "getcat/v1".into(),
            region: "oss-cn-hangzhou".into(),
            path_style: false,
            e2ee: true,
            read_only: false,
            trigger: SyncTriggerMode::Auto { interval_secs: 300 },
        });
        workspaces::configure_workspace_remote_sync(
            pass_entry.local_state_id,
            oss_cfg,
            Some(SyncCredentials::S3 {
                access_key: "LTAI-TEST".into(),
                secret_key: "SECRET-TEST".into(),
                session_token: String::new(),
            }),
            cx,
        )
        .unwrap();

        let oss_cfg_v2 = SyncConfig::S3(S3SyncConfig {
            provider_preset: S3ProviderPreset::AliyunOss,
            endpoint: "https://oss-cn-hangzhou.aliyuncs.com".into(),
            bucket: "team-api-bucket".into(),
            prefix: "getcat/v2".into(),
            region: "oss-cn-hangzhou".into(),
            path_style: false,
            e2ee: true,
            read_only: false,
            trigger: SyncTriggerMode::Manual,
        });
        workspaces::configure_workspace_remote_sync(
            pass_entry.local_state_id,
            oss_cfg_v2,
            None,
            cx,
        )
        .unwrap();
        let tpl = workspaces::export_workspace_sync_template(pass_entry.local_state_id, cx)
            .expect("template should export");
        assert!(tpl.contains("oss-cn-hangzhou"));
        assert!(!tpl.contains("SECRET-TEST"));
        assert!(
            workspaces::inspect_entry_detail(cx, pass_entry.local_state_id)
                .unwrap()
                .has_saved_sync_creds
        );

        // 4. Shared defaults & local overrides on inactive workspace must NOT alter active Default.
        workspaces::update_workspace_shared_defaults(
            pass_entry.local_state_id,
            WorkspaceRequestDefaults {
                timeout_secs: Some(45),
                follow_redirects: Some(false),
                max_redirects: Some(5),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
        workspaces::update_workspace_overrides(
            pass_entry.local_state_id,
            |o| o.verify_tls = Some(false),
            cx,
        );
        assert!(workspaces::effective_request_settings(cx).verify_tls);

        // 5. Switch inactive workspace to PostQuantumTeam and add a backup admin.
        workspaces::set_workspace_encryption_mode(
            pass_entry.local_state_id,
            WorkspaceEncryptionMode::PostQuantumTeam,
            None,
            cx,
        )
        .unwrap();
        let backup = AdminSigningKeyPair::generate().unwrap();
        let backup_id = workspaces::add_workspace_admin(
            pass_entry.local_state_id,
            "Bob Backup",
            &backup.public_key_b64(),
            cx,
        )
        .unwrap();
        let snap = workspaces::inspect_entry_detail(cx, pass_entry.local_state_id).unwrap();
        assert_eq!(snap.snapshot.policy_verification, PolicyVerification::Valid);
        assert_eq!(snap.snapshot.user_role, UserWorkspaceRole::Admin);
        assert_eq!(
            snap.snapshot
                .meta
                .as_ref()
                .unwrap()
                .security_policy
                .admins
                .len(),
            2
        );
        assert!(
            workspaces::remove_workspace_admin(pass_entry.local_state_id, backup_id, cx).unwrap()
        );

        // 6. Disconnect remote sync cleans credentials cleanly.
        workspaces::disconnect_workspace_remote_sync(pass_entry.local_state_id, cx).unwrap();
        assert!(
            !workspaces::inspect_entry_detail(cx, pass_entry.local_state_id)
                .unwrap()
                .has_saved_sync_creds
        );
    });
}

#[gpui_kit::test]
fn scripts_tab_draws_and_draft_round_trips(cx: &mut TestAppContext) {
    let (tab, cx) = tab_in_root_window(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.request_section = RequestSection::Scripts;
            t.pre_script_enabled = true;
            t.post_script_enabled = false;
            let pre_ed = t.ensure_pre_script_editor(window, cx);
            pre_ed.update(cx, |e, cx| {
                e.set_value("request.setHeader('A', '1');", window, cx)
            });
            let post_ed = t.ensure_post_script_editor(window, cx);
            post_ed.update(cx, |e, cx| e.set_value("test('ok', () => {});", window, cx));
            let draft = t.draft(cx);
            assert!(draft.pre_script.enabled);
            assert_eq!(draft.pre_script.code, "request.setHeader('A', '1');");
            assert!(!draft.post_script.enabled);
            assert_eq!(draft.post_script.code, "test('ok', () => {});");

            t.load_draft(&RequestDraft::default(), window, cx);
            assert!(t.pre_script_enabled);
            assert!(
                t.pre_script_editor
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .text()
                    .to_string()
                    .is_empty()
            );

            t.load_draft(&draft, window, cx);
            assert!(!t.post_script_enabled);
            assert_eq!(
                t.pre_script_editor
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .text()
                    .to_string(),
                "request.setHeader('A', '1');"
            );
        })
    });
    draw_tab(&tab, cx);
    cx.update(|_window, cx| {
        tab.update(cx, |t, cx| {
            t.script_phase = crate::state::request_tab::ScriptPhase::Post;
            cx.notify();
        })
    });
    draw_tab(&tab, cx);
}

#[gpui_kit::test]
fn send_runs_pre_and_post_scripts_off_ui_thread_and_populates_ops_report(cx: &mut TestAppContext) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (hdr_tx, hdr_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let mut req_bytes = Vec::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                req_bytes.extend_from_slice(&buf[..n]);
                if req_bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = hdr_tx.send(String::from_utf8_lossy(&req_bytes).into_owned());
            let body = br#"{"token":"from-script-resp"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_script_enabled = true;
            let pre_ed = t.ensure_pre_script_editor(window, cx);
            pre_ed.update(cx, |e, cx| {
                e.set_value(
                    "request.setHeader('X-Pre-Sig', crypto.sha256('hello')); console.log('pre-ran');",
                    window,
                    cx,
                )
            });
            t.post_script_enabled = true;
            let post_ed = t.ensure_post_script_editor(window, cx);
            post_ed.update(cx, |e, cx| {
                e.set_value(
                    r#"
                    test("token matches", () => {
                        const j = response.json();
                        expect(j.token).toBe("from-script-resp");
                        globals.set("gpui_tok", j.token);
                        console.log("post-ran");
                    });
                    "#,
                    window,
                    cx,
                )
            });
        })
    });

    set_url_and_send(&tab, &format!("http://{addr}/"), cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });

    let raw_req = hdr_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("server received request");
    let expected_sig = getcat_core::script::crypto::sha256_digest(
        b"hello",
        getcat_core::script::crypto::DigestEncoding::Hex,
    );
    assert!(
        raw_req
            .to_ascii_lowercase()
            .contains(&format!("x-pre-sig: {expected_sig}")),
        "{raw_req}"
    );

    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.response.is_done(), "{:?}", t.response.error());
        let ops = t.ops_report().expect("ops report present");
        assert_eq!(ops.passed(), 1);
        assert_eq!(ops.total(), 1);
        assert_eq!(ops.pre_scripts[0].logs[0].message, "pre-ran");
        assert_eq!(ops.post.script_outcomes[0].logs[0].message, "post-ran");
        assert!(
            variables::variables(app)
                .globals
                .iter()
                .any(|v| v.key == "gpui_tok" && v.value == "from-script-resp")
        );
    });
}

#[gpui_kit::test]
fn pre_script_failure_leaves_variables_untouched_and_reports_error(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_script_enabled = true;
            let pre_ed = t.ensure_pre_script_editor(window, cx);
            pre_ed.update(cx, |e, cx| {
                e.set_value(
                    "globals.set('should_not_commit', '1'); throw new Error('bad sig');",
                    window,
                    cx,
                )
            });
        })
    });

    set_url_and_send(&tab, "http://127.0.0.1:1/", cx);
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });

    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            matches!(t.response.error(), Some(RequestError::PreScript(msg)) if msg.contains("bad sig")),
            "{:?}",
            t.response.error()
        );
        assert!(
            !variables::variables(app)
                .globals
                .iter()
                .any(|v| v.key == "should_not_commit")
        );
        let ops = t.ops_report().expect("failed pre-script still surfaces ops report");
        assert!(ops.pre_scripts[0].error.is_some());
    });
}

#[gpui_kit::test]
fn insert_script_snippet_appends_and_enables_empty_slot(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);

    let first_pre =
        crate::script_snippets::snippets_for(crate::state::request_tab::ScriptPhase::Pre)
            .next()
            .unwrap()
            .code;
    let second_pre =
        crate::script_snippets::snippets_for(crate::state::request_tab::ScriptPhase::Pre)
            .nth(1)
            .unwrap()
            .code;
    let first_post =
        crate::script_snippets::snippets_for(crate::state::request_tab::ScriptPhase::Post)
            .next()
            .unwrap()
            .code;

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.pre_script_enabled = false;
            t.dirty = false;
            t.insert_script_snippet(
                crate::state::request_tab::ScriptPhase::Pre,
                first_pre,
                window,
                cx,
            );
            assert!(t.pre_script_enabled);
            assert!(t.dirty);
            assert_eq!(
                t.pre_script_editor
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .text()
                    .to_string(),
                first_pre
            );

            t.insert_script_snippet(
                crate::state::request_tab::ScriptPhase::Pre,
                second_pre,
                window,
                cx,
            );
            assert_eq!(
                t.pre_script_editor
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .text()
                    .to_string(),
                format!("{first_pre}\n\n{second_pre}")
            );

            t.post_script_enabled = false;
            let post_ed = t.ensure_post_script_editor(window, cx);
            post_ed.update(cx, |e, cx| e.set_value("// existing", window, cx));
            t.insert_script_snippet(
                crate::state::request_tab::ScriptPhase::Post,
                first_post,
                window,
                cx,
            );
            assert!(!t.post_script_enabled);
            assert_eq!(
                t.post_script_editor
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .text()
                    .to_string(),
                format!("// existing\n\n{first_post}")
            );
        });
    });
}

#[gpui_kit::test]
fn titlebar_workspace_switcher_is_clickable_and_center_stays_draggable(cx: &mut TestAppContext) {
    use getcat_core::model::RenderMode;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = crate::state::workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (_ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();
    draw_window(visual_cx);

    let switcher_bounds = visual_cx
        .debug_bounds("titlebar-workspace-switcher")
        .expect("titlebar workspace switcher must render");
    let title_bounds = visual_cx
        .debug_bounds("titlebar-drag-title")
        .expect("titlebar center title must render");
    assert!(
        switcher_bounds.size.width > px(0.) && switcher_bounds.size.height > px(0.),
        "switcher must have non-zero size: {:?}",
        switcher_bounds.size
    );
    assert!(
        switcher_bounds.right() <= title_bounds.left() + px(1.),
        "switcher ({switcher_bounds:?}) must not overlap center title ({title_bounds:?})"
    );
    let viewport_mid_x = visual_cx.update(|window, _| window.viewport_size().width / 2.0);
    assert!(
        (title_bounds.center().x - viewport_mid_x).abs() <= px(2.),
        "title ({:?}) must stay horizontally centered around viewport mid ({:?})",
        title_bounds.center().x,
        viewport_mid_x
    );

    // Clicking the workspace switcher with slight pointer drift opens the dropdown cleanly.
    let at = switcher_bounds.center();
    let drift = point(at.x + px(1.), at.y);
    visual_cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    visual_cx.simulate_mouse_move(drift, Some(MouseButton::Left), Modifiers::none());
    visual_cx.simulate_mouse_up(drift, MouseButton::Left, Modifiers::none());
    draw_window(visual_cx);

    // Verify RenderMode updates and resets cleanly through settings state.
    visual_cx.update(|_, cx| {
        assert_eq!(
            crate::state::settings::current(cx).render_mode,
            RenderMode::Default
        );
        crate::state::settings::update(cx, |s| s.render_mode = RenderMode::Quality);
        assert_eq!(
            crate::state::settings::current(cx).render_mode,
            RenderMode::Quality
        );
        crate::state::settings::reset(cx);
        assert_eq!(
            crate::state::settings::current(cx).render_mode,
            RenderMode::Default
        );
    });
}

#[gpui_kit::test]
fn tab_title_metadata_distinguishes_url_and_named_tabs(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());

    cx.read(|app| {
        let t = tab.read(app);
        assert!(!t.is_url_derived_title(app));
        assert_eq!(t.tab_tooltip(app).as_ref(), "New request");
    });

    change_url(&tab, "https://", cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert!(!t.is_url_derived_title(app));
        assert_eq!(t.tab_tooltip(app).as_ref(), "New request");
    });

    let long_url = "{{API_ENDPOINT}}/v1/projects/{{GOOGLE_CLOUD_PROJECT}}/locations/{{GOOGLE_CLOUD_LOCATION}}/publishers/google/models/{{MODEL_ID}}:generateContent";
    change_url(&tab, long_url, cx);
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.is_url_derived_title(app));
        assert_eq!(t.tab_tooltip(app).as_ref(), long_url);
    });

    cx.update(|_, cx| {
        ws.update(cx, |w, cx| w.rename_tab(&tab, "Vertex Generate", cx));
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(!t.is_url_derived_title(app));
        assert_eq!(t.tab_tooltip(app).as_ref(), "Vertex Generate");
    });
}

#[gpui_kit::test]
fn titlebar_long_url_never_overflows_window_or_overlaps_controls(cx: &mut TestAppContext) {
    use gpui_kit::component::h_flex;
    use gpui_kit::{InteractiveElement, ParentElement, Styled, div};

    let long_url = "{{API_ENDPOINT}}/v1/projects/{{GOOGLE_CLOUD_PROJECT}}/locations/{{GOOGLE_CLOUD_LOCATION}}/publishers/google/models/{{MODEL_ID}}:generateContent";

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = crate::state::workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    let tab = visual_cx.read(|app| ws.read(app).active_tab());
    visual_cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.url
                .update(cx, |input, cx| input.set_value(long_url, window, cx));
        });
        window.blur(cx);
    });
    visual_cx.run_until_parked();

    // Check default viewport width first (title stays centered and inside bounds).
    draw_window(visual_cx);
    let default_w = visual_cx.update(|window, _| window.viewport_size().width);
    let inner = visual_cx
        .debug_bounds("titlebar-inner")
        .expect("titlebar-inner must render");
    let switcher = visual_cx
        .debug_bounds("titlebar-workspace-switcher")
        .expect("titlebar workspace switcher must render");
    let title = visual_cx
        .debug_bounds("titlebar-drag-title")
        .expect("titlebar-drag-title must render");
    assert!(
        inner.right() <= default_w + px(1.),
        "titlebar-inner ({inner:?}) overflowed default viewport width {default_w:?}"
    );
    assert!(
        switcher.right() <= title.left() + px(1.),
        "switcher ({switcher:?}) overlapped title ({title:?}) at default width {default_w:?}"
    );
    assert!(
        title.size.width <= default_w * 0.5,
        "title ({:?}) exceeded 50% of default width {default_w:?}",
        title.size.width
    );
    assert!(
        (title.center().x - default_w / 2.0).abs() <= px(2.),
        "title ({:?}) drifted from center ({:?}) at default width {default_w:?}",
        title.center().x,
        default_w / 2.0
    );

    // Check narrow 800px window directly inside Workspace via real viewport resize.
    visual_cx.simulate_resize(size(px(800.), px(600.)));
    draw_window(visual_cx);
    let inner_n = visual_cx
        .debug_bounds("titlebar-inner")
        .expect("narrow titlebar-inner must render");
    let switcher_n = visual_cx
        .debug_bounds("titlebar-workspace-switcher")
        .expect("narrow titlebar workspace switcher must render");
    let title_n = visual_cx
        .debug_bounds("titlebar-drag-title")
        .expect("narrow titlebar-drag-title must render");

    // Check Windows simulation in a standalone Render view so cx.listener() has a current_view.
    struct SimWindowsTitleBar(Entity<Workspace>);
    impl gpui_kit::Render for SimWindowsTitleBar {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            cx: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            let content = self.0.update(cx, |w, cx| {
                w.render_title_bar_content(px(90.), px(0.), cx)
                    .into_any_element()
            });
            h_flex()
                .w(px(800.))
                .h(px(34.))
                .pl(px(12.))
                .items_center()
                .child(
                    // Mirrors gpui-component TitleBar's #bar container (no min_w_0 / overflow_hidden).
                    h_flex()
                        .h_full()
                        .justify_between()
                        .flex_shrink_0()
                        .flex_1()
                        .child(content),
                )
                .child(
                    div()
                        .debug_selector(|| "sim-window-controls".into())
                        .flex_shrink_0()
                        .w(px(102.))
                        .h_full(),
                )
        }
    }
    let (_sim, sim_cx) = cx.add_window_view(|_, _| SimWindowsTitleBar(ws.clone()));
    sim_cx.simulate_resize(size(px(800.), px(34.)));
    draw_window(sim_cx);
    let sim_inner = sim_cx
        .debug_bounds("titlebar-inner")
        .expect("sim titlebar-inner must render");
    let sim_switcher = sim_cx
        .debug_bounds("titlebar-workspace-switcher")
        .expect("sim titlebar workspace switcher must render");
    let sim_title = sim_cx
        .debug_bounds("titlebar-drag-title")
        .expect("sim titlebar-drag-title must render");
    let sim_controls = sim_cx
        .debug_bounds("sim-window-controls")
        .expect("sim-window-controls must render");
    assert!(
        inner_n.right() <= px(800.) + px(1.),
        "titlebar-inner ({inner_n:?}) overflowed 800px viewport"
    );
    assert!(
        switcher_n.right() <= title_n.left() + px(1.),
        "switcher ({switcher_n:?}) overlapped title ({title_n:?}) at 800px"
    );
    assert!(
        title_n.size.width <= px(400.),
        "title ({:?}) exceeded 50% of 800px width",
        title_n.size.width
    );
    assert!(
        sim_switcher.size.width > px(0.),
        "sim workspace switcher collapsed to zero width"
    );
    assert!(
        sim_switcher.right() <= sim_title.left() + px(1.),
        "sim switcher ({sim_switcher:?}) overlapped title ({sim_title:?}) at 800px"
    );
    assert!(
        sim_inner.right() <= px(800.) - px(102.) + px(1.),
        "sim titlebar-inner ({sim_inner:?}) encroached on 102px window controls"
    );
    assert!(
        (sim_title.center().x - px(400.)).abs() <= px(2.),
        "sim title ({:?}) drifted from 800px window center (400px)",
        sim_title.center().x
    );
    assert!(
        sim_controls.size.width >= px(101.),
        "window controls collapsed: {:?}",
        sim_controls.size.width
    );
    assert!(
        sim_controls.right() <= px(800.) + px(1.),
        "Windows controls ({sim_controls:?}) were pushed past 800px window right edge"
    );
}

#[gpui_kit::test]
fn workspace_overview_preserves_tabs_and_renders_across_themes(cx: &mut TestAppContext) {
    use crate::state::workspace::MainViewMode;
    use getcat_core::folders::Folder;
    use getcat_core::model::{Environment, Variable};
    use gpui_kit::component::{Theme, ThemeMode};

    cx.executor().allow_parking();
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    cx.update(|window, cx| {
        ws.update(cx, |w, cx| w.new_tab(window, cx));
    });

    let mut folder_id = Ulid::generate();
    let mut child_id = Ulid::generate();
    let mut saved_id = Ulid::generate();
    cx.update(|window, cx| {
        collections::update(cx, |cols| {
            let root = Folder::new("Orders", None);
            folder_id = root.id;
            let child = Folder::new("Checkout", Some(root.id));
            child_id = child.id;
            cols.folders.push(root);
            cols.folders.push(child);
        });
        variables::update(cx, |sets| {
            let mut staging = Environment::new("Staging");
            staging
                .variables
                .push(Variable::new("BASE_URL", "https://stg.test"));
            sets.active_environment = Some(staging.id);
            sets.environments.push(staging);
            sets.globals.push(Variable::new("TOKEN", "abc"));
        });
        let tab = ws.read(cx).active_tab();
        tab.update(cx, |t, cx| {
            t.load_draft(
                &RequestDraft {
                    url: "https://api.test/orders".into(),
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        ws.update(cx, |w, cx| {
            w.finish_save(tab, "Create Order".into(), Some(child_id), cx);
            saved_id = w.saved()[0].id;
            w.toggle_workspace_overview(cx);
            assert_eq!(w.main_view(), MainViewMode::WorkspaceOverview);
        });
    });

    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        cx.update(|_, cx| Theme::change(mode, None, cx));
        draw_window(cx);
        let bounds = cx
            .debug_bounds("workspace-overview-page")
            .expect("workspace overview page must render");
        assert!(
            bounds.size.width > px(0.) && bounds.size.height > px(0.),
            "overview bounds collapsed in {mode:?}: {:?}",
            bounds.size
        );
    }

    // Open tabs remain intact while viewing overview, and reveal_folder_in_sidebar expands chain.
    cx.update(|window, cx| {
        ws.update(cx, |w, cx| {
            assert_eq!(w.tab_count(), 2);
            w.reveal_folder_in_sidebar(child_id, cx);
            assert!(!w.sidebar_collapsed());
            assert_eq!(w.sidebar_section(), SidebarSection::Saved);
            assert!(w.is_folder_expanded(folder_id));
            assert!(w.is_folder_expanded(child_id));

            // Opening a saved request immediately returns to Requests mode.
            w.open_saved(saved_id, window, cx);
            assert_eq!(w.main_view(), MainViewMode::Requests);
            assert_eq!(w.tab_count(), 2);

            // Re-entering overview and opening a new tab also returns to Requests mode.
            w.open_workspace_overview(cx);
            assert_eq!(w.main_view(), MainViewMode::WorkspaceOverview);
            w.new_tab(window, cx);
            assert_eq!(w.main_view(), MainViewMode::Requests);
            assert_eq!(w.tab_count(), 3);
        });
    });
}

#[gpui_kit::test]
fn non_pq_workspaces_do_not_attach_admins_even_when_identity_exists(cx: &mut TestAppContext) {
    use crate::state::workspaces;
    use getcat_core::workspace::{
        CreateWorkspaceOptions, UserWorkspaceRole, WorkspaceEncryptionMode,
    };

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    visual_cx.update(|window, cx| {
        // Create a PostQuantumTeam workspace first so personal device identity is initialized.
        let pq_opts = CreateWorkspaceOptions {
            name: "Shared PQ".into(),
            encryption_mode: WorkspaceEncryptionMode::PostQuantumTeam,
            ..Default::default()
        };
        let pq_entry = workspaces::create_workspace_with_options(
            pq_opts,
            None,
            None,
            false,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
        let pq_detail = workspaces::inspect_entry_detail(cx, pq_entry.local_state_id).unwrap();
        assert_eq!(
            pq_detail
                .snapshot
                .meta
                .as_ref()
                .unwrap()
                .security_policy
                .admins[0]
                .label,
            "admin"
        );
        assert_eq!(pq_detail.snapshot.user_role, UserWorkspaceRole::Admin);

        // Now create Plaintext and LocalOnly workspaces; neither should attach admins.
        for (name, mode) in [
            ("Local Plain", WorkspaceEncryptionMode::Plaintext),
            ("Local Encrypted", WorkspaceEncryptionMode::LocalOnly),
        ] {
            let opts = CreateWorkspaceOptions {
                name: name.into(),
                encryption_mode: mode,
                ..Default::default()
            };
            let entry = workspaces::create_workspace_with_options(
                opts,
                None,
                None,
                false,
                ws.clone(),
                window,
                cx,
            )
            .unwrap();
            let detail = workspaces::inspect_entry_detail(cx, entry.local_state_id).unwrap();
            let meta = detail.snapshot.meta.as_ref().unwrap();
            assert!(
                meta.security_policy.admins.is_empty(),
                "{name} should have no admins"
            );
            assert_eq!(detail.snapshot.user_role, UserWorkspaceRole::LocalOwner);
        }
    });
}

#[gpui_kit::test]
fn workspace_export_and_import_archive_roundtrip_via_handle(cx: &mut TestAppContext) {
    use crate::state::workspaces;
    use getcat_core::export::archive::{
        ImportArchiveOptions, InspectedArchive, WorkspaceArchiveOptions,
    };
    use getcat_core::workspace::{
        CreateWorkspaceOptions, DuplicateStrategy, MigrationTarget, WorkspaceEncryptionMode,
        WorkspaceStorage, WorkspaceSyncConfig,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let app_root = dir.path().join("app");
    let initial = workspaces::open_initial(app_root, false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    let created_id = visual_cx.update(|window, cx| {
        let entry = workspaces::create_workspace_with_options(
            CreateWorkspaceOptions {
                name: "Export Source".into(),
                encryption_mode: WorkspaceEncryptionMode::Plaintext,
                ..Default::default()
            },
            None,
            None,
            true,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
        entry.local_state_id
    });
    wait_until(visual_cx, |cx| {
        cx.read(|app| {
            let h = workspaces::handle(app).unwrap();
            !h.switching && h.registry.active_workspace_id == Some(created_id)
        })
    });

    visual_cx.update(|window, cx| {
        variables::update(cx, |sets| {
            let mut env = Environment::new("prod");
            let mut sec = Variable::new("API_SECRET", "plain-leak-value");
            sec.secret = true;
            env.variables.push(sec);
            sets.environments.push(env);
        });
        let tab = ws.read(cx).active_tab();
        tab.update(cx, |t, cx| {
            t.load_draft(
                &RequestDraft {
                    url: "https://api.export.test/v1".into(),
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        ws.update(cx, |w, cx| w.finish_save(tab, "ExportReq".into(), None, cx));
    });

    let zip_path = dir.path().join("workspace-export.zip");
    let export_done: Rc<RefCell<Option<Result<usize, String>>>> = Rc::new(RefCell::new(None));
    let export_done_cb = export_done.clone();
    let zip_path_arg = zip_path.clone();
    visual_cx.update(|_, cx| {
        workspaces::export_workspace_archive(
            created_id,
            WorkspaceArchiveOptions::default(),
            zip_path_arg,
            ws.clone(),
            cx,
            move |res, _| {
                *export_done_cb.borrow_mut() = Some(res.map(|r| r.stripped_secret_count));
            },
        );
    });
    wait_until(visual_cx, |_| export_done.borrow().is_some());
    assert_eq!(export_done.borrow().as_ref().unwrap(), &Ok(1));

    let insp_done: Rc<RefCell<Option<Result<InspectedArchive, String>>>> =
        Rc::new(RefCell::new(None));
    let insp_cb = insp_done.clone();
    visual_cx.update(|_, cx| {
        workspaces::inspect_archive_file(zip_path.clone(), None, cx, move |res, _| {
            *insp_cb.borrow_mut() = Some(res);
        });
    });
    wait_until(visual_cx, |_| insp_done.borrow().is_some());
    let inspected = insp_done
        .borrow()
        .as_ref()
        .unwrap()
        .as_ref()
        .unwrap()
        .clone();
    assert_eq!(inspected.request_count, 1);
    assert_eq!(inspected.environment_count, 1);

    let git_repo = dir.path().join("team-repo");
    std::fs::create_dir_all(git_repo.join(".git")).unwrap();
    let target_dir = git_repo.join(".getcat");

    let import_done: Rc<RefCell<Option<Result<Ulid, String>>>> = Rc::new(RefCell::new(None));
    let import_cb = import_done.clone();
    visual_cx.update(|window, cx| {
        workspaces::import_workspace_from_archive(
            ImportArchiveOptions {
                archive_path: zip_path,
                archive_passphrase: None,
                local_secrets_passphrase: None,
                target: MigrationTarget::External(target_dir.clone()),
                display_name: Some("Imported Copy".into()),
                color: None,
                restore_local_backup: false,
                duplicate_strategy: DuplicateStrategy::OpenAsIndependentCopy,
                read_only: false,
            },
            ws.clone(),
            window,
            cx,
            move |res, _| {
                *import_cb.borrow_mut() = Some(res.map(|e| e.local_state_id));
            },
        );
    });
    wait_until(visual_cx, |_| import_done.borrow().is_some());
    let imported_id = *import_done.borrow().as_ref().unwrap().as_ref().unwrap();
    wait_until(visual_cx, |cx| {
        cx.read(|app| {
            let h = workspaces::handle(app).unwrap();
            !h.switching && h.registry.active_workspace_id == Some(imported_id)
        })
    });

    visual_cx.read(|app| {
        let h = workspaces::handle(app).unwrap();
        let entry = h.registry.get(imported_id).unwrap();
        assert_eq!(entry.sync, WorkspaceSyncConfig::GitWatch);
        assert!(matches!(entry.storage, WorkspaceStorage::External { .. }));
        assert_eq!(ws.read(app).saved().len(), 1);
        assert!(
            variables::variables(app).environments[0].variables[0]
                .value
                .is_empty()
        );
    });
}

#[gpui_kit::test]
fn workspace_guided_migration_updates_registry_encryption_and_switches_layout(
    cx: &mut TestAppContext,
) {
    use crate::state::workspaces;
    use getcat_core::workspace::{
        CreateWorkspaceOptions, MigrationMode, MigrationOptions, MigrationPreflight,
        MigrationReport, MigrationTarget, PolicyVerification, SecretMigrationPolicy,
        WorkspaceEncryptionMode, WorkspaceStorage, WorkspaceSyncConfig,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let app_root = dir.path().join("app");
    let initial = workspaces::open_initial(app_root, false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    let src_id = visual_cx.update(|window, cx| {
        workspaces::create_workspace_with_options(
            CreateWorkspaceOptions {
                name: "Local Scratch".into(),
                encryption_mode: WorkspaceEncryptionMode::Plaintext,
                ..Default::default()
            },
            None,
            None,
            true,
            ws.clone(),
            window,
            cx,
        )
        .unwrap()
        .local_state_id
    });
    wait_until(visual_cx, |cx| {
        cx.read(|app| {
            let h = workspaces::handle(app).unwrap();
            !h.switching && h.registry.active_workspace_id == Some(src_id)
        })
    });

    visual_cx.update(|_, cx| {
        variables::update(cx, |sets| {
            let mut sec = Variable::new("TEAM_API_KEY", "sk-promoted-999");
            sec.secret = true;
            sets.globals.push(sec);
        });
    });

    let git_repo = dir.path().join("shared-repo");
    std::fs::create_dir_all(git_repo.join(".git")).unwrap();
    std::fs::write(git_repo.join(".git/HEAD"), "ref: refs/heads/develop\n").unwrap();
    let target_dir = git_repo.join(".getcat");

    let pf_done: Rc<RefCell<Option<Result<MigrationPreflight, String>>>> =
        Rc::new(RefCell::new(None));
    let pf_cb = pf_done.clone();
    visual_cx.update(|_, cx| {
        workspaces::preflight_workspace_migration(
            src_id,
            MigrationTarget::External(target_dir.clone()),
            ws.clone(),
            cx,
            move |res, _| {
                *pf_cb.borrow_mut() = Some(res);
            },
        );
    });
    wait_until(visual_cx, |_| pf_done.borrow().is_some());
    let pf = pf_done.borrow().as_ref().unwrap().as_ref().unwrap().clone();
    assert!(pf.is_git_repo);
    assert_eq!(pf.git_branch.as_deref(), Some("develop"));
    assert_eq!(pf.plaintext_secret_count, 1);

    let mig_done: Rc<RefCell<Option<Result<MigrationReport, String>>>> =
        Rc::new(RefCell::new(None));
    let mig_cb = mig_done.clone();
    visual_cx.update(|window, cx| {
        workspaces::migrate_workspace_with_options(
            src_id,
            MigrationOptions {
                target: MigrationTarget::External(target_dir.clone()),
                mode: MigrationMode::MoveAndSwitch,
                target_encryption_mode: WorkspaceEncryptionMode::PostQuantumTeam,
                creator_label: "Alice".into(),
                passphrase: None,
                initial_recipients: vec![],
                secret_policy: SecretMigrationPolicy::PromoteToTeamSecrets {
                    allowed_hosts: vec![],
                    include_existing_local_secrets: false,
                },
                enable_git_watch: true,
                write_gitignore: true,
                cleanup_source_managed: true,
                new_name: None,
            },
            ws.clone(),
            window,
            cx,
            move |res, _| {
                *mig_cb.borrow_mut() = Some(res);
            },
        );
    });
    wait_until(visual_cx, |_| mig_done.borrow().is_some());
    let report = mig_done
        .borrow()
        .as_ref()
        .unwrap()
        .as_ref()
        .unwrap()
        .clone();
    assert_eq!(report.promoted_to_team_secrets, 1);
    assert!(report.cleaned_source);

    wait_until(visual_cx, |cx| {
        cx.read(|app| {
            let h = workspaces::handle(app).unwrap();
            !h.switching
                && h.registry.active_workspace_id == Some(src_id)
                && matches!(
                    h.registry.get(src_id).map(|e| &e.storage),
                    Some(WorkspaceStorage::External { .. })
                )
        })
    });

    visual_cx.read(|app| {
        let h = workspaces::handle(app).unwrap();
        let entry = h.registry.get(src_id).unwrap();
        assert_eq!(entry.sync, WorkspaceSyncConfig::GitWatch);
        assert_eq!(h.git_branch.as_deref(), Some("develop"));
        assert_eq!(h.policy_verification, PolicyVerification::Valid);
        assert_eq!(h.team_vault_state, workspaces::VaultUnlockState::Unlocked);
        assert_eq!(h.team_secrets.globals[0].value, "sk-promoted-999");
        let globals_raw = std::fs::read_to_string(target_dir.join("globals.json")).unwrap();
        assert!(!globals_raw.contains("sk-promoted-999"));
    });
}

#[gpui_kit::test]
fn workspace_sheets_and_palette_are_lazy_until_opened(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    cx.update(|_, cx| settings::install(cx, None));
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    // Cold restore must not eagerly construct any closed tool sheet or the command palette.
    cx.read(|app| {
        let w = ws.read(app);
        assert!(w.code_sheet.is_none());
        assert!(w.curl_sheet.is_none());
        assert!(w.import_sheet.is_none());
        assert!(w.variables_sheet.is_none());
        assert!(w.folder_settings_sheet.is_none());
        assert!(w.cookies_sheet.is_none());
        assert!(w.compare_sheet.is_none());
        assert!(w.runner_sheet.is_none());
        assert!(w.model_compare_sheet.is_none());
        assert!(w.palette.is_none());
        assert_eq!(w.running_activity_count(app), 0);
        assert!(w.running_activities(app).is_empty());
    });

    // Switching locale, changing theme, or stopping runner must not force unopened sheets to build.
    cx.update(|window, cx| {
        settings::update(cx, |s| s.language = LanguagePref::Chinese);
        ws.update(cx, |ws, cx| {
            ws.set_theme(ThemePref::Dark, window, cx);
            ws.stop_runner(cx);
            ws.stop_all_running(cx);
        });
    });
    cx.run_until_parked();
    cx.read(|app| {
        let w = ws.read(app);
        assert!(w.code_sheet.is_none());
        assert!(w.curl_sheet.is_none());
        assert!(w.import_sheet.is_none());
        assert!(w.variables_sheet.is_none());
        assert!(w.folder_settings_sheet.is_none());
        assert!(w.cookies_sheet.is_none());
        assert!(w.compare_sheet.is_none());
        assert!(w.runner_sheet.is_none());
        assert!(w.model_compare_sheet.is_none());
        assert!(w.palette.is_none());
    });

    // Opening a sheet constructs only that sheet and picks up the active locale.
    cx.update(|window, cx| {
        crate::i18n::apply(LanguagePref::Chinese, cx);
        ws.update(cx, |ws, cx| {
            ws.open_curl_sheet(window, cx);
        });
    });
    let curl_first = cx.read(|app| {
        let w = ws.read(app);
        assert!(w.code_sheet.is_none());
        assert!(w.folder_settings_sheet.is_none());
        assert!(w.palette.is_none());
        let sheet = w
            .curl_sheet
            .as_ref()
            .expect("curl_sheet should materialize");
        assert_eq!(
            sheet.read(app).input_placeholder(app).as_ref(),
            rust_i18n::t!("tools.import_curl.placeholder", locale = "zh-CN").as_ref()
        );
        sheet.entity_id()
    });

    // Reopening reuses the same entity instead of recreating it.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.close_tool_sheet(window, cx);
            ws.open_curl_sheet(window, cx);
        });
    });
    cx.read(|app| {
        assert_eq!(
            ws.read(app).curl_sheet.as_ref().unwrap().entity_id(),
            curl_first
        );
    });

    cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::English));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn settings_install_without_client_defers_http_client_creation(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init_runtime(cx);

        let prefs = getcat_core::model::AppSettings {
            editor_font_size: 16,
            language: LanguagePref::Chinese,
            ..Default::default()
        };
        settings::install_without_client(cx, Some(prefs));

        assert!(
            cx.try_global::<crate::bridge::HttpClient>().is_none(),
            "startup UI settings install must not eagerly construct HttpClient"
        );
        assert_eq!(cx.theme().mono_font_size, gpui_kit::px(16.));
        assert_eq!(settings::current(cx).language, LanguagePref::Chinese);

        settings::install_client(cx);
        assert!(cx.try_global::<crate::bridge::HttpClient>().is_some());

        settings::update(cx, |s| s.language = LanguagePref::English);
    });
}

#[gpui_kit::test]
fn apply_theme_is_noop_when_mode_already_matches(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Light, None, cx);

        // Mutate a non-mode field via global_mut: a redundant Theme::change would reload
        // light_theme and overwrite this marker, while an idempotent apply_theme leaves it alone.
        let marker = gpui_kit::rgb(0x123456).into();
        gpui_kit::component::Theme::global_mut(cx).primary = marker;

        crate::state::workspace::apply_theme(ThemePref::Light, None, cx);
        assert_eq!(gpui_kit::component::Theme::global(cx).primary, marker);

        crate::state::workspace::apply_theme(ThemePref::Dark, None, cx);
        assert!(gpui_kit::component::Theme::global(cx).is_dark());
        assert_ne!(gpui_kit::component::Theme::global(cx).primary, marker);
    });
}

#[gpui_kit::test]
fn blank_request_tab_keeps_lazy_sub_entities_unmaterialized(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);

    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.body_editor().is_none());
        assert!(t.response_editor().is_none());
        assert!(t.pre_script_editor.is_none());
        assert!(t.post_script_editor.is_none());
        assert!(t.gql_query.is_none());
        assert!(t.gql_variables.is_none());
        assert!(t.ws_composer.is_none());
        assert!(t.ws_filter_input.is_none());
        assert!(t.mcp.is_none());
        assert!(t.header_preset_search.is_none());
        assert!(t.filter.input.is_none());
        assert!(t.filter.output.is_none());

        assert_eq!(t.auth.read(app).materialized_input_count(), 0);
        assert_eq!(t.path_params.read(app).row_count(), 0);
        assert_eq!(t.params.read(app).row_count(), 0);
        assert_eq!(t.headers.read(app).row_count(), 0);
        assert_eq!(t.form.read(app).row_count(), 0);
        assert_eq!(t.form_data.read(app).row_count(), 0);
        assert_eq!(t.pre_ops.read(app).row_count(), 0);
        assert_eq!(t.post_ops.read(app).row_count(), 0);
    });
}

#[gpui_kit::test]
fn switching_tabs_dehydrates_and_rehydrates_response_cleanly(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    let tab0 = cx.read(|app| ws.read(app).active_tab());

    // Hydrate tab0 with an A-tier JSON response.
    install_done(
        &tab0,
        BodyStore::in_memory(&br#"{"hello":"world"}"#[..]),
        cx,
    );
    draw_window(cx);
    cx.read(|app| {
        let t0 = tab0.read(app);
        assert!(t0.response_editor().is_some());
        assert_eq!(
            t0.response_editor().unwrap().read(app).value().as_ref(),
            "{\n  \"hello\": \"world\"\n}"
        );
        let ResponseState::Done { view, .. } = &t0.response else {
            panic!("expected Done");
        };
        assert!(view.pretty.is_some());
    });

    // Opening and activating a second tab deactivates tab0, dehydrating its editor & pretty doc.
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.new_tab(window, cx)));
    draw_window(cx);
    cx.run_until_parked();
    cx.read(|app| {
        let t0 = tab0.read(app);
        assert!(
            t0.response_editor().is_none(),
            "inactive tab must drop response_editor to release tree-sitter and Rope memory"
        );
        let ResponseState::Done { view, .. } = &t0.response else {
            panic!("expected Done");
        };
        assert!(
            view.pretty.is_none(),
            "inactive tab must drop formatted pretty doc"
        );
        assert!(
            view.has_pretty(),
            "dehydrated JSON view must remember it supports Pretty"
        );
    });

    // Switching back to tab0 re-hydrates both pretty doc and response_editor seamlessly.
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(0, window, cx)));
    draw_window(cx);
    cx.run_until_parked();
    cx.read(|app| {
        let t0 = tab0.read(app);
        assert_eq!(
            t0.response_editor()
                .expect("reactivated tab must rehydrate response_editor")
                .read(app)
                .value()
                .as_ref(),
            "{\n  \"hello\": \"world\"\n}"
        );
        let ResponseState::Done { view, .. } = &t0.response else {
            panic!("expected Done");
        };
        assert!(view.pretty.is_some());
        assert_eq!(
            view.pretty.as_ref().unwrap().doc.text(),
            "{\n  \"hello\": \"world\"\n}"
        );
    });
}

#[gpui_kit::test]
fn large_json_above_16mb_opens_virtual_raw_zero_copy_and_formats_pretty_on_demand(
    cx: &mut TestAppContext,
) {
    use crate::state::response::PRETTY_AUTO_MAX_BYTES;

    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);

    let mut payload = Vec::with_capacity(PRETTY_AUTO_MAX_BYTES + 64);
    payload.extend_from_slice(br#"{"a":1,"pad":""#);
    payload.resize(PRETTY_AUTO_MAX_BYTES + 32, b'x');
    payload.extend_from_slice(br#""}"#);
    let body = BodyStore::in_memory(payload);
    let view = ResponseView::prepare(meta("application/json", body.len()), &body);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
        })
    });

    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            !t.pretty,
            ">16 MiB JSON must default to Virtual Raw on arrival"
        );
        assert!(t.response_editor().is_none());
        let ResponseState::Done { view, .. } = &t.response else {
            panic!("expected Done");
        };
        assert!(view.pretty.is_none());
        assert!(view.has_pretty());
        let raw = view.raw.as_ref().expect("raw doc must exist");
        assert_eq!(raw.tier, ViewTier::Virtual);
        assert!(raw.doc.is_shared_bytes());
    });

    // Toggling Pretty triggers on-demand background formatting.
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_pretty(true, window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| match &tab.read(app).response {
            ResponseState::Done { view, .. } => view.pretty.is_some(),
            _ => false,
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.pretty);
        let ResponseState::Done { view, .. } = &t.response else {
            panic!("expected Done");
        };
        let pretty = view.pretty.as_ref().unwrap();
        assert!(
            pretty
                .doc
                .text()
                .starts_with("{\n  \"a\": 1,\n  \"pad\": \"")
        );
    });
}

#[gpui_kit::test]
fn lines_selection_clears_doc_on_resend_cancel_and_error(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);

    let install_virtual = |tab: &Entity<RequestTab>, cx: &mut VisualTestContext| {
        let text: String = (0..EDITOR_MAX_LINES + 1)
            .map(|i| format!("line {i}\n"))
            .collect();
        let body = BodyStore::in_memory(text.into_bytes());
        let view = ResponseView::prepare(meta("text/plain", body.len()), &body);
        cx.update(|window, cx| {
            tab.update(cx, |t, cx| {
                let g = t.generation;
                t.apply_outcome(g, Ok((body, view, None)), window, cx);
            })
        });
        cx.read(|app| {
            assert!(
                tab.read(app).lines_selection.has_doc(),
                "Virtual-tier Done response must bind lines_selection doc"
            );
        });
    };

    // 1. Re-sending immediately drops the previous Virtual-tier Arc<TextDoc> before network completes.
    install_virtual(&tab, cx);
    set_url_and_send(&tab, &hanging_server(), cx);
    cx.read(|app| {
        assert!(
            !tab.read(app).lines_selection.has_doc(),
            "dispatch_http_request must clear lines_selection doc so previous response is not pinned"
        );
    });
    cx.update(|_, cx| tab.update(cx, |t, cx| t.cancel(cx)));
    cx.read(|app| assert!(!tab.read(app).lines_selection.has_doc()));

    // 2. apply_outcome(Err) clears any previously bound doc.
    install_virtual(&tab, cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Err(RequestError::Other("boom".into())), window, cx);
        })
    });
    cx.read(|app| {
        assert!(
            !tab.read(app).lines_selection.has_doc(),
            "apply_outcome(Err) must release lines_selection doc"
        );
    });
}

#[gpui_kit::test]
fn sse_live_view_toggles_markdown_and_transitions_to_done(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);
    let first = "data: {\"choices\":[{\"delta\":{\"content\":\"**Bold** \"}}]}\n\n";
    let rest = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"world\"}}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (url, release) = sse_drip_server(first, rest);
    set_url_and_send(&tab, &url, cx);

    wait_until(cx, |cx| {
        cx.read(|app| match &tab.read(app).response {
            ResponseState::InFlight {
                live: Some(l),
                live_view: Some(_),
                ..
            } => l.stream.has_text(),
            _ => false,
        })
    });
    draw_tab(&tab, cx);
    // Toggle Markdown -> Raw -> Markdown during live streaming and draw cleanly in both modes.
    cx.update(|_, cx| tab.update(cx, |t, cx| t.set_sse_markdown(false, cx)));
    draw_tab(&tab, cx);
    cx.update(|_, cx| tab.update(cx, |t, cx| t.set_sse_markdown(true, cx)));
    draw_tab(&tab, cx);

    release.send(()).unwrap();
    wait_until(cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
    draw_tab(&tab, cx);
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        assert_eq!(
            view.sse.as_ref().unwrap().text.as_ref().unwrap().doc.text(),
            "**Bold** world"
        );
    });
}

#[gpui_kit::test]
fn invalid_or_unavailable_response_filter_does_not_loop_render_notifications(
    cx: &mut TestAppContext,
) {
    use crate::state::response_filter::FilterStatus;
    use gpui_kit::component::dock::BasePanel as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let cx = init(cx);
    let tab = new_tab(cx);

    // 1. Invalid JSONPath on an A-tier JSON response -> FilterStatus::Error, output is None.
    install_done(&tab, BodyStore::in_memory(&br#"{"name":"getcat"}"#[..]), cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.set_response_filter("$.[", window, cx));
    });
    draw_tab(&tab, cx);

    let notifications = Arc::new(AtomicUsize::new(0));
    let n = notifications.clone();
    let _sub = cx.update(|_, cx| {
        cx.observe(&tab, move |_, _| {
            n.fetch_add(1, Ordering::SeqCst);
        })
    });

    cx.read(|app| {
        assert!(matches!(
            tab.read(app).filter.status,
            FilterStatus::Error(_)
        ));
        assert!(tab.read(app).filter.output.is_none());
    });

    // Repeated renders must NOT re-trigger apply_response_filter or notify RequestTab.
    for _ in 0..3 {
        draw_tab(&tab, cx);
    }
    assert_eq!(
        notifications.load(Ordering::SeqCst),
        0,
        "FilterStatus::Error must not trigger infinite render notifications"
    );

    // Dehydrating & reactivating with FilterStatus::Error must also not loop notifications.
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(false, window, cx)));
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(true, window, cx)));
    notifications.store(0, Ordering::SeqCst);
    for _ in 0..3 {
        draw_tab(&tab, cx);
    }
    assert_eq!(
        notifications.load(Ordering::SeqCst),
        0,
        "reactivated FilterStatus::Error must not loop render notifications"
    );

    // 2. Non-JSON response -> FilterStatus::Unavailable, output is None.
    let body = BodyStore::in_memory(&b"plain text"[..]);
    let view = ResponseView::prepare(meta("text/plain", body.len()), &body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            t.set_response_filter("$.name", window, cx);
        });
    });
    draw_tab(&tab, cx);
    cx.read(|app| {
        assert!(matches!(
            tab.read(app).filter.status,
            FilterStatus::Unavailable(_)
        ));
        assert!(tab.read(app).filter.output.is_none());
    });
    notifications.store(0, Ordering::SeqCst);
    for _ in 0..3 {
        draw_tab(&tab, cx);
    }
    assert_eq!(
        notifications.load(Ordering::SeqCst),
        0,
        "FilterStatus::Unavailable must not trigger infinite render notifications"
    );

    // 3. Valid JSONPath match dehydrates output on set_active(false) and restores it once on
    // reactivation without looping on subsequent frames.
    install_done(&tab, BodyStore::in_memory(&br#"{"name":"getcat"}"#[..]), cx);
    draw_tab(&tab, cx);
    cx.read(|app| {
        assert_eq!(tab.read(app).filter.status, FilterStatus::Matches(1));
        assert!(tab.read(app).filter.output.is_some());
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(false, window, cx)));
    cx.read(|app| assert!(tab.read(app).filter.output.is_none()));
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(true, window, cx)));
    cx.read(|app| {
        assert_eq!(tab.read(app).filter.status, FilterStatus::Matches(1));
        let out = tab
            .read(app)
            .filter
            .output
            .as_ref()
            .expect("reactivation must restore matched filter output");
        assert!(out.read(app).value().contains("getcat"));
    });
    notifications.store(0, Ordering::SeqCst);
    for _ in 0..3 {
        draw_tab(&tab, cx);
    }
    assert_eq!(
        notifications.load(Ordering::SeqCst),
        0,
        "rehydrated FilterStatus::Matches must settle with zero extra notifications"
    );
}

#[gpui_kit::test]
fn dehydrating_during_async_pretty_restarts_on_reactivation(cx: &mut TestAppContext) {
    use crate::state::response::PRETTY_SYNC_REHYDRATE_MAX_BYTES;
    use gpui_kit::component::dock::BasePanel as _;

    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);

    // Build a >2 MiB (and <=16 MiB) JSON payload so rehydration uses async pretty-printing.
    let target_len = PRETTY_SYNC_REHYDRATE_MAX_BYTES + 256 * 1024;
    let mut payload = Vec::with_capacity(target_len + 32);
    payload.extend_from_slice(br#"{"k":42,"pad":""#);
    payload.resize(target_len, b'a');
    payload.extend_from_slice(br#""}"#);
    let body = BodyStore::in_memory(payload);
    let view = ResponseView::prepare(meta("application/json", body.len()), &body);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
        });
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.pretty);
        let ResponseState::Done { view, .. } = &t.response else {
            panic!("expected Done");
        };
        assert!(view.pretty.is_some());
    });

    // Deactivate -> drops pretty doc and marks pretty_dehydrated.
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(false, window, cx)));
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        assert!(view.pretty.is_none());
        assert!(view.pretty_dehydrated);
    });

    // Reactivate (starts async pretty_task) and IMMEDIATELY deactivate again before it finishes.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_active(true, window, cx);
            // Deactivate before background formatting completes; task is cancelled and
            // pretty_dehydrated must remain true so the next reactivation restarts it.
            t.set_active(false, window, cx);
        });
    });
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        assert!(view.pretty.is_none());
        assert!(
            view.pretty_dehydrated,
            "dehydrating while async pretty_task is in flight must preserve pretty_dehydrated"
        );
    });

    // Reactivating again must restart async pretty formatting and eventually populate view.pretty.
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(true, window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| match &tab.read(app).response {
            ResponseState::Done { view, .. } => view.pretty.is_some(),
            _ => false,
        })
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.pretty);
        let ResponseState::Done { view, .. } = &t.response else {
            panic!("expected Done");
        };
        assert!(
            view.pretty
                .as_ref()
                .unwrap()
                .doc
                .text()
                .starts_with("{\n  \"k\": 42,\n  \"pad\": \"")
        );
    });
}

#[gpui_kit::test]
fn large_json_auto_raw_restores_pretty_on_next_small_json_unless_user_overrides(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);

    // 1. >16 MiB JSON auto-defers Pretty to Raw and tracks `pretty_auto_deferred`.
    let huge_len = crate::state::response::PRETTY_AUTO_MAX_BYTES + 64;
    let mut huge = String::with_capacity(huge_len + 32);
    huge.push_str(r#"{"big":""#);
    huge.extend(std::iter::repeat_n('x', huge_len));
    huge.push_str(r#""}"#);
    let huge_body = BodyStore::in_memory(huge.into_bytes());
    let huge_view = ResponseView::prepare(meta("application/json", huge_body.len()), &huge_body);
    assert!(huge_view.pretty.is_none() && huge_view.can_pretty);

    let gen1 = cx.read(|app| tab.read(app).generation);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.apply_outcome(gen1, Ok((huge_body, huge_view, None)), window, cx);
        });
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            !t.pretty,
            ">16 MiB JSON should auto-switch to Raw for instant opening"
        );
        assert!(!t.is_pretty_formatting());
    });

    // 2. Next small JSON response restores Pretty automatically without eagerly building raw.
    let small_body = BodyStore::in_memory(br#"{"ok":true}"#.to_vec());
    let small_view = ResponseView::prepare(meta("application/json", small_body.len()), &small_body);
    let gen2 = cx.read(|app| tab.read(app).generation);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.apply_outcome(gen2, Ok((small_body, small_view, None)), window, cx);
        });
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(
            t.pretty,
            "subsequent small JSON must restore Pretty mode after an auto-deferred >16 MiB JSON"
        );
        let ResponseState::Done { view, .. } = &t.response else {
            panic!("expected Done");
        };
        assert!(view.pretty.is_some());
        assert!(
            view.raw.is_none(),
            "raw doc should stay deferred when Pretty mode is restored"
        );
    });

    // 3. Explicit user Raw selection stays sticky on subsequent small JSON responses.
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_pretty(false, window, cx)));
    let small_body2 = BodyStore::in_memory(br#"{"stay_raw":1}"#.to_vec());
    let small_view2 =
        ResponseView::prepare(meta("application/json", small_body2.len()), &small_body2);
    let gen3 = cx.read(|app| tab.read(app).generation);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.apply_outcome(gen3, Ok((small_body2, small_view2, None)), window, cx);
        });
    });
    cx.read(|app| {
        assert!(
            !tab.read(app).pretty,
            "explicit user Raw selection must stay sticky"
        );
    });
}

#[gpui_kit::test]
fn sse_live_view_drops_text_view_when_exceeding_markdown_limit(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    let view = cx.update(|_, cx| {
        let weak = tab.downgrade();
        let scroll = tab.read(cx).sse_live_scroll.clone();
        cx.new(|_| {
            crate::ui::response_pane::SseLiveView::new(SseBodyMode::Text, true, true, weak, scroll)
        })
    });

    let mut live = crate::state::response::SseLive::default();
    live.push(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
        Duration::from_millis(10),
    );
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.sync_live(&live, SseBodyMode::Text, true, true, cx)
        })
    });
    cx.read(|app| assert!(view.read(app).has_text_view()));

    // Push enough text to exceed MARKDOWN_RENDER_LIMIT; SseLiveView must drop its TextViewState.
    let big_chunk = "a".repeat(crate::ui::result_viewer::MARKDOWN_RENDER_LIMIT + 128);
    let payload =
        format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{big_chunk}\"}}}}]}}\n\n");
    live.push(payload.as_bytes(), Duration::from_millis(20));
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.sync_live(&live, SseBodyMode::Text, true, true, cx)
        })
    });
    cx.read(|app| {
        assert!(
            !view.read(app).has_text_view(),
            "SseLiveView must release TextViewState once stream exceeds MARKDOWN_RENDER_LIMIT"
        );
        assert_eq!(view.read(app).pushed_len(), 0);
    });
}

#[gpui_kit::test]
fn markdown_and_sse_markdown_skip_eager_response_editor_until_raw_or_find(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);

    // 1. Plain text/markdown response starts in Markdown preview with no eager response_editor.
    let md_body = BodyStore::in_memory(b"# Heading\n\nBody text".to_vec());
    let md_view = ResponseView::prepare(meta("text/markdown", md_body.len()), &md_body);
    let gen1 = cx.read(|app| tab.read(app).generation);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.apply_outcome(gen1, Ok((md_body, md_view, None)), window, cx);
        });
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.is_http_markdown_active());
        assert!(
            t.response_editor().is_none(),
            "Markdown preview must not eagerly allocate response_editor"
        );
    });

    // Switching to Raw materializes and populates response_editor; switching back drops it.
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_pretty(false, window, cx)));
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(
            t.response_editor()
                .expect("Raw mode must materialize response_editor")
                .read(app)
                .value()
                .as_ref(),
            "# Heading\n\nBody text"
        );
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_pretty(true, window, cx)));
    cx.read(|app| assert!(tab.read(app).response_editor().is_none()));

    // 2. Completed SSE Markdown response also skips eager response_editor, and Find populates it.
    let sse_raw = b"data: {\"choices\":[{\"delta\":{\"content\":\"**hi**\"}}]}\n\ndata: [DONE]\n\n";
    let sse_body = BodyStore::in_memory(sse_raw.to_vec());
    let sse_view = ResponseView::prepare(meta("text/event-stream", sse_body.len()), &sse_body);
    let gen2 = cx.read(|app| tab.read(app).generation);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.apply_outcome(gen2, Ok((sse_body, sse_view, None)), window, cx);
        });
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.is_http_markdown_active());
        assert!(
            t.response_editor().is_none(),
            "SSE Markdown preview must not eagerly allocate response_editor"
        );
    });

    cx.update(|window, cx| tab.update(cx, |t, cx| t.find_in_response(window, cx)));
    cx.read(|app| {
        let t = tab.read(app);
        assert!(!t.sse_markdown);
        assert_eq!(
            t.response_editor()
                .expect("Find must populate response_editor for SSE text")
                .read(app)
                .value()
                .as_ref(),
            "**hi**"
        );
    });
}

#[gpui_kit::test]
fn workspace_global_headers_preview_send_codegen_and_per_request_opt_out(cx: &mut TestAppContext) {
    use crate::state::workspaces;
    use getcat_core::folders::effective::HeaderSource;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });
    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    visual_cx.update(|_, cx| {
        variables::update(cx, |s| s.globals.push(Variable::new("tenant", "acme")));
        workspaces::update_active_global_headers(
            vec![
                KeyValue::new("X-Tenant", "{{tenant}}"),
                KeyValue::new("X-Client", "getcat"),
                KeyValue::new("X-Override", "ws"),
            ],
            cx,
        )
        .unwrap();
    });

    // Uncategorized tab still previews workspace global headers.
    let tab = visual_cx.read(|app| ws.read(app).active_tab());
    visual_cx.read(|app| {
        let preview = tab.read(app).inheritance_preview(app);
        let items: Vec<_> = preview
            .inherited_headers
            .iter()
            .map(|(src, h)| (*src, h.key.as_str(), h.value.as_str()))
            .collect();
        assert_eq!(
            items,
            [
                (HeaderSource::Workspace, "X-Tenant", "{{tenant}}"),
                (HeaderSource::Workspace, "X-Client", "getcat"),
                (HeaderSource::Workspace, "X-Override", "ws"),
            ]
        );
    });

    // CodeGen reflects resolved workspace global headers.
    let (uri, rx) = echo_server("{}");
    change_url(&tab, &format!("{uri}/items"), visual_cx);
    visual_cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    let code = visual_cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .clone()
    });
    assert!(code.contains("-H 'X-Tenant: acme'"), "{code}");
    assert!(code.contains("-H 'X-Client: getcat'"), "{code}");

    // Per-request opt-out marks tab dirty, persists in draft(), and hides from preview & codegen.
    visual_cx.update(|_, cx| tab.update(cx, |t, cx| t.toggle_global_header("X-Client", false, cx)));
    visual_cx.read(|app| {
        let t = tab.read(app);
        assert!(t.dirty);
        assert_eq!(t.draft(app).disabled_global_headers, vec!["x-client"]);
        let preview = t.inheritance_preview(app);
        assert!(
            preview
                .inherited_headers
                .iter()
                .all(|(_, h)| !h.key.eq_ignore_ascii_case("x-client"))
        );
    });
    let saved_draft = visual_cx.read(|app| tab.read(app).draft(app));
    visual_cx.update(|window, cx| tab.update(cx, |t, cx| t.load_draft(&saved_draft, window, cx)));
    visual_cx.read(|app| {
        assert_eq!(
            tab.read(app).draft(app).disabled_global_headers,
            vec!["x-client"]
        );
    });

    // Folder overrides workspace global header; own header is sent too; opted-out header is omitted.
    let folder = visual_cx
        .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "api", cx)))
        .unwrap();
    visual_cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_folder_config(
                folder,
                FolderConfig {
                    headers: vec![KeyValue::new("X-Override", "folder")],
                    ..FolderConfig::default()
                },
                cx,
            );
        });
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "req".into(), Some(folder), cx)
        })
        .unwrap();
    });
    visual_cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.headers.update(cx, |kv, cx| {
                kv.set_values(&[KeyValue::new("X-Own", "1")], window, cx)
            });
        });
    });

    visual_cx.update(|window, cx| ws.update(cx, |ws, cx| ws.refresh_code_sheet(window, cx)));
    let code = visual_cx.read(|app| {
        ws.read(app)
            .code_sheet
            .as_ref()
            .unwrap()
            .read(app)
            .text()
            .clone()
    });
    assert!(code.contains("-H 'X-Tenant: acme'"), "{code}");
    assert!(code.contains("-H 'X-Override: folder'"), "{code}");
    assert!(code.contains("-H 'X-Own: 1'"), "{code}");
    assert!(!code.contains("X-Client"), "{code}");

    visual_cx.update(|window, cx| tab.update(cx, |t, cx| t.send(window, cx)));
    let raw = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let lower = raw.to_ascii_lowercase();
    assert!(lower.contains("x-tenant: acme\r\n"), "{raw}");
    assert!(lower.contains("x-override: folder\r\n"), "{raw}");
    assert!(lower.contains("x-own: 1\r\n"), "{raw}");
    assert!(!lower.contains("x-client:"), "{raw}");
    wait_until(visual_cx, |cx| {
        cx.read(|app| !tab.read(app).response.is_in_flight())
    });
}

#[gpui_kit::test]
fn global_headers_sheet_persists_syncs_defaults_and_preserves_network_defaults(
    cx: &mut TestAppContext,
) {
    use crate::state::workspaces;
    use crate::ui::kv_table::KvTableEvent;
    use crate::ui::request_pane::toggle_default_header;
    use getcat_core::workspace::WorkspaceError;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = workspaces::open_initial(dir.path().to_path_buf(), false);
    let active_id = initial.handle.registry.active().unwrap().local_state_id;
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, visual_cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::restore(loaded, window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot.borrow_mut().take().unwrap();
    visual_cx.run_until_parked();

    // Open GlobalHeadersSheet via Workspace::open_global_headers (not on ToolRail).
    visual_cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_global_headers(window, cx)));
    draw_window(visual_cx);
    visual_cx.read(|app| assert_eq!(ws.read(app).open_tool(), Some(ToolSection::GlobalHeaders)));

    let sheet = visual_cx.read(|app| ws.read(app).global_headers_sheet.as_ref().unwrap().clone());
    let table = visual_cx.read(|app| sheet.read(app).headers().clone());

    // Editing the sheet's KV table updates active workspace metadata and survives flush.
    visual_cx.update(|window, cx| {
        table.update(cx, |kv, cx| {
            kv.set_values(&[KeyValue::new("X-Global-Sheet", "v1")], window, cx);
            cx.emit(KvTableEvent::Changed);
        });
    });
    visual_cx.run_until_parked();
    draw_window(visual_cx);

    visual_cx.read(|app| {
        assert_eq!(
            workspaces::global_headers(app),
            &[KeyValue::new("X-Global-Sheet", "v1")]
        );
    });
    let flushed = visual_cx.read(|app| crate::state::store::store(app).unwrap().flush());
    assert!(flushed);

    // Linked system default headers stay synced with global settings.
    visual_cx.update(|_, cx| toggle_default_header("user-agent", false, cx));
    visual_cx.run_until_parked();
    draw_window(visual_cx);
    visual_cx.read(|app| {
        assert!(
            settings::current(app)
                .request
                .disabled_default_headers
                .iter()
                .any(|k| k == "user-agent")
        );
    });

    // Saving shared network defaults in workspace dialog preserves global headers.
    visual_cx.update(|_, cx| {
        workspaces::update_workspace_shared_network_defaults(
            active_id,
            Some(25),
            Some(false),
            Some(4),
            cx,
        )
        .unwrap();
    });
    visual_cx.read(|app| {
        assert_eq!(
            workspaces::global_headers(app),
            &[KeyValue::new("X-Global-Sheet", "v1")]
        );
        let eff = workspaces::effective_request_settings(app);
        assert_eq!(eff.timeout_secs, 25);
        assert!(!eff.follow_redirects);
        assert_eq!(eff.max_redirects, 4);
    });

    // Read-only workspace rejects global header edits and renders read-only view cleanly.
    visual_cx.update(|_, cx| workspaces::set_read_only(active_id, true, cx));
    draw_window(visual_cx);
    visual_cx.update(|_, cx| {
        let err = workspaces::update_active_global_headers(vec![KeyValue::new("X-New", "2")], cx)
            .unwrap_err();
        assert!(matches!(err, WorkspaceError::AdminRequired));
        assert_eq!(
            workspaces::global_headers(cx),
            &[KeyValue::new("X-Global-Sheet", "v1")]
        );
    });
}

#[gpui_kit::test]
fn tool_drawer_close_restores_workspace_focus_when_prev_focus_dropped(cx: &mut TestAppContext) {
    use crate::OpenGlobalHeaders;
    use crate::ui::variables_sheet::SheetScope;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = crate::state::workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, visual_cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::restore(loaded, window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot.borrow_mut().take().unwrap();
    visual_cx.run_until_parked();
    draw_window(visual_cx);

    // First open and close the Global Headers drawer.
    visual_cx.update(|window, cx| ws.update(cx, |ws, cx| ws.open_global_headers(window, cx)));
    draw_window(visual_cx);
    visual_cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tool_sheet(window, cx)));
    draw_window(visual_cx);

    // Simulate opening Variables from env_switcher's ephemeral PopupMenu focus handle.
    visual_cx.update(|window, cx| {
        let ephemeral = cx.focus_handle();
        ephemeral.focus(window, cx);
        ws.update(cx, |ws, cx| {
            ws.open_variables_sheet(SheetScope::Environment, None, window, cx)
        });
        drop(ephemeral);
    });
    draw_window(visual_cx);

    // Close Variables and advance past the exit animation so the drawer fully unmounts.
    visual_cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_tool_sheet(window, cx)));
    draw_window(visual_cx);
    visual_cx.executor().advance_clock(Duration::from_secs(1));
    draw_window(visual_cx);

    visual_cx.update(|window, cx| {
        assert!(
            ws.read(cx).focus_handle.contains_focused(window, cx),
            "closing a drawer whose previous focus was dropped must restore focus inside Workspace"
        );
        window.dispatch_action(Box::new(OpenGlobalHeaders), cx);
    });
    visual_cx.run_until_parked();
    draw_window(visual_cx);

    visual_cx.read(|app| {
        assert_eq!(ws.read(app).open_tool(), Some(ToolSection::GlobalHeaders));
    });
}

#[gpui_kit::test]
fn request_tab_action_buttons_dispatch_even_when_window_blurred(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = crate::state::workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, visual_cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::restore(loaded, window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot.borrow_mut().take().unwrap();
    visual_cx.run_until_parked();

    let tab = visual_cx.read(|app| ws.read(app).active_tab());
    visual_cx.update(|_, cx| tab.update(cx, |t, _| t.request_section = RequestSection::Headers));
    draw_window(visual_cx);

    let manage_pt = visual_cx
        .debug_bounds("manage-global-headers")
        .expect("manage-global-headers button should be visible")
        .center();
    visual_cx.update(|window, cx| {
        window.blur(cx);
        assert!(window.focused(cx).is_none());
    });
    visual_cx.simulate_click(manage_pt, Modifiers::none());
    visual_cx.run_until_parked();
    draw_window(visual_cx);
    visual_cx.read(|app| {
        assert_eq!(
            ws.read(app).open_tool(),
            Some(ToolSection::GlobalHeaders),
            "clicking manage-global-headers while window is blurred should open the drawer"
        );
    });

    visual_cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.close_tool_sheet(window, cx));
    });
    draw_window(visual_cx);
    visual_cx.executor().advance_clock(Duration::from_secs(1));
    draw_window(visual_cx);

    let save_pt = visual_cx
        .debug_bounds("save-request")
        .expect("save-request button should be visible")
        .center();
    visual_cx.update(|window, cx| {
        window.blur(cx);
        assert!(window.focused(cx).is_none());
    });
    visual_cx.simulate_click(save_pt, Modifiers::none());
    visual_cx.run_until_parked();
    draw_window(visual_cx);
    visual_cx.update(|window, cx| {
        assert!(
            window.has_active_dialog(cx),
            "clicking save-request while window is blurred should open the save dialog"
        );
    });
}

#[gpui_kit::test]
fn graphql_preset_and_grpc_socketio_mqtt_draft_roundtrips(cx: &mut TestAppContext) {
    use getcat_core::model::{
        GrpcSettings, MqttQos, MqttSettings, MqttSubscription, MqttVersion, RequestBadge,
        RequestKind, SocketIoSettings, SocketIoTransport, SocketIoVersion,
    };

    let cx = init(cx);
    let tab = new_tab(cx);

    // GraphQL preset sets POST + GraphQL body + Body section, and operation_name round-trips cleanly.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.apply_graphql_preset(window, cx);
            assert_eq!(t.kind, RequestKind::Http);
            assert_eq!(t.method, Method::Post);
            assert_eq!(t.body_mode, BodyMode::GraphQl);
            assert_eq!(t.request_section, RequestSection::Body);
            assert!(t.dirty);
            t.dirty = false;
        });
    });

    let drafts = [
        RequestDraft {
            method: Method::Post,
            url: "https://api.example.com/graphql".into(),
            body: BodyKind::GraphQl {
                query: "query Me { me { id } }".into(),
                variables: "{\"id\":1}".into(),
                operation_name: "Me".into(),
            },
            ..Default::default()
        },
        RequestDraft {
            kind: RequestKind::Grpc,
            url: "grpcs://grpc.example.com:443".into(),
            grpc: GrpcSettings {
                service: "echo.EchoService".into(),
                method: "SayHello".into(),
                message: "{\"name\":\"cat\"}".into(),
                use_tls: true,
                compression_gzip: true,
                ..Default::default()
            },
            ..Default::default()
        },
        RequestDraft {
            kind: RequestKind::SocketIo,
            url: "http://127.0.0.1:3000".into(),
            socketio: SocketIoSettings {
                version: SocketIoVersion::V4,
                transport: SocketIoTransport::WebSocketOnly,
                path: "/ws-io".into(),
                namespace: "/chat".into(),
                auth_json: "{\"token\":\"secret\"}".into(),
                listeners: vec!["message".into()],
                ..Default::default()
            },
            ..Default::default()
        },
        RequestDraft {
            kind: RequestKind::Mqtt,
            url: "mqtt://127.0.0.1:1883".into(),
            mqtt: MqttSettings {
                version: MqttVersion::V5,
                client_id: "getcat-1".into(),
                subscriptions: vec![MqttSubscription {
                    topic: "sensors/#".into(),
                    qos: MqttQos::AtLeastOnce,
                    enabled: true,
                }],
                ..Default::default()
            },
            ..Default::default()
        },
    ];

    let expected_badges = [
        RequestBadge::Method(Method::Post),
        RequestBadge::Grpc,
        RequestBadge::SocketIo,
        RequestBadge::Mqtt,
    ];

    for (draft, expected_badge) in drafts.into_iter().zip(expected_badges) {
        cx.update(|window, cx| {
            tab.update(cx, |t, cx| {
                t.load_draft(&draft, window, cx);
                assert_eq!(t.draft(cx), draft);
                assert_eq!(t.badge(cx), expected_badge);
            });
        });
        cx.run_until_parked();
        assert!(
            !cx.read(|app| tab.read(app).dirty),
            "programmatic load must not dirty the tab"
        );
    }
}

#[gpui_kit::test]
fn stun_turn_and_webrtc_tabs_keep_badges_round_trip_and_reset_on_leave(cx: &mut TestAppContext) {
    use getcat_core::model::{RequestBadge, RequestKind};
    let cx = init(cx);
    let tab = new_tab(cx);
    let stun_draft = RequestDraft {
        kind: RequestKind::StunTurn,
        url: "turn:turn.example.com:3478?transport=tcp".into(),
        stun_turn: getcat_core::model::StunTurnSettings {
            transport: getcat_core::model::StunTurnTransport::Tcp,
            auth_mode: getcat_core::model::StunTurnAuthMode::RestSecret,
            username: "cat".into(),
            credential: "secret".into(),
            rest_ttl_secs: 600,
            timeout_ms: 3000,
            run_nat_mapping_check: false,
            run_relay_loopback: true,
            extra_servers: vec![getcat_core::model::IceServerEntry {
                urls: "stun:stun.example.com:3478".into(),
                username: String::new(),
                credential: String::new(),
                enabled: true,
            }],
        },
        ..Default::default()
    };

    let rtc_draft = RequestDraft {
        kind: RequestKind::WebRtc,
        url: "https://rtc.example.com/whip".into(),
        webrtc: getcat_core::model::WebRtcSettings {
            mode: getcat_core::model::WebRtcMode::ManualSdp,
            manual_role: getcat_core::model::WebRtcManualRole::Offerer,
            ice_servers: vec![getcat_core::model::IceServerEntry {
                urls: "stun:stun.example.com:3478".into(),
                username: String::new(),
                credential: String::new(),
                enabled: true,
            }],
            enable_data_channel: true,
            data_channel_label: "events".into(),
            synthetic_audio: true,
            synthetic_video: false,
            bearer_token: "tok".into(),
            remote_sdp: String::new(),
            templates: Vec::new(),
        },
        ..Default::default()
    };

    for (draft, expected_badge) in [
        (stun_draft, RequestBadge::StunTurn),
        (rtc_draft, RequestBadge::WebRtc),
    ] {
        cx.update(|window, cx| {
            tab.update(cx, |t, cx| {
                t.load_draft(&draft, window, cx);
                assert_eq!(t.draft(cx), draft);
                assert_eq!(t.badge(cx), expected_badge);
            });
        });
        cx.run_until_parked();
        assert!(!cx.read(|app| tab.read(app).dirty));
        for mode in [
            gpui_kit::component::ThemeMode::Light,
            gpui_kit::component::ThemeMode::Dark,
        ] {
            cx.update(|_, cx| gpui_kit::component::Theme::change(mode, None, cx));
            draw_tab(&tab, cx);
        }
    }

    // Switching back to HTTP GET clears WebRTC state and updates badge.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::StunTurn, window, cx);
            assert!(t.is_stun_turn());
            t.set_method(Method::Get, cx);
            assert_eq!(t.kind, RequestKind::Http);
            assert_eq!(t.badge(cx), RequestBadge::Method(Method::Get));
        });
    });
}

#[gpui_kit::test]
fn stun_turn_tab_runs_loopback_udp_probe_end_to_end(cx: &mut TestAppContext) {
    use getcat_core::model::RequestKind;
    cx.executor().allow_parking();
    let cx = init(cx);
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();

    let server = std::thread::spawn(move || {
        use getcat_core::stun::protocol::{
            ATTR_SOFTWARE, ATTR_XOR_MAPPED_ADDRESS, MSG_BINDING_REQUEST, MSG_BINDING_RESPONSE,
            StunMessage,
        };
        let mut buf = [0u8; 2048];
        if let Ok((n, src)) = sock.recv_from(&mut buf)
            && let Ok(req) = StunMessage::decode(&buf[..n])
            && req.msg_type == MSG_BINDING_REQUEST
        {
            let mut resp = StunMessage::new(MSG_BINDING_RESPONSE, req.transaction_id);
            resp.push_xor_addr(ATTR_XOR_MAPPED_ADDRESS, src);
            resp.push_str(ATTR_SOFTWARE, "GPUI-MockSTUN");
            let _ = sock.send_to(&resp.encode(None, true), src);
        }
    });

    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::StunTurn, window, cx);
            t.set_stun_turn_transport(getcat_core::model::StunTurnTransport::Udp, cx);
            t.toggle_stun_turn_nat_check(cx);
            t.url.update(cx, |u, cx| {
                u.set_value(format!("stun:{addr}"), window, cx);
            });
            t.stun_turn_start(cx);
        });
    });

    wait_until(cx, |cx| {
        cx.read(|app| {
            matches!(
                tab.read(app).stun_turn_state.phase,
                crate::state::stun_turn::StunTurnPhase::Done { .. }
            )
        })
    });

    server.join().unwrap();
    cx.read(|app| {
        let rep = tab.read(app).stun_turn_state.report.as_ref().unwrap();
        assert_eq!(rep.software.as_deref(), Some("GPUI-MockSTUN"));
        assert!(rep.mapped_address.is_some());
    });
}

/// Closing the tool drawer keeps it mounted while exiting, releases overlay hit-testing
/// immediately so clicks reach the workspace, and unmounts once the exit transition finishes.
#[gpui_kit::test]
fn tool_drawer_exit_transition_stays_mounted_then_unmounts(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    draw_window(cx);

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::CodeGen, window, cx)
        })
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(220));
    draw_window(cx);
    let drawer_open = cx
        .debug_bounds("tool-drawer")
        .expect("drawer should be mounted when open");

    // Start closing: state clears immediately, element remains mounted during exit.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.close_tool_sheet(window, cx));
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(40));
    draw_window(cx);
    cx.read(|app| assert_eq!(ws.read(app).open_tool(), None));
    assert!(
        cx.debug_bounds("tool-drawer").is_some(),
        "drawer should stay mounted while exiting"
    );
    let drawer_exiting = cx.debug_bounds("tool-drawer").unwrap();
    assert!(
        drawer_exiting.left() > drawer_open.left(),
        "exiting drawer should slide right toward the rail"
    );

    // Clicking the overlay area while exiting should not re-trigger close or crash.
    let overlay_pt = point(drawer_exiting.left() - px(40.), drawer_exiting.center().y);
    cx.simulate_click(overlay_pt, Modifiers::none());
    draw_window(cx);
    cx.read(|app| assert_eq!(ws.read(app).open_tool(), None));

    // After exit completes, drawer unmounts cleanly.
    cx.executor().advance_clock(Duration::from_millis(200));
    draw_window(cx);
    assert!(cx.debug_bounds("tool-drawer").is_none());
}

/// Collapsible timeline breakdown uses `MotionReveal`: toggling open mounts rows,
/// toggling closed keeps them animating until settled, then unmounts cleanly;
/// under `reduce_motion`, toggling snaps immediately.
#[gpui_kit::test]
fn timeline_reveal_animates_and_respects_reduce_motion(cx: &mut TestAppContext) {
    let (tab, cx) = tab_in_root_window(cx);
    let body = BodyStore::in_memory(b"ok".to_vec());
    let mut m = meta("text/plain", body.len());
    let timeline = getcat_core::http::Timeline {
        phases: vec![
            getcat_core::http::Phase {
                kind: getcat_core::http::PhaseKind::Connect,
                start: Duration::ZERO,
                duration: Duration::from_millis(12),
                hop: 0,
            },
            getcat_core::http::Phase {
                kind: getcat_core::http::PhaseKind::Wait,
                start: Duration::from_millis(12),
                duration: Duration::from_millis(25),
                hop: 0,
            },
        ],
        hops: vec![getcat_core::http::Hop {
            url: String::new(),
            status: Some(200),
            reused: false,
        }],
        total: Duration::from_millis(37),
        finished: true,
        failed_at: None,
    };
    m.timeline = Some(Box::new(timeline));
    let view = ResponseView::prepare(m, &body);
    cx.update(|window, cx| {
        crate::state::settings::update(cx, |s| s.timeline_expanded = false);
        tab.update(cx, |t, cx| {
            let generation = t.generation;
            t.apply_outcome(generation, Ok((body, view, None)), window, cx);
        });
    });
    draw_window(cx);
    assert!(cx.debug_bounds("timeline-bar").is_some());
    assert!(cx.debug_bounds("timeline-waterfall").is_none());

    // Expand and advance past reveal duration.
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| t.toggle_timeline(cx));
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(200));
    draw_window(cx);
    assert!(cx.read(|app| crate::state::settings::current(app).timeline_expanded));
    assert!(cx.debug_bounds("timeline-waterfall").is_some());

    // Collapse: stays mounted while animating closed, then unmounts once settled.
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| t.toggle_timeline(cx));
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(40));
    draw_window(cx);
    assert!(cx.debug_bounds("timeline-waterfall").is_some());
    cx.executor().advance_clock(Duration::from_millis(200));
    draw_window(cx);
    assert!(!cx.read(|app| crate::state::settings::current(app).timeline_expanded));
    assert!(cx.debug_bounds("timeline-waterfall").is_none());

    // Drain callbacks queued by earlier reveal frames before checking reduced motion.
    let _ = cx.update(|window, cx| window.simulate_next_frame(cx));

    // Reduced motion snaps open immediately; `MotionReveal` requests at most one
    // layout-measurement frame on mount (`height: None -> Some`), then zero frames.
    cx.update(|window, cx| {
        cx.set_reduce_motion(true);
        window.refresh();
    });
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| t.toggle_timeline(cx));
    });
    draw_window(cx);
    assert!(cx.debug_bounds("timeline-waterfall").is_some());
    assert!(cx.update(|window, cx| window.simulate_next_frame(cx)) <= 1);
    draw_window(cx);
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
}

fn spawn_static_http_server(
    status_line: &'static str,
    content_type: &'static str,
    body: &'static str,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

#[gpui_kit::test]
fn storage_kind_switch_presets_and_draft_round_trip(cx: &mut TestAppContext) {
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.apply_kind_pick(crate::ui::kind_menu::KindPick::S3, window, cx);
            assert!(t.is_s3());
            assert_eq!(t.badge(cx), getcat_core::model::RequestBadge::S3);

            t.storage_apply_s3_preset(
                getcat_core::sync::S3ProviderPreset::CloudflareR2,
                window,
                cx,
            );
            assert_eq!(t.s3_settings.region, "auto");
            assert!(t.s3_settings.path_style);
            assert!(t.s3_settings.bucket_scoped);

            t.s3_settings.account_id = "acct42".into();
            t.storage_apply_s3_jurisdiction(
                getcat_core::storage::s3::S3Jurisdiction::Eu,
                window,
                cx,
            );
            assert_eq!(
                t.s3_settings.endpoint,
                "https://acct42.eu.r2.cloudflarestorage.com"
            );

            t.storage_set_s3_op(getcat_core::storage::s3::S3Operation::PutObjectAcl, cx);
            assert!(t.s3_compat_warning().is_some());

            t.storage_apply_s3_preset(getcat_core::sync::S3ProviderPreset::AliyunOss, window, cx);
            assert!(!t.s3_settings.path_style);
            assert!(t.s3_settings.endpoint.contains("aliyuncs.com"));
            assert!(t.s3_compat_warning().is_none());

            let saved = t.draft(cx);
            assert_eq!(saved.kind, RequestKind::S3);

            t.apply_kind_pick(crate::ui::kind_menu::KindPick::WebDav, window, cx);
            assert!(t.is_webdav());
            assert_eq!(t.badge(cx), getcat_core::model::RequestBadge::WebDav);

            t.load_draft(&saved, window, cx);
            assert!(t.is_s3());
            assert_eq!(
                t.s3_settings.provider,
                getcat_core::sync::S3ProviderPreset::AliyunOss
            );
        });
    });
}

#[gpui_kit::test]
fn storage_s3_refresh_replay_and_debug_round_trip(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <IsTruncated>false</IsTruncated>
  <CommonPrefixes><Prefix>uploads/docs/</Prefix></CommonPrefixes>
  <Contents>
    <Key>uploads/manifest.json</Key>
    <ETag>"etag-m1"</ETag>
    <Size>42</Size>
  </Contents>
</ListBucketResult>"#;
    let base = spawn_static_http_server("200 OK", "application/xml", xml);
    let tab = new_tab(cx);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::S3, window, cx);
            t.s3_settings.endpoint = base.clone();
            t.s3_settings.bucket = "test-bucket".into();
            t.s3_settings.prefix = "uploads/".into();
            t.s3_settings.region = "auto".into();
            t.s3_settings.path_style = true;
            t.s3_settings.access_key = "AK".into();
            t.s3_settings.secret_key = "SK".into();
            t.storage_refresh(cx);
        });
    });

    for _ in 0..100 {
        cx.run_until_parked();
        if !cx.read(|app| tab.read(app).storage_state.busy) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            assert!(!t.storage_state.busy);
            assert!(
                t.storage_state.error.is_none(),
                "{:?}",
                t.storage_state.error
            );
            assert_eq!(t.storage_state.entries.len(), 2);
            assert!(t.storage_state.entries[0].is_dir);
            assert_eq!(t.storage_state.entries[0].name, "docs/");
            assert_eq!(t.storage_state.entries[1].name, "manifest.json");
            assert_eq!(t.storage_state.traces.len(), 1);
            assert!(
                t.storage_state.traces[0]
                    .sigv4
                    .as_ref()
                    .unwrap()
                    .credential_scope
                    .contains("/auto/s3/aws4_request")
            );

            t.storage_replay_trace(0, window, cx);
            assert_eq!(
                t.storage_state.mode,
                crate::state::storage::StorageMode::Debug
            );
            t.storage_send_debug(cx);
        });
    });

    for _ in 0..100 {
        cx.run_until_parked();
        if !cx.read(|app| tab.read(app).storage_state.busy) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    cx.read(|app| {
        let t = tab.read(app);
        let dbg = t.storage_state.debug_response.as_ref().unwrap();
        assert_eq!(dbg.status, 200);
        assert!(dbg.sigv4.is_some());
        assert_eq!(t.storage_state.traces.len(), 2);
    });
}

#[gpui_kit::test]
fn storage_webdav_refresh_and_debug_207_round_trip(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/notes.md</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"dav-42"</d:getetag>
        <d:getcontentlength>128</d:getcontentlength>
        <d:resourcetype/>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
    let base = spawn_static_http_server("207 Multi-Status", "application/xml", xml);
    let tab = new_tab(cx);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_kind(RequestKind::WebDav, window, cx);
            t.url
                .update(cx, |u, cx| u.set_value(format!("{base}/dav/"), window, cx));
            t.webdav_settings.username = "alice".into();
            t.webdav_settings.password = "pw".into();
            t.storage_refresh(cx);
        });
    });

    for _ in 0..100 {
        cx.run_until_parked();
        if !cx.read(|app| tab.read(app).storage_state.busy) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            assert!(!t.storage_state.busy);
            assert!(
                t.storage_state.error.is_none(),
                "{:?}",
                t.storage_state.error
            );
            assert_eq!(t.storage_state.entries.len(), 1);
            assert_eq!(t.storage_state.entries[0].name, "notes.md");
            assert_eq!(t.storage_state.entries[0].etag, "dav-42");

            t.storage_set_mode(crate::state::storage::StorageMode::Debug, cx);
            t.storage_send_debug(cx);
        });
    });

    for _ in 0..100 {
        cx.run_until_parked();
        if !cx.read(|app| tab.read(app).storage_state.busy) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    cx.read(|app| {
        let t = tab.read(app);
        let dbg = t.storage_state.debug_response.as_ref().unwrap();
        assert_eq!(dbg.status, 207);
        assert_eq!(dbg.parsed_entries.len(), 1);
        assert_eq!(dbg.parsed_entries[0].name, "notes.md");
    });
}

#[gpui_kit::test]
fn storage_locale_switch_updates_placeholders(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    let tab = new_tab(cx);
    cx.update(|window, cx| {
        crate::i18n::apply(getcat_core::model::LanguagePref::English, cx);
        let en_bucket = crate::i18n::tr!("storage.bucket_placeholder").to_string();
        tab.update(cx, |t, cx| {
            t.ensure_storage_inputs(window, cx);
            t.refresh_storage_placeholders(window, cx);
        });

        crate::i18n::apply(getcat_core::model::LanguagePref::Chinese, cx);
        let zh_bucket = crate::i18n::tr!("storage.bucket_placeholder").to_string();
        tab.update(cx, |t, cx| {
            t.refresh_storage_placeholders(window, cx);
        });

        assert_ne!(en_bucket, zh_bucket);
        assert!(zh_bucket.contains("桶"));
        crate::i18n::apply(getcat_core::model::LanguagePref::English, cx);
    });
}

#[gpui_kit::test]
fn activity_panel_title_and_schedules_lifecycle(cx: &mut TestAppContext) {
    let _locale = crate::i18n::locale_test_lock();
    let cx = init(cx);
    let (ws, cx) = cx.add_window_view(Workspace::new);
    cx.update(|_, cx| {
        crate::i18n::apply(getcat_core::model::LanguagePref::English, cx);
        assert_eq!(SidebarSection::History.title(), "Activity");
        crate::i18n::apply(getcat_core::model::LanguagePref::Chinese, cx);
        assert_eq!(SidebarSection::History.title(), "活动");
        crate::i18n::apply(getcat_core::model::LanguagePref::English, cx);

        let sched = ws.read(cx).schedules.clone();
        assert_eq!(ws.read(cx).running_activity_count(cx), 0);

        let task = getcat_core::schedule::ScheduledTask {
            id: Ulid::generate(),
            name: "Daily ping".into(),
            enabled: true,
            target: getcat_core::schedule::ScheduleTarget::Request {
                saved_id: Ulid::generate(),
            },
            environment_id: None,
            trigger: getcat_core::schedule::ScheduleTrigger::Daily {
                hour: 9,
                minute: 0,
                weekdays: getcat_core::schedule::ALL_WEEKDAYS,
            },
            misfire: getcat_core::schedule::MisfirePolicy::Skip,
            max_runs: None,
            run_count: 0,
            persist_var_changes: false,
            notify_on_failure: true,
            created_at_ms: getcat_core::model::now_ms(),
            last_run_at_ms: None,
            recent_runs: Vec::new(),
        };
        let task_id = task.id;
        sched.update(cx, |s, cx| {
            s.create_task(task, cx);
        });
        let w = ws.read(cx);
        assert_eq!(w.running_activity_count(cx), 1);
        assert!(matches!(
            w.running_activities(cx).as_slice(),
            [crate::state::workspace::RunningActivity::Schedule { id, .. }] if *id == task_id
        ));

        ws.update(cx, |ws, cx| ws.stop_all_running(cx));
        assert_eq!(ws.read(cx).running_activity_count(cx), 0);
        ws.update(cx, |ws, cx| ws.resume_paused_schedules(cx));
        assert_eq!(ws.read(cx).running_activity_count(cx), 1);
    });
}

#[gpui_kit::test]
fn scheduled_execution_records_history_and_auto_disables_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = stream.flush();
        }
    });

    let cx = init(cx);
    let (ws, cx) = cx.add_window_view(Workspace::new);
    let saved = getcat_core::model::SavedRequest::new(
        "Health",
        RequestDraft {
            method: Method::Get,
            url: format!("http://{addr}/tick"),
            ..Default::default()
        },
    );
    let saved_id = saved.id;
    let task = getcat_core::schedule::ScheduledTask {
        id: Ulid::generate(),
        name: "Once Ping".into(),
        enabled: true,
        target: getcat_core::schedule::ScheduleTarget::Request { saved_id },
        environment_id: None,
        trigger: getcat_core::schedule::ScheduleTrigger::Once {
            at_ms: getcat_core::model::now_ms() + 3_600_000,
        },
        misfire: getcat_core::schedule::MisfirePolicy::Skip,
        max_runs: None,
        run_count: 0,
        persist_var_changes: false,
        notify_on_failure: true,
        created_at_ms: getcat_core::model::now_ms(),
        last_run_at_ms: None,
        recent_runs: Vec::new(),
    };
    let task_id = task.id;
    cx.update(|_, cx| {
        let sched = ws.read(cx).schedules.clone();
        sched.update(cx, |s, cx| {
            s.set_saved(std::rc::Rc::new(vec![saved]));
            s.create_task(task, cx);
            s.run_now(task_id, cx);
        });
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let done = cx.read(|cx| {
            ws.read(cx)
                .schedules
                .read(cx)
                .task(task_id)
                .is_some_and(|t| t.run_count == 1)
        });
        if done || std::time::Instant::now() > deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cx.update(|_, cx| {
        let w = ws.read(cx);
        let t = w.schedules.read(cx).task(task_id).unwrap();
        assert_eq!(t.run_count, 1);
        assert!(!t.enabled);
        assert!(
            w.history()
                .iter()
                .any(|h| h.schedule_id == Some(task_id) && h.status == Some(200))
        );
    });
    let _ = handle.join();
}

#[test]
fn request_section_settings_round_trip() {
    for (ix, s) in crate::state::request_tab::RequestSection::ALL
        .iter()
        .enumerate()
    {
        assert_eq!(s.index(), ix);
        assert_eq!(
            crate::state::request_tab::RequestSection::from_index(ix),
            *s
        );
    }
    assert!(
        crate::state::request_tab::RequestSection::ALL
            .contains(&crate::state::request_tab::RequestSection::Settings)
    );
}

#[gpui_kit::test]
fn mcp_connect_and_invoke_record_history_without_secret_leak(cx: &mut TestAppContext) {
    use crate::state::mcp::{CallState, McpPhase};
    use getcat_core::history::{HistoryProtocol, HistoryStatusGroup};

    cx.executor().allow_parking();
    let (cx, _store, _dir) = init_with_store(cx);
    let url = mcp_fake_server();
    cx.update(|_, app| {
        variables::update(app, |s| {
            let mut env = Environment::new("dev");
            env.variables.push(Variable::new("secret_tok", "real-key"));
            s.active_environment = Some(env.id);
            s.environments.push(env);
        });
    });

    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    set_kind(&tab, RequestKind::Mcp, cx);
    change_url(&tab, &url, cx);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.auth.update(cx, |a, cx| {
                a.set_config(
                    &AuthConfig::Bearer {
                        token: "{{secret_tok}}".into(),
                    },
                    window,
                    cx,
                );
            });
            t.send(window, cx);
        });
    });
    wait_mcp_settled(&tab, cx);
    cx.read(|app| {
        let phase = tab.read(app).mcp.as_ref().unwrap().read(app).phase.clone();
        assert!(matches!(phase, McpPhase::Connected { .. }), "{phase:?}");
    });

    // Select first tool ("add") and invoke it via tab.send.
    let mcp = cx.read(|app| tab.read(app).mcp.clone().unwrap());
    cx.update(|window, cx| {
        mcp.update(cx, |s, cx| {
            s.select(0, window, cx);
            if let Some(row) = s.form.first() {
                row.input.update(cx, |i, cx| i.set_value("2", window, cx));
            }
            if let Some(row) = s.form.get(1) {
                row.input.update(cx, |i, cx| i.set_value("3", window, cx));
            }
        });
        tab.update(cx, |t, cx| t.send(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| !matches!(mcp.read(app).call, CallState::Idle | CallState::Running))
    });
    cx.run_until_parked();

    cx.read(|app| {
        let history = ws.read(app).history();
        assert_eq!(history.len(), 2, "expected connect + tool invoke entries");

        let invoke_entry = &history[0];
        let connect_entry = &history[1];
        assert_eq!(
            HistoryProtocol::classify(connect_entry),
            HistoryProtocol::Mcp
        );
        assert_eq!(connect_entry.status_label.as_deref(), Some("Connected"));
        assert!(connect_entry.is_success());
        assert!(
            connect_entry
                .detail
                .as_deref()
                .is_some_and(|d| d.starts_with("connect"))
        );

        assert_eq!(
            HistoryProtocol::classify(invoke_entry),
            HistoryProtocol::Mcp
        );
        assert_eq!(invoke_entry.status_label.as_deref(), Some("OK"));
        assert_eq!(invoke_entry.detail.as_deref(), Some("tool: add"));
        assert!(invoke_entry.is_success());
        assert!(HistoryStatusGroup::Success.matches(invoke_entry));
        assert!(!HistoryStatusGroup::Error.matches(invoke_entry));

        // Raw variable template must be preserved, never expanded secret.
        assert_eq!(
            invoke_entry.draft.auth,
            AuthConfig::Bearer {
                token: "{{secret_tok}}".into()
            }
        );
        assert_eq!(
            connect_entry.draft.auth,
            AuthConfig::Bearer {
                token: "{{secret_tok}}".into()
            }
        );
    });

    let invoke_id = cx.read(|app| ws.read(app).history()[0].id);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_history_entry(invoke_id, window, cx));
    });
    cx.read(|app| {
        assert_eq!(ws.read(app).active_tab().read(app).kind, RequestKind::Mcp);
    });
}

#[gpui_kit::test]
fn non_http_history_filters_renders_and_reopens(cx: &mut TestAppContext) {
    use crate::state::request_tab::{HistoryContext, push_protocol_history};
    use getcat_core::history::{HistoryProtocol, HistoryStatusGroup};
    use getcat_core::mcp::McpTransport;

    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));

    let ctx_for = |draft: RequestDraft| HistoryContext {
        draft,
        folder: None,
        saved_id: None,
        saved_name: None,
        env_id: None,
        env_name: None,
        workspace_token: Default::default(),
    };

    cx.update(|_, cx| {
        let mut mcp_draft = RequestDraft {
            kind: RequestKind::Mcp,
            ..Default::default()
        };
        mcp_draft.mcp.transport = McpTransport::Stdio;
        mcp_draft.mcp.stdio.command = "npx".into();
        mcp_draft.mcp.stdio.args = vec!["-y".into(), "demo-mcp".into()];
        push_protocol_history(
            ctx_for(mcp_draft),
            None,
            Some("OK".into()),
            Some("tool: search".into()),
            15,
            None,
            None,
            cx,
        );

        let grpc_draft = RequestDraft {
            kind: RequestKind::Grpc,
            url: "grpcs://grpc.test:443".into(),
            ..Default::default()
        };
        push_protocol_history(
            ctx_for(grpc_draft),
            None,
            Some("UNAVAILABLE (14)".into()),
            Some("pkg.Svc/Call".into()),
            42,
            None,
            Some("server down".into()),
            cx,
        );

        let diag_draft = RequestDraft {
            kind: RequestKind::Diagnostics,
            url: "example.com".into(),
            ..Default::default()
        };
        push_protocol_history(
            ctx_for(diag_draft),
            None,
            Some("Done".into()),
            None,
            120,
            None,
            None,
            cx,
        );

        let mut s3_draft = RequestDraft {
            kind: RequestKind::S3,
            ..Default::default()
        };
        s3_draft.s3.endpoint = "https://s3.test".into();
        s3_draft.s3.bucket = "media".into();
        push_protocol_history(
            ctx_for(s3_draft),
            Some(200),
            None,
            Some("ListObjectsV2 · media".into()),
            30,
            None,
            None,
            cx,
        );
    });
    cx.run_until_parked();

    cx.read(|app| {
        assert_eq!(ws.read(app).history().len(), 4);
    });

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section(SidebarSection::History, cx);
            ws.set_history_status_filter(Some(HistoryStatusGroup::Error), cx);
        });
    });
    cx.read(|app| {
        let vis = ws.read(app).visible_history();
        assert_eq!(vis.len(), 1);
        assert_eq!(HistoryProtocol::classify(vis[0]), HistoryProtocol::Grpc);
    });

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.set_history_status_filter(Some(HistoryStatusGroup::Success), cx);
        });
    });
    cx.read(|app| {
        assert_eq!(ws.read(app).visible_history().len(), 3);
    });

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.reset_history_filters(cx);
        });
    });
    cx.draw(
        gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
        gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(760.)),
        |_, _| ws.clone().into_any_element(),
    );

    let mcp_id = cx.read(|app| {
        ws.read(app)
            .history()
            .iter()
            .find(|h| h.draft.kind == RequestKind::Mcp)
            .unwrap()
            .id
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_history_entry(mcp_id, window, cx));
    });
    cx.read(|app| {
        assert_eq!(ws.read(app).active_tab().read(app).kind, RequestKind::Mcp);
    });
}

#[gpui_kit::test]
fn ws_opened_then_error_records_single_history_entry(cx: &mut TestAppContext) {
    use getcat_core::ws::WsEvent;

    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let tab = cx.read(|app| ws.read(app).active_tab());
    set_kind(&tab, RequestKind::WebSocket, cx);
    change_url(&tab, "ws://127.0.0.1:9999/ws", cx);
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.ws.set_history_ctx_for_test(t.snapshot_history_context(cx));
            let generation = t.ws.generation();
            t.ws_apply(
                generation,
                WsEvent::Opened {
                    status: 101,
                    headers: Vec::new(),
                },
                cx,
            );
            t.ws_apply(generation, WsEvent::Error("reset by peer".into()), cx);
        });
    });
    cx.run_until_parked();
    cx.read(|app| {
        let history = ws.read(app).history();
        assert_eq!(
            history.len(),
            1,
            "post-connect error must not duplicate entry"
        );
        assert_eq!(history[0].status_label.as_deref(), Some("Connected"));
        assert!(history[0].is_success());
    });
}

#[gpui_kit::test]
fn mcp_server_drawer_anchors_to_left_rail_and_closes_on_overlay(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    draw_window(cx);

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.toggle_mcp_server_drawer(window, cx));
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(220));
    draw_window(cx);

    cx.read(|app| assert!(ws.read(app).is_mcp_server_open()));
    let rail = cx
        .debug_bounds("sidebar-rail")
        .expect("left rail must stay mounted when MCP drawer is open");
    let drawer = cx
        .debug_bounds("mcp-server-drawer")
        .expect("MCP drawer should be mounted");
    assert!(rail.size.width > px(0.));
    assert!(drawer.size.width > px(0.));
    assert!(
        (drawer.left() - rail.right()).abs() <= px(0.5),
        "MCP drawer left ({:?}) must touch left rail right ({:?})",
        drawer.left(),
        rail.right()
    );

    // Click scrim overlay to the right of the drawer to close.
    let overlay_pt = point(drawer.right() + px(40.), drawer.center().y);
    cx.simulate_click(overlay_pt, Modifiers::none());
    draw_window(cx);
    cx.read(|app| assert!(!ws.read(app).is_mcp_server_open()));

    // Wait for exit animation to unmount the drawer.
    cx.executor().advance_clock(Duration::from_millis(220));
    draw_window(cx);
    assert!(cx.debug_bounds("mcp-server-drawer").is_none());

    // Toggle open and closed via toggle_mcp_server_drawer.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.toggle_mcp_server_drawer(window, cx));
    });
    cx.read(|app| assert!(ws.read(app).is_mcp_server_open()));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.toggle_mcp_server_drawer(window, cx));
    });
    cx.read(|app| assert!(!ws.read(app).is_mcp_server_open()));
}

#[gpui_kit::test]
fn mcp_server_drawer_and_tool_drawer_are_mutually_exclusive(cx: &mut TestAppContext) {
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    draw_window(cx);

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_mcp_server_drawer(window, cx));
    });
    cx.read(|app| {
        assert!(ws.read(app).is_mcp_server_open());
        assert_eq!(ws.read(app).open_tool(), None);
    });

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::CodeGen, window, cx)
        });
    });
    cx.read(|app| {
        assert!(!ws.read(app).is_mcp_server_open());
        assert_eq!(ws.read(app).open_tool(), Some(ToolSection::CodeGen));
    });

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_mcp_server_drawer(window, cx));
    });
    cx.read(|app| {
        assert!(ws.read(app).is_mcp_server_open());
        assert_eq!(ws.read(app).open_tool(), None);
    });
}

#[gpui_kit::test]
fn palette_mcp_server_command_opens_drawer(cx: &mut TestAppContext) {
    use crate::state::palette::{PaletteCommand, PaletteItem};

    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);
    draw_window(cx);

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.run_palette_item(PaletteItem::Command(PaletteCommand::McpServer), window, cx)
        });
    });
    cx.read(|app| assert!(ws.read(app).is_mcp_server_open()));
}

#[gpui_kit::test]
fn mcp_server_sheet_renders_tabs_scopes_capabilities_and_english_prompt(cx: &mut TestAppContext) {
    use crate::ui::mcp_server_sheet::{McpServerScope, McpServerSheet, McpServerTab};
    use gpui_kit::component::ThemeMode;

    let _locale = crate::i18n::locale_test_lock();
    let previous = rust_i18n::locale().to_string();
    let cx = init(cx);
    cx.update(|_, _| rust_i18n::set_locale("zh-CN"));

    let (sheet, cx) = cx.add_window_view(|_, cx| McpServerSheet::new(cx));
    cx.update(|_, cx| {
        sheet.update(cx, |s, cx| {
            s.set_active_workspace_for_test(Some("Team API".to_string()), cx);
            s.set_scope_for_test(McpServerScope::CurrentWorkspace, cx);
        });
    });

    // Default tab is Prompt, stays English even under zh-CN locale, and includes the active workspace.
    cx.read(|app| {
        let s = sheet.read(app);
        assert_eq!(s.tab(), McpServerTab::Prompt);
        let text = s.active_text();
        assert!(text.contains("Please add the GetCat local read-only MCP server"));
        assert!(text.contains("list_workspaces"));
        assert!(text.contains("Team API"));
    });

    // Switching scope to AllWorkspaces omits --workspace.
    cx.update(|_, cx| {
        sheet.update(cx, |s, cx| {
            s.set_scope_for_test(McpServerScope::AllWorkspaces, cx);
        });
    });
    cx.read(|app| {
        let s = sheet.read(app);
        assert_eq!(s.scope(), McpServerScope::AllWorkspaces);
        assert!(!s.active_text().contains("--workspace"));
    });

    // Draw every tab and expanded capabilities in both light and dark themes.
    for tab in [McpServerTab::Prompt, McpServerTab::Json, McpServerTab::Cli] {
        cx.update(|_, cx| {
            sheet.update(cx, |s, cx| s.set_tab_for_test(tab, cx));
        });
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|_, cx| Theme::change(mode, None, cx));
            cx.draw(point(px(0.), px(0.)), size(px(480.), px(640.)), |_, _| {
                sheet.clone().into_any_element()
            });
        }
    }

    cx.update(|_, cx| {
        sheet.update(cx, |s, cx| {
            s.set_tab_for_test(McpServerTab::Prompt, cx);
            s.toggle_capabilities_for_test(cx);
        });
    });
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        cx.update(|_, cx| Theme::change(mode, None, cx));
        cx.draw(point(px(0.), px(0.)), size(px(480.), px(800.)), |_, _| {
            sheet.clone().into_any_element()
        });
    }

    rust_i18n::set_locale(&previous);
}

/// Root-wrapped Workspace with `WorkspacesHandle` installed so Git capsule, left rail,
/// and external workspace switching can be exercised end-to-end.
fn workspace_with_handle_in_root_window(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, &mut VisualTestContext, TempDir) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = crate::state::workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::new(RefCell::new(None));
    let slot_for_root = slot.clone();
    let (_, visual_cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::restore(loaded, window, cx));
        *slot_for_root.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = slot
        .borrow_mut()
        .take()
        .expect("workspace created inside root view");
    visual_cx.run_until_parked();
    (ws, visual_cx, dir)
}

#[gpui_kit::test]
fn git_capsule_and_rail_button_appear_only_for_git_external_workspace(cx: &mut TestAppContext) {
    use getcat_core::workspace::git::{git_init_repo, inspect_git_dir};

    let (ws, cx, dir) = workspace_with_handle_in_root_window(cx);
    draw_window(cx);

    // Default managed workspace is not Git-backed: topbar capsule and rail button stay hidden.
    cx.read(|app| assert!(ws.read(app).active_git_workspace_dir(app).is_none()));
    assert!(cx.debug_bounds("titlebar-git-capsule").is_none());
    assert!(cx.debug_bounds("rail-git").is_none());

    // Initialize a fresh Git repository with optional origin, verify preflight, and switch to it.
    let repo_dir = dir.path().join("team-git-api");
    let init_info = git_init_repo(
        &repo_dir,
        "main",
        Some("https://github.com/acme/api-workspace.git"),
    )
    .unwrap();
    assert!(init_info.is_git_repo);
    assert_eq!(init_info.branch.as_deref(), Some("main"));
    let inspection = inspect_git_dir(&repo_dir);
    assert!(inspection.is_git_repo);
    assert_eq!(inspection.branch.as_deref(), Some("main"));
    assert_eq!(
        inspection.remote_origin.as_deref(),
        Some("https://github.com/acme/api-workspace.git")
    );

    cx.update(|window, cx| {
        crate::state::workspaces::create_external(
            "Team Git API",
            None,
            &repo_dir,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).active_git_workspace_dir(app).is_some())
    });
    draw_window(cx);

    assert!(
        cx.debug_bounds("titlebar-git-capsule").is_some(),
        "Git capsule should render in the titlebar for Git-backed workspaces"
    );
    assert!(
        cx.debug_bounds("rail-git").is_some(),
        "Git button should render in the left rail for Git-backed workspaces"
    );

    // Regression: external Git-backed workspaces whose registry entry has `sync: None`
    // (e.g. `.git` initialized after creation or pre-existing external folders) must still
    // surface Git controls in both the titlebar and left rail.
    cx.update(|_window, cx| {
        let handle = cx.global_mut::<crate::state::workspaces::WorkspacesHandle>();
        let active_id = handle.registry.active_workspace_id.unwrap();
        let entry = handle.registry.get_mut(active_id).unwrap();
        entry.sync = getcat_core::workspace::WorkspaceSyncConfig::None;
    });
    draw_window(cx);
    cx.read(|app| assert!(ws.read(app).active_git_workspace_dir(app).is_some()));
    assert!(
        cx.debug_bounds("titlebar-git-capsule").is_some(),
        "Git capsule should stay visible for external Git repos with sync=None"
    );
    assert!(
        cx.debug_bounds("rail-git").is_some(),
        "Git rail button should stay visible for external Git repos with sync=None"
    );
}

#[gpui_kit::test]
fn git_drawer_anchors_to_left_rail_and_is_mutually_exclusive_with_other_drawers(
    cx: &mut TestAppContext,
) {
    use crate::ui::git_drawer::GitDrawerTab;
    use getcat_core::workspace::git::git_init_repo;

    let (ws, cx, dir) = workspace_with_handle_in_root_window(cx);
    let repo_dir = dir.path().join("git-drawer-repo");
    git_init_repo(&repo_dir, "main", None).unwrap();

    cx.update(|window, cx| {
        crate::state::workspaces::create_external(
            "Git Drawer WS",
            None,
            &repo_dir,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).active_git_workspace_dir(app).is_some())
    });
    draw_window(cx);

    // Open Git drawer and check it anchors flush against the left rail.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.toggle_git_drawer(window, cx));
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(220));
    draw_window(cx);

    cx.read(|app| assert!(ws.read(app).is_git_drawer_open()));
    let rail = cx
        .debug_bounds("sidebar-rail")
        .expect("left rail must stay mounted when Git drawer is open");
    let drawer = cx
        .debug_bounds("git-drawer")
        .expect("Git drawer should be mounted");
    assert!(
        (drawer.left() - rail.right()).abs() <= px(0.5),
        "Git drawer left ({:?}) must touch left rail right ({:?})",
        drawer.left(),
        rail.right()
    );

    // Opening a tool drawer closes the Git drawer.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tool_section(ToolSection::CodeGen, window, cx)
        });
    });
    cx.read(|app| {
        assert!(!ws.read(app).is_git_drawer_open());
        assert_eq!(ws.read(app).open_tool(), Some(ToolSection::CodeGen));
    });

    // Opening the Git drawer closes the tool drawer and switches to the requested tab.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_git_drawer(Some(GitDrawerTab::Graph), window, cx)
        });
    });
    cx.read(|app| {
        assert!(ws.read(app).is_git_drawer_open());
        assert_eq!(ws.read(app).open_tool(), None);
        assert_eq!(ws.read(app).overview_git.drawer_tab, GitDrawerTab::Graph);
    });

    // Opening the MCP server drawer closes the Git drawer.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_mcp_server_drawer(window, cx));
    });
    cx.read(|app| {
        assert!(!ws.read(app).is_git_drawer_open());
        assert!(ws.read(app).is_mcp_server_open());
    });

    // Re-open Git drawer and click the scrim overlay to the right to dismiss it.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_git_drawer(None, window, cx));
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(220));
    draw_window(cx);
    let drawer = cx
        .debug_bounds("git-drawer")
        .expect("Git drawer should be mounted before scrim click");
    let overlay_pt = point(drawer.right() + px(40.), drawer.center().y);
    cx.simulate_click(overlay_pt, Modifiers::none());
    draw_window(cx);
    cx.read(|app| assert!(!ws.read(app).is_git_drawer_open()));
}

#[gpui_kit::test]
fn git_drawer_autofill_commit_and_tabs_render_in_light_and_dark_themes(cx: &mut TestAppContext) {
    use crate::ui::git_drawer::GitDrawerTab;
    use getcat_core::workspace::git::git_init_repo;
    use gpui_kit::component::ThemeMode;
    use std::process::Command;

    let (ws, cx, dir) = workspace_with_handle_in_root_window(cx);
    let repo_dir = dir.path().join("git-commit-flow");
    git_init_repo(&repo_dir, "main", None).unwrap();

    // Ensure git user identity is configured locally so commits succeed in isolated environments.
    assert!(
        Command::new("git")
            .args(["config", "user.name", "GetCat Tester"])
            .current_dir(&repo_dir)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.email", "tester@getcat.local"])
            .current_dir(&repo_dir)
            .status()
            .unwrap()
            .success()
    );

    cx.update(|window, cx| {
        crate::state::workspaces::create_external(
            "Commit Flow WS",
            None,
            &repo_dir,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).active_git_workspace_dir(app).is_some())
    });

    // Save a request and flush writes to disk so Git detects dirty entries.
    save_new(&ws, "List Users", "https://api.acme.test/users", None, cx);
    cx.read(|app| {
        if let Some(st) = store::store(app) {
            assert!(st.flush());
        }
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            ws.read(app)
                .overview_git
                .status
                .as_ref()
                .is_some_and(|s| !s.entries.is_empty())
        })
    });

    // Auto-fill commit message and commit changes.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_auto_fill_commit_message(window, cx);
            let msg = ws.overview_git.commit_input.read(cx).value().to_string();
            assert!(
                !msg.trim().is_empty(),
                "auto-filled message must not be empty"
            );
            ws.git_commit_with_options(false, false, window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none()
                && !g.commits.is_empty()
                && g.status.as_ref().is_some_and(|s| s.entries.is_empty())
        })
    });

    // Select the commit, open the inspector pane, and render all 3 tabs in Light and Dark themes.
    let head_sha = cx.read(|app| ws.read(app).overview_git.commits[0].sha.clone());
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.select_git_commit(head_sha.clone(), cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).overview_git.commit_detail.is_some())
    });

    for tab in [
        GitDrawerTab::Changes,
        GitDrawerTab::Graph,
        GitDrawerTab::Branches,
    ] {
        cx.update(|_, cx| {
            ws.update(cx, |ws, cx| ws.set_git_drawer_tab(tab, cx));
        });
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|_, cx| Theme::change(mode, None, cx));
            draw_window(cx);
        }
    }
}

#[gpui_kit::test]
fn git_branch_create_checkout_discard_pull_and_conflict_ops_do_not_reenter_workspace(
    cx: &mut TestAppContext,
) {
    use crate::ui::git_drawer::GitDrawerTab;
    use getcat_core::workspace::git::{ConflictSide, git_init_repo};
    use std::process::Command;

    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let (ws, cx, dir) = workspace_with_handle_in_root_window(cx);

    // 1. Set up a bare upstream remote and a local Git repo shaped like a real user workspace
    //    (README.md + workspace files + origin/main).
    let bare_dir = dir.path().join("upstream.git");
    std::fs::create_dir_all(&bare_dir).unwrap();
    run_git(&bare_dir, &["init", "--bare"]);

    let repo_dir = dir.path().join("my-getcat-clone");
    let bare_url = bare_dir.to_string_lossy().to_string();
    git_init_repo(&repo_dir, "main", Some(&bare_url)).unwrap();
    run_git(&repo_dir, &["config", "user.name", "GetCat Tester"]);
    run_git(&repo_dir, &["config", "user.email", "tester@getcat.local"]);
    std::fs::write(repo_dir.join("README.md"), "# Team API\n").unwrap();
    run_git(&repo_dir, &["add", "README.md"]);
    run_git(&repo_dir, &["commit", "-m", "Initial commit"]);
    run_git(&repo_dir, &["push", "-u", "origin", "main"]);

    cx.update(|window, cx| {
        crate::state::workspaces::create_external("Git-x", None, &repo_dir, ws.clone(), window, cx)
            .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).active_git_workspace_dir(app).is_some())
    });

    // Save an initial request and commit it so we have tracked workspace JSON files.
    save_new(&ws, "Get Health", "https://api.acme.test/health", None, cx);
    cx.read(|app| {
        if let Some(st) = store::store(app) {
            assert!(st.flush());
        }
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.refresh_overview_git_status(cx);
            ws.overview_git
                .commit_input
                .update(cx, |i, cx| i.set_value("chore: initial api", window, cx));
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            ws.read(app)
                .overview_git
                .status
                .as_ref()
                .is_some_and(|s| !s.entries.is_empty())
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_commit_with_options(false, true, window, cx)
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| s.entries.is_empty())
        })
    });

    // 2. Branch creation via TitleBar Quick Git Popover click.
    draw_window(cx);
    let branch_btn = cx
        .debug_bounds("titlebar-git-branch")
        .expect("titlebar branch segment should be rendered");
    cx.simulate_click(branch_btn.center(), Modifiers::none());
    draw_window(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.overview_git
                .new_branch_input
                .update(cx, |i, cx| i.set_value("feat/popover-branch", window, cx));
        });
    });
    draw_window(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_create_branch_from_input(None, window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none()
                && g.status
                    .as_ref()
                    .is_some_and(|s| s.branch == "feat/popover-branch")
        })
    });

    // 3. Branch creation from Git Drawer Branches tab.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_git_drawer(Some(GitDrawerTab::Branches), window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).overview_git.busy.is_none())
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.overview_git
                .new_branch_input
                .update(cx, |i, cx| i.set_value("feat/drawer-branch", window, cx));
            ws.git_create_branch_from_input(None, window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none()
                && g.status
                    .as_ref()
                    .is_some_and(|s| s.branch == "feat/drawer-branch")
        })
    });

    // 4. Checkout back to `main`.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_checkout_branch_action("main".to_string(), window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| s.branch == "main")
        })
    });

    // 5. Discard an untracked workspace file.
    save_new(&ws, "Temp Request", "https://api.acme.test/tmp", None, cx);
    cx.read(|app| {
        if let Some(st) = store::store(app) {
            assert!(st.flush());
        }
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.refresh_overview_git_status(cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            ws.read(app)
                .overview_git
                .status
                .as_ref()
                .is_some_and(|s| s.entries.iter().any(|e| e.entity_kind == "request"))
        })
    });
    let rel_to_discard = cx.read(|app| {
        ws.read(app)
            .overview_git
            .status
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .find(|e| e.entity_kind == "request")
            .unwrap()
            .rel_path
            .clone()
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_discard_entry_action(rel_to_discard.clone(), "Temp Request".into(), window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none()
                && g.status
                    .as_ref()
                    .is_some_and(|s| !s.entries.iter().any(|e| e.rel_path == rel_to_discard))
        })
    });

    // 6. Clean Pull against origin/main.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_pull_overview(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).overview_git.busy.is_none())
    });

    // 7. Create a diverging remote commit on CATALOG.md to exercise pull conflict -> resolve ->
    //    rebase continue AND rebase abort without re-entering Workspace.
    let peer_dir = dir.path().join("peer-clone");
    run_git(
        dir.path(),
        &[
            "clone",
            "-b",
            "main",
            &bare_url,
            &peer_dir.to_string_lossy(),
        ],
    );
    run_git(&peer_dir, &["config", "user.name", "Peer"]);
    run_git(&peer_dir, &["config", "user.email", "peer@getcat.local"]);
    run_git(&peer_dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(peer_dir.join("CATALOG.md"), "# Remote Catalog v2\n").unwrap();
    run_git(&peer_dir, &["add", "CATALOG.md"]);
    run_git(&peer_dir, &["commit", "-m", "peer update catalog"]);
    run_git(&peer_dir, &["push", "origin", "main"]);

    std::fs::write(repo_dir.join("CATALOG.md"), "# Local Catalog v2\n").unwrap();
    run_git(&repo_dir, &["add", "CATALOG.md"]);
    run_git(&repo_dir, &["commit", "-m", "local update catalog"]);

    // Pull hits rebase conflict -> verify rebase_abort recovers cleanly.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_pull_overview(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.rebase_in_progress
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_rebase_abort_action(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && !g.rebase_in_progress
        })
    });

    // Pull again -> resolve conflict with Ours -> rebase continue completes cleanly.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_pull_overview(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none()
                && g.rebase_in_progress
                && g.status.as_ref().is_some_and(|s| s.has_conflicts)
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_resolve_conflict_action(
                "CATALOG.md".into(),
                "CATALOG.md".into(),
                ConflictSide::Ours,
                window,
                cx,
            );
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| !s.has_conflicts)
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_rebase_continue_action(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && !g.rebase_in_progress
        })
    });
}

#[gpui_kit::test]
fn git_push_new_branch_without_upstream_and_commit_push_partial_failure(cx: &mut TestAppContext) {
    use getcat_core::workspace::git::git_init_repo;
    use std::process::Command;

    let _locale_guard = crate::i18n::locale_test_lock();
    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let (ws, cx, dir) = workspace_with_handle_in_root_window(cx);
    let bare_dir = dir.path().join("upstream-feat.git");
    std::fs::create_dir_all(&bare_dir).unwrap();
    run_git(&bare_dir, &["init", "--bare"]);
    let bare_url = bare_dir.to_string_lossy().to_string();

    let repo_dir = dir.path().join("feat-dev2-ws");
    git_init_repo(&repo_dir, "main", Some(&bare_url)).unwrap();
    run_git(&repo_dir, &["config", "user.name", "GetCat Tester"]);
    run_git(&repo_dir, &["config", "user.email", "tester@getcat.local"]);
    std::fs::write(repo_dir.join("README.md"), "# API\n").unwrap();
    run_git(&repo_dir, &["add", "README.md"]);
    run_git(&repo_dir, &["commit", "-m", "initial"]);
    run_git(&repo_dir, &["push", "-u", "origin", "main"]);

    cx.update(|window, cx| {
        crate::state::workspaces::create_external(
            "Feat Dev2 WS",
            None,
            &repo_dir,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.is_some()
        })
    });

    // 1. Create a new local branch `feat/dev2` (no upstream yet).
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.overview_git
                .new_branch_input
                .update(cx, |i, cx| i.set_value("feat/dev2", window, cx));
            ws.git_create_branch_from_input(None, window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| s.branch == "feat/dev2")
        })
    });
    cx.read(|app| {
        let g = &ws.read(app).overview_git;
        let s = g.status.as_ref().unwrap();
        assert!(s.has_remote);
        assert!(!s.has_upstream);
        assert!(g.needs_publish());
        assert!(g.can_push());
        assert!(g.can_commit_and_push());
        assert!(
            g.new_branch_input.read(app).value().is_empty(),
            "new_branch_input must be cleared after successful creation"
        );
    });

    // 2. Save a request WITHOUT manually flushing store -> Git commit must flush Store first,
    //    commit locally, and automatically publish `feat/dev2` with `--set-upstream`!
    save_new(&ws, "Dev2 Endpoint", "https://api.acme.test/dev2", None, cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.overview_git
                .commit_input
                .update(cx, |i, cx| i.set_value("feat: add dev2", window, cx));
            ws.git_commit_with_options(false, true, window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none()
                && g.status
                    .as_ref()
                    .is_some_and(|s| s.entries.is_empty() && s.has_upstream)
        })
    });
    cx.read(|app| {
        let g = &ws.read(app).overview_git;
        assert!(
            matches!(g.feedback, Some(Ok(_))),
            "expected publish commit & push success, got {:?}",
            g.feedback
        );
        assert!(!g.needs_publish());
        assert!(g.commit_input.read(app).value().is_empty());
    });
    let remote_refs = run_git(&bare_dir, &["branch", "--list", "feat/dev2"]);
    assert!(
        remote_refs.contains("feat/dev2"),
        "bare remote should contain published feat/dev2 branch"
    );

    // 3. Commit & Push partial failure: push a peer commit to origin/feat/dev2 so our push is
    //    rejected as non-fast-forward. Local commit MUST succeed, clear commit_input, update
    //    commits list, and surface combined committed+push-failed feedback.
    let peer_dir = dir.path().join("peer-feat-dev2");
    run_git(
        dir.path(),
        &[
            "clone",
            "-b",
            "feat/dev2",
            &bare_url,
            &peer_dir.to_string_lossy(),
        ],
    );
    run_git(&peer_dir, &["config", "user.name", "Peer"]);
    run_git(&peer_dir, &["config", "user.email", "peer@getcat.local"]);
    run_git(&peer_dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(peer_dir.join("PEER.md"), "remote change\n").unwrap();
    run_git(&peer_dir, &["add", "PEER.md"]);
    run_git(&peer_dir, &["commit", "-m", "peer commit"]);
    run_git(&peer_dir, &["push", "origin", "feat/dev2"]);

    let commits_before = cx.read(|app| ws.read(app).overview_git.commits.len());
    save_new(
        &ws,
        "Local Dev2 Endpoint",
        "https://api.acme.test/dev2-local",
        None,
        cx,
    );
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.overview_git.commit_input.update(cx, |i, cx| {
                i.set_value("feat: local commit before rejected push", window, cx)
            });
            ws.git_commit_with_options(false, true, window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.commits.len() > commits_before
        })
    });
    cx.read(|app| {
        let g = &ws.read(app).overview_git;
        assert!(
            g.commit_input.read(app).value().is_empty(),
            "commit_input must be cleared when commit succeeded even if push failed"
        );
        match &g.feedback {
            Some(Err(msg)) => {
                assert!(
                    msg.contains("Committed") && msg.contains("push failed"),
                    "partial failure feedback should mention both commit SHA and push failure, got: {msg}"
                );
            }
            other => panic!("expected partial failure Err feedback, got {other:?}"),
        }
    });
}

#[gpui_kit::test]
fn git_rebase_keep_local_vs_take_remote_and_merge_conflict_continue_abort(cx: &mut TestAppContext) {
    use getcat_core::workspace::git::{ConflictSide, GitInProgressOp, git_init_repo};
    use std::process::Command;

    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let (ws, cx, dir) = workspace_with_handle_in_root_window(cx);
    let bare_dir = dir.path().join("upstream-conflict.git");
    std::fs::create_dir_all(&bare_dir).unwrap();
    run_git(&bare_dir, &["init", "--bare"]);
    let bare_url = bare_dir.to_string_lossy().to_string();

    let repo_dir = dir.path().join("conflict-ws");
    git_init_repo(&repo_dir, "main", Some(&bare_url)).unwrap();
    run_git(&repo_dir, &["config", "user.name", "GetCat Tester"]);
    run_git(&repo_dir, &["config", "user.email", "tester@getcat.local"]);
    run_git(&repo_dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo_dir.join("CATALOG.md"), "# Base Catalog\n").unwrap();
    run_git(&repo_dir, &["add", "CATALOG.md"]);
    run_git(&repo_dir, &["commit", "-m", "base catalog"]);
    run_git(&repo_dir, &["push", "-u", "origin", "main"]);

    cx.update(|window, cx| {
        crate::state::workspaces::create_external(
            "Conflict WS",
            None,
            &repo_dir,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).overview_git.busy.is_none())
    });

    // Diverge CATALOG.md between peer and local.
    let peer_dir = dir.path().join("peer-conflict");
    run_git(
        dir.path(),
        &[
            "clone",
            "-b",
            "main",
            &bare_url,
            &peer_dir.to_string_lossy(),
        ],
    );
    run_git(&peer_dir, &["config", "user.name", "Peer"]);
    run_git(&peer_dir, &["config", "user.email", "peer@getcat.local"]);
    run_git(&peer_dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(peer_dir.join("CATALOG.md"), "# Remote Catalog v2\n").unwrap();
    run_git(&peer_dir, &["add", "CATALOG.md"]);
    run_git(&peer_dir, &["commit", "-m", "remote catalog"]);
    run_git(&peer_dir, &["push", "origin", "main"]);

    std::fs::write(repo_dir.join("CATALOG.md"), "# Local Catalog v2\n").unwrap();
    run_git(&repo_dir, &["add", "CATALOG.md"]);
    run_git(&repo_dir, &["commit", "-m", "local catalog"]);

    // 1. Rebase conflict -> Keep Local (`ConflictSide::Ours`) MUST preserve Local content!
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_pull_overview(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.in_progress_op == GitInProgressOp::Rebase
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_resolve_conflict_action(
                "CATALOG.md".into(),
                "CATALOG.md".into(),
                ConflictSide::Ours,
                window,
                cx,
            );
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| !s.has_conflicts)
        })
    });
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("CATALOG.md"))
            .unwrap()
            .replace("\r\n", "\n"),
        "# Local Catalog v2\n",
        "Keep Local during rebase must preserve local changes"
    );
    // Abort to test Take Remote next.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_abort_in_progress_action(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.in_progress_op == GitInProgressOp::None
        })
    });

    // 2. Rebase conflict -> Take Remote (`ConflictSide::Theirs`) MUST take Remote content!
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_pull_overview(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.in_progress_op == GitInProgressOp::Rebase
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_resolve_conflict_action(
                "CATALOG.md".into(),
                "CATALOG.md".into(),
                ConflictSide::Theirs,
                window,
                cx,
            );
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| !s.has_conflicts)
        })
    });
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("CATALOG.md"))
            .unwrap()
            .replace("\r\n", "\n"),
        "# Remote Catalog v2\n",
        "Take Remote during rebase must take remote changes"
    );
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_continue_in_progress_action(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.in_progress_op == GitInProgressOp::None
        })
    });

    // 3. Merge conflict -> detect `GitInProgressOp::Merge`, abort, then resolve & complete merge.
    run_git(&repo_dir, &["checkout", "-b", "merge-src"]);
    std::fs::write(repo_dir.join("CATALOG.md"), "# Branch A Catalog\n").unwrap();
    run_git(&repo_dir, &["add", "CATALOG.md"]);
    run_git(&repo_dir, &["commit", "-m", "branch A"]);
    run_git(&repo_dir, &["checkout", "main"]);
    std::fs::write(repo_dir.join("CATALOG.md"), "# Main Branch Catalog\n").unwrap();
    run_git(&repo_dir, &["add", "CATALOG.md"]);
    run_git(&repo_dir, &["commit", "-m", "main edit"]);

    let merge_out = Command::new("git")
        .args(["merge", "merge-src"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    assert!(!merge_out.status.success(), "expected merge conflict");

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.refresh_overview_git_status(cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.in_progress_op == GitInProgressOp::Merge
        })
    });

    // Abort merge cleanly via UI action.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_abort_in_progress_action(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.in_progress_op == GitInProgressOp::None
        })
    });

    // Re-trigger merge conflict -> Keep Local -> Complete Merge.
    let merge_out2 = Command::new("git")
        .args(["merge", "merge-src"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    assert!(!merge_out2.status.success());
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.refresh_overview_git_status(cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.in_progress_op == GitInProgressOp::Merge
        })
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_resolve_conflict_action(
                "CATALOG.md".into(),
                "CATALOG.md".into(),
                ConflictSide::Ours,
                window,
                cx,
            );
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| !s.has_conflicts)
        })
    });
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("CATALOG.md"))
            .unwrap()
            .replace("\r\n", "\n"),
        "# Main Branch Catalog\n"
    );
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.git_continue_in_progress_action(window, cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.in_progress_op == GitInProgressOp::None
        })
    });
}

#[gpui_kit::test]
fn git_no_remote_detached_head_input_preservation_workspace_switch_and_remote_branch(
    cx: &mut TestAppContext,
) {
    use getcat_core::workspace::git::git_init_repo;
    use std::process::Command;

    let _locale_guard = crate::i18n::locale_test_lock();
    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let (ws, cx, dir) = workspace_with_handle_in_root_window(cx);

    // 1. Local-only repo (no remote, unborn HEAD): Push/Pull/Commit&Push disabled with clear reason.
    let local_only_dir = dir.path().join("local-only-ws");
    git_init_repo(&local_only_dir, "main", None).unwrap();
    run_git(&local_only_dir, &["config", "user.name", "GetCat Tester"]);
    run_git(
        &local_only_dir,
        &["config", "user.email", "tester@getcat.local"],
    );

    cx.update(|window, cx| {
        crate::state::workspaces::create_external(
            "Local Only WS",
            None,
            &local_only_dir,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.is_some()
        })
    });
    cx.read(|app| {
        let g = &ws.read(app).overview_git;
        let s = g.status.as_ref().unwrap();
        assert!(!s.has_remote);
        assert!(s.is_unborn);
        assert!(!g.can_pull());
        assert!(!g.can_push());
        assert!(!g.can_commit_and_push());
        assert!(g.pull_disabled_reason().is_some());
        assert!(g.push_disabled_reason().is_some());
    });

    // Fetch on no-remote repo must NOT falsely say "Fetched remote updates."
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.git_fetch_and_refresh(cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.feedback.is_some()
        })
    });
    cx.read(|app| {
        let g = &ws.read(app).overview_git;
        match &g.feedback {
            Some(Ok(msg)) => assert!(
                msg.contains("No remote"),
                "no-remote fetch should clarify no remote configured, got: {msg}"
            ),
            other => panic!("expected Ok no-remote feedback, got {other:?}"),
        }
    });

    // Invalid branch creation must PRESERVE `new_branch_input`.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.overview_git
                .new_branch_input
                .update(cx, |i, cx| i.set_value("bad..branch", window, cx));
            ws.git_create_branch_from_input(None, window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && matches!(g.feedback, Some(Err(_)))
        })
    });
    cx.read(|app| {
        let g = &ws.read(app).overview_git;
        assert_eq!(
            g.new_branch_input.read(app).value().as_str(),
            "bad..branch",
            "new_branch_input must be preserved when branch creation fails"
        );
    });

    // Put a custom value in remote_origin_input before switching workspaces to verify hygiene.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.overview_git.remote_origin_input.update(cx, |i, cx| {
                i.set_value("https://stale.example/old.git", window, cx)
            });
        });
    });

    // 2. Switch to Workspace B (with bare remote, detached HEAD test, and remote-only branch).
    let bare_dir = dir.path().join("remote-b.git");
    std::fs::create_dir_all(&bare_dir).unwrap();
    run_git(&bare_dir, &["init", "--bare"]);
    let bare_url = bare_dir.to_string_lossy().to_string();

    let repo_b = dir.path().join("ws-b");
    git_init_repo(&repo_b, "main", Some(&bare_url)).unwrap();
    run_git(&repo_b, &["config", "user.name", "GetCat Tester"]);
    run_git(&repo_b, &["config", "user.email", "tester@getcat.local"]);
    std::fs::write(repo_b.join("README.md"), "# WS B\n").unwrap();
    run_git(&repo_b, &["add", "README.md"]);
    run_git(&repo_b, &["commit", "-m", "init b"]);
    run_git(&repo_b, &["push", "-u", "origin", "main"]);

    // Peer creates a remote-only branch `release/v2` on bare remote.
    let peer_b = dir.path().join("peer-b");
    run_git(
        dir.path(),
        &["clone", "-b", "main", &bare_url, &peer_b.to_string_lossy()],
    );
    run_git(&peer_b, &["config", "user.name", "Peer"]);
    run_git(&peer_b, &["config", "user.email", "peer@getcat.local"]);
    run_git(&peer_b, &["checkout", "-b", "release/v2"]);
    std::fs::write(peer_b.join("RELEASE.md"), "v2\n").unwrap();
    run_git(&peer_b, &["add", "RELEASE.md"]);
    run_git(&peer_b, &["commit", "-m", "release v2"]);
    run_git(&peer_b, &["push", "-u", "origin", "release/v2"]);

    cx.update(|window, cx| {
        crate::state::workspaces::create_external(
            "Workspace B",
            None,
            &repo_b,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.inspection.is_some()
        })
    });
    // Render once so `sync_remote_origin_input_if_needed` populates Workspace B's origin.
    draw_window(cx);
    cx.read(|app| {
        let g = &ws.read(app).overview_git;
        assert_eq!(
            g.remote_origin_input.read(app).value().as_str(),
            bare_url.as_str(),
            "switching workspaces must clear stale remote_origin_input and sync the new workspace's origin"
        );
        assert!(g.new_branch_input.read(app).value().is_empty());
    });

    // Fetch -> remote-only branch `origin/release/v2` appears with `is_remote == true` -> checkout!
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.git_fetch_and_refresh(cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none()
                && g.branches
                    .iter()
                    .any(|b| b.is_remote && b.name.ends_with("release/v2"))
        })
    });
    let remote_branch_name = cx.read(|app| {
        ws.read(app)
            .overview_git
            .branches
            .iter()
            .find(|b| b.is_remote && b.name.ends_with("release/v2"))
            .unwrap()
            .name
            .clone()
    });
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.git_checkout_branch_action(remote_branch_name.clone(), window, cx);
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| s.branch == "release/v2")
        })
    });
    assert!(repo_b.join("RELEASE.md").is_file());

    // Detached HEAD -> Pull / Push / Commit&Push disabled with detached reason.
    run_git(&repo_b, &["checkout", "--detach", "HEAD"]);
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.refresh_overview_git_status(cx));
    });
    wait_until(cx, |cx| {
        cx.read(|app| {
            let g = &ws.read(app).overview_git;
            g.busy.is_none() && g.status.as_ref().is_some_and(|s| s.is_detached)
        })
    });
    cx.read(|app| {
        let g = &ws.read(app).overview_git;
        assert!(!g.can_pull());
        assert!(!g.can_push());
        assert!(!g.can_commit_and_push());
        assert!(g.pull_disabled_reason().is_some());
        assert!(g.push_disabled_reason().is_some());
    });
}

#[gpui_kit::test]
fn workspace_overview_git_section_opens_git_drawer(cx: &mut TestAppContext) {
    use getcat_core::workspace::git::git_init_repo;

    let (ws, cx, dir) = workspace_with_handle_in_root_window(cx);
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.open_workspace_overview(cx));
    });
    draw_window(cx);

    // Non-Git default workspace does not show the dedicated Git section.
    assert!(cx.debug_bounds("overview-git-card").is_none());
    assert!(cx.debug_bounds("overview-open-git-drawer").is_none());

    // Switch to a Git-backed external workspace and reopen Workspace Overview.
    let repo_dir = dir.path().join("overview-git-repo");
    git_init_repo(&repo_dir, "main", None).unwrap();
    cx.update(|window, cx| {
        crate::state::workspaces::create_external(
            "Overview Git WS",
            None,
            &repo_dir,
            ws.clone(),
            window,
            cx,
        )
        .unwrap();
    });
    wait_until(cx, |cx| {
        cx.read(|app| ws.read(app).active_git_workspace_dir(app).is_some())
    });
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.open_workspace_overview(cx));
    });
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(250));
    draw_window(cx);

    assert!(
        cx.debug_bounds("overview-git-card").is_some(),
        "Dedicated Git section should render in Workspace Overview for Git-backed workspaces"
    );
    let btn_bounds = cx
        .debug_bounds("overview-open-git-drawer")
        .expect("Open Git Drawer button should render in Workspace Overview");

    cx.read(|app| assert!(!ws.read(app).is_git_drawer_open()));
    cx.simulate_click(btn_bounds.center(), Modifiers::none());
    draw_window(cx);
    cx.executor().advance_clock(Duration::from_millis(220));
    draw_window(cx);

    cx.read(|app| {
        assert!(
            ws.read(app).is_git_drawer_open(),
            "Clicking the dedicated Git button in Workspace Overview should open the Git drawer"
        );
    });
}

#[gpui_kit::test]
fn workspace_switch_isolates_runner_schedules_and_drawers(cx: &mut TestAppContext) {
    use crate::state::cookies;
    use crate::state::workspaces;
    use getcat_core::cookies::{CookieRecord, GLOBAL_SCOPE};
    use getcat_core::model::{
        PostOp, PostOpKind, ResponseSource, SavedRequest, Variable, VariableSets,
    };
    use getcat_core::runner::RunSummary;
    use getcat_core::schedule::{MisfirePolicy, ScheduleTarget, ScheduleTrigger, ScheduledTask};
    use getcat_core::store::disk::load_all_readonly;
    use std::io::{Read, Write};

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let initial = workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    let default_id = handle.registry.active_workspace_id.unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let (ws, visual_cx) = cx.add_window_view(|window, cx| Workspace::restore(loaded, window, cx));
    visual_cx.run_until_parked();

    // Slow loopback HTTP server that sets a cookie and returns a JSON token after a brief delay.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let slow_url = format!("http://{}/slow", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            std::thread::sleep(Duration::from_millis(200));
            let body = r#"{"token":"from_run_a"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: session=from_run_a; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    // Create Workspace B first and seed it with distinct SHARED_TOKEN and cookie, then switch back to A.
    let ws_b_entry = visual_cx.update(|window, cx| {
        workspaces::create_managed("Workspace B", None, ws.clone(), window, cx).unwrap()
    });
    visual_cx.run_until_parked();
    let ws_b_id = ws_b_entry.local_state_id;
    visual_cx.update(|_, cx| {
        variables::update(cx, |s| {
            s.globals.push(Variable::new("SHARED_TOKEN", "ws_b_value"));
        });
        if let Some(jar) = cookies::jar(cx) {
            jar.upsert(
                GLOBAL_SCOPE,
                CookieRecord {
                    name: "session".into(),
                    value: "ws_b_cookie".into(),
                    domain: "127.0.0.1".into(),
                    path: "/".into(),
                    host_only: true,
                    secure: false,
                    http_only: false,
                    expires_ms: None,
                },
                None,
            )
            .unwrap();
        }
        cookies::persist_if_changed(cx);
        // Make B read-only to also cover read-only target isolation.
        let h = cx.global_mut::<workspaces::WorkspacesHandle>();
        if let Some(slot) = h.registry.get_mut(ws_b_id) {
            slot.read_only = true;
        }
    });
    visual_cx.update(|window, cx| {
        workspaces::switch_to(default_id, ws.clone(), window, cx);
    });
    visual_cx.run_until_parked();

    let (token_a_before_switch, sched_id, req_a_id, runner_entity, compare_sheet, mock_sheet) =
        visual_cx.update(|window, cx| {
            let folder_id = ws
                .update(cx, |w, cx| w.create_folder(None, "Folder A", cx))
                .unwrap();
            let mut draft = RequestDraft {
                url: slow_url.clone(),
                ..Default::default()
            };
            draft.post_ops.push(PostOp {
                enabled: true,
                kind: PostOpKind::Extract {
                    key: "SHARED_TOKEN".into(),
                    source: ResponseSource::JsonPath {
                        path: "$.token".into(),
                    },
                    scope: VarScope::Global,
                },
            });
            let tab = ws.read(cx).active_tab();
            tab.update(cx, |t, cx| t.load_draft(&draft, window, cx));
            let req_id = ws
                .update(cx, |w, cx| {
                    w.finish_save(tab, "Slow A".into(), Some(folder_id), cx)
                })
                .unwrap();

            variables::update(cx, |s| {
                s.globals.push(Variable::new("SHARED_TOKEN", "ws_a_value"));
            });
            if let Some(jar) = cookies::jar(cx) {
                jar.upsert(
                    GLOBAL_SCOPE,
                    CookieRecord {
                        name: "session".into(),
                        value: "ws_a_cookie".into(),
                        domain: "127.0.0.1".into(),
                        path: "/".into(),
                        host_only: true,
                        secure: false,
                        http_only: false,
                        expires_ms: None,
                    },
                    None,
                )
                .unwrap();
            }
            cookies::persist_if_changed(cx);

            // Add an enabled schedule in Workspace A.
            let sched = ScheduledTask {
                id: Ulid::generate(),
                name: "Sched A".into(),
                enabled: true,
                target: ScheduleTarget::Request { saved_id: req_id },
                environment_id: None,
                trigger: ScheduleTrigger::Once {
                    at_ms: getcat_core::model::now_ms() + 3_600_000,
                },
                misfire: MisfirePolicy::Skip,
                max_runs: None,
                run_count: 0,
                persist_var_changes: true,
                notify_on_failure: false,
                created_at_ms: getcat_core::model::now_ms(),
                last_run_at_ms: None,
                recent_runs: Vec::new(),
            };
            let schedules = ws.read(cx).schedules.clone();
            let sched_id = schedules.update(cx, |s, cx| s.create_task(sched, cx));

            // Open Runner, ModelCompare, and MockProxy drawers and populate Workspace A state.
            let runner_sheet = ws.update(cx, |w, cx| w.ensure_runner_sheet(window, cx));
            let runner_state = runner_sheet.read(cx).state.clone();
            let saved = ws.read(cx).saved().to_vec();
            runner_state.update(cx, |r, cx| {
                r.keep_variables = true;
                r.select_folder(folder_id, &saved, cx);
                r.start(&saved, cx);
                assert!(r.is_running(), "runner should start in Workspace A");
            });

            let compare = ws.update(cx, |w, cx| w.ensure_model_compare_sheet(window, cx));
            compare.update(cx, |c, cx| {
                c.refresh(&saved, window, cx);
                c.toggle(req_id, window, cx);
                assert_eq!(c.columns.len(), 1);
            });

            let mock = ws.update(cx, |w, cx| w.ensure_mock_proxy_sheet(window, cx));
            let token_a = workspaces::current_token(cx);
            (token_a, sched_id, req_id, runner_state, compare, mock)
        });

    // Switch A -> B while runner is in flight.
    visual_cx.update(|window, cx| {
        workspaces::switch_to(ws_b_id, ws.clone(), window, cx);
    });
    visual_cx.run_until_parked();

    // Verify Workspace B's state & drawers are clean and untouched.
    visual_cx.update(|_, cx| {
        assert_eq!(
            workspaces::active_entry(cx).unwrap().local_state_id,
            ws_b_id
        );
        assert!(
            !runner_entity.read(cx).is_running(),
            "runner must be stopped on workspace switch"
        );
        assert!(
            compare_sheet.read(cx).columns.is_empty(),
            "model compare drawer must clear previous workspace columns"
        );
        assert!(!mock_sheet.read(cx).is_any_running());

        // Simulate stale finish callbacks (both keep_variables = true and false) from Workspace A
        // arriving while B is active.
        let mut base = VariableSets::default();
        base.globals
            .push(Variable::new("SHARED_TOKEN", "ws_a_value"));
        let mut after = VariableSets::default();
        after
            .globals
            .push(Variable::new("SHARED_TOKEN", "stale_leak_from_a"));
        for keep_vars in [true, false] {
            runner_entity.update(cx, |r, cx| {
                r.keep_variables = keep_vars;
                r.finish(
                    token_a_before_switch,
                    Ok((RunSummary::default(), after.clone())),
                    &base,
                    cx,
                );
            });
        }

        let vars_b = variables::variables(cx);
        assert_eq!(vars_b.globals.len(), 1);
        assert_eq!(vars_b.globals[0].value, "ws_b_value");

        let jar_b = cookies::jar(cx).unwrap();
        let cookies_b = jar_b.list(GLOBAL_SCOPE);
        assert!(
            cookies_b
                .iter()
                .all(|c| c.name != "session" || c.value == "ws_b_cookie"),
            "Workspace B cookies must never receive Workspace A values: {cookies_b:?}"
        );
    });

    // Switch back B -> A (round-trip A -> B -> A): epoch must still reject token_a_before_switch!
    visual_cx.update(|window, cx| {
        workspaces::switch_to(default_id, ws.clone(), window, cx);
    });
    visual_cx.run_until_parked();

    visual_cx.update(|window, cx| {
        let token_a_after_return = workspaces::current_token(cx);
        assert_eq!(
            token_a_after_return.workspace_id,
            token_a_before_switch.workspace_id
        );
        assert_ne!(
            token_a_after_return.epoch, token_a_before_switch.epoch,
            "returning to Workspace A must advance the switch epoch"
        );
        assert!(
            !workspaces::is_token_current(cx, token_a_before_switch),
            "stale token from before A->B->A must be rejected"
        );

        // Stale Runner finish callback from pre-switch A must be rejected after returning to A.
        let mut base = VariableSets::default();
        base.globals
            .push(Variable::new("SHARED_TOKEN", "ws_a_value"));
        let mut after = VariableSets::default();
        after
            .globals
            .push(Variable::new("SHARED_TOKEN", "stale_after_roundtrip"));
        runner_entity.update(cx, |r, cx| {
            r.keep_variables = true;
            r.finish(
                token_a_before_switch,
                Ok((RunSummary::default(), after)),
                &base,
                cx,
            );
        });
        assert_eq!(
            variables::variables(cx).globals[0].value,
            "ws_a_value",
            "stale A->B->A callback must not overwrite Workspace A variables"
        );

        // Enabled schedule in Workspace A must NOT have been paused by switching away.
        let sched = ws.read(cx).schedules.read(cx).task(sched_id).unwrap();
        assert!(
            sched.enabled,
            "switching workspaces must not disable enabled schedules"
        );

        // Same-workspace Git refresh must preserve dirty unsaved drafts.
        let active_tab = ws.read(cx).active_tab();
        active_tab.update(cx, |t, cx| {
            t.saved_id = Some(req_a_id);
            t.url.update(cx, |u, cx| {
                u.set_value("https://local-unsaved.example/draft", window, cx)
            });
            t.dirty = true;
        });
        let mut updated_req = SavedRequest::new(
            "Slow A Updated",
            RequestDraft {
                url: "https://remote-updated.example/v2".into(),
                ..Default::default()
            },
        );
        updated_req.id = req_a_id;
        ws.update(cx, |w, cx| {
            w.refresh_shared_from_disk(vec![updated_req], window, cx)
        });
        assert_eq!(
            active_tab.read(cx).url.read(cx).value(),
            "https://local-unsaved.example/draft",
            "same-workspace Git refresh must preserve dirty tab drafts"
        );
        assert!(active_tab.read(cx).dirty);
    });

    // Verify on-disk snapshots of both Workspace A and Workspace B are unpolluted.
    visual_cx.update(|_, cx| {
        crate::state::store::flush_on_exit(&ws, cx);
        let h = workspaces::handle(cx).unwrap();
        let layout_b = h.registry.get(ws_b_id).unwrap().layout(&h.app_root);
        let loaded_b = load_all_readonly(&layout_b);
        assert_eq!(
            loaded_b.variables.unwrap().globals[0].value,
            "ws_b_value",
            "Workspace B variables on disk must stay intact"
        );
        let cookies_b: Vec<_> = loaded_b
            .cookies
            .unwrap()
            .jars
            .into_values()
            .flatten()
            .collect();
        assert!(
            cookies_b.iter().all(|c| c.value != "from_run_a"),
            "Workspace B cookies on disk must not contain Workspace A cookies"
        );
    });
}

#[gpui_kit::test]
fn unified_save_import_capture_guards_and_read_only_feedback(cx: &mut TestAppContext) {
    use crate::state::workspace::SavePreflight;
    use crate::state::workspaces;
    use getcat_core::capture_proxy::CapturedExchange;
    use getcat_core::crypto::leak_guard;
    use getcat_core::import::bundle::ImportBundle;
    use getcat_core::model::{BodyKind, KeyValue, SavedRequest};
    use getcat_core::workspace::NormalizedWorkspaceSnapshot;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let ext_dir = dir.path().join("shared-ws");
    std::fs::create_dir_all(&ext_dir).unwrap();

    let initial = workspaces::open_initial(dir.path().to_path_buf(), false);
    let mut loaded = initial.loaded;
    let store_res = initial.store;
    let handle = initial.handle;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        crate::bridge::init(cx);
        cx.set_global(handle);
        crate::state::store::install(cx, store_res);
        crate::state::settings::install(cx, initial.app_settings);
        variables::install(cx, loaded.variables.take(), true);
        collections::install(cx, loaded.collections.take(), true);
        crate::state::cookies::load(cx, loaded.cookies.take(), true);
        crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
    });

    let ws_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let ws_slot_init = ws_slot.clone();
    let (_, visual_cx) = cx.add_window_view(move |window, cx| {
        let ws = cx.new(|cx| Workspace::restore(loaded, window, cx));
        *ws_slot_init.borrow_mut() = Some(ws.clone());
        Root::new(ws, window, cx)
    });
    let ws = ws_slot.borrow().clone().unwrap();
    visual_cx.run_until_parked();

    // Switch to an external (shared) workspace so Leak Guard applies across all save/import paths.
    let ext_entry = visual_cx.update(|window, cx| {
        workspaces::create_external("Shared Team WS", None, &ext_dir, ws.clone(), window, cx)
            .unwrap()
    });
    visual_cx.run_until_parked();
    let ext_id = ext_entry.local_state_id;

    let synthetic_secret_draft = RequestDraft {
        url: "https://api.example.com/v1/orders".into(),
        params: vec![KeyValue::new("api_key", "query_secret_value_123456")],
        headers: vec![
            KeyValue::new("Authorization", "Bearer raw_bearer_secret_123456"),
            KeyValue::new("Cookie", "sid=raw_cookie_secret_123456"),
        ],
        body: BodyKind::FormUrlEncoded {
            fields: vec![KeyValue::new("client_secret", "form_secret_value_123456")],
        },
        ..Default::default()
    };

    // 1. Shared export snapshot scan detects the synthetic credentials.
    let snap = NormalizedWorkspaceSnapshot {
        meta: None,
        collections: Default::default(),
        requests: vec![SavedRequest::new("Orders", synthetic_secret_draft.clone())],
        variables: Default::default(),
        has_shared_secrets_file: false,
        raw_shared_secrets: None,
        is_legacy_layout: false,
        load_errors: Vec::new(),
    };
    assert!(
        snap.scan_leaks().len() >= 4,
        "shared export scan must detect auth, cookie, query, and form secrets"
    );

    // 2. Read-only mode blocks normal save, capture save, and collection import without
    //    mutating state, writing files, marking tabs clean, or flagging capture rows as saved.
    let (mock_sheet, capture_id) = visual_cx.update(|window, cx| {
        let h = cx.global_mut::<workspaces::WorkspacesHandle>();
        h.registry.get_mut(ext_id).unwrap().read_only = true;

        let tab = ws.read(cx).active_tab();
        tab.update(cx, |t, cx| {
            t.load_draft(&synthetic_secret_draft, window, cx);
            t.dirty = true;
        });
        ws.update(cx, |w, cx| w.save_active(window, cx));
        assert!(tab.read(cx).dirty, "read-only save must leave tab dirty");
        assert!(
            tab.read(cx).saved_id.is_none(),
            "read-only save must not attach a fake saved_id"
        );
        assert!(
            ws.update(cx, |w, cx| w.finish_save(
                tab.clone(),
                "Should Fail".into(),
                None,
                cx
            ))
            .is_none()
        );
        assert!(tab.read(cx).dirty);

        let sheet = ws.update(cx, |w, cx| w.ensure_mock_proxy_sheet(window, cx));
        let ex_id = Ulid::generate();
        sheet.update(cx, |s, cx| {
            s.push_captured_for_test(
                CapturedExchange {
                    id: ex_id,
                    timestamp_ms: getcat_core::model::now_ms(),
                    is_connect_tunnel: false,
                    method: "POST".into(),
                    url: "https://api.example.com/v1/orders?api_key=query_secret_value_123456"
                        .into(),
                    request_headers: vec![],
                    request_body_preview: String::new(),
                    status: 200,
                    response_headers: vec![],
                    response_body_preview: String::new(),
                    duration_ms: 12,
                    draft: Some(synthetic_secret_draft.clone()),
                    draft_body_omitted: false,
                    request_body_bytes: 0,
                },
                cx,
            );
        });
        ws.update(cx, |w, cx| {
            w.request_save_captured_draft(
                sheet.clone(),
                ex_id,
                "POST /v1/orders".into(),
                synthetic_secret_draft.clone(),
                window,
                cx,
            );
        });
        assert!(
            !sheet.read(cx).is_captured_saved(ex_id),
            "read-only capture save must NOT mark row as saved"
        );

        let bundle = ImportBundle {
            folders: Vec::new(),
            requests: vec![SavedRequest::new(
                "Imported Secret",
                synthetic_secret_draft.clone(),
            )],
            folder_vars: Default::default(),
            environments: Vec::new(),
            warnings: Vec::new(),
        };
        assert!(matches!(
            Workspace::preflight_import_bundle(&bundle, cx),
            SavePreflight::ReadOnlyBlocked
        ));
        assert!(ws.update(cx, |w, cx| w.apply_import(bundle, cx)).is_none());
        assert!(ws.read(cx).saved().is_empty());

        // Restore writable mode for Leak Guard dialog checks.
        let h = cx.global_mut::<workspaces::WorkspacesHandle>();
        h.registry.get_mut(ext_id).unwrap().read_only = false;
        (sheet, ex_id)
    });

    // 3. Writable shared workspace: Leak Guard intercepts capture save; Cancel saves nothing and
    //    never marks the capture row saved.
    visual_cx.update(|window, cx| {
        assert!(matches!(
            Workspace::preflight_save_draft(&synthetic_secret_draft, cx),
            SavePreflight::LeakWarning(_)
        ));
        ws.update(cx, |w, cx| {
            w.request_save_captured_draft(
                mock_sheet.clone(),
                capture_id,
                "POST /v1/orders".into(),
                synthetic_secret_draft.clone(),
                window,
                cx,
            );
        });
        assert!(window.has_active_dialog(cx), "Leak Guard dialog must open");
        window.close_dialog(cx);
        assert!(ws.read(cx).saved().is_empty());
        assert!(
            !mock_sheet.read(cx).is_captured_saved(capture_id),
            "cancelling Leak Guard must NOT mark capture row saved"
        );
    });

    // 4. Writable shared workspace: Leak Guard Replace with {{variables}} & Save persists a clean
    //    redacted request and marks the capture row saved only after acceptance.
    visual_cx.update(|window, cx| {
        ws.update(cx, |w, cx| {
            w.request_save_captured_draft(
                mock_sheet.clone(),
                capture_id,
                "POST /v1/orders".into(),
                synthetic_secret_draft.clone(),
                window,
                cx,
            );
        });
    });
    draw_window(visual_cx);
    let replace_btn = visual_cx
        .debug_bounds("leak-guard-replace-and-save")
        .expect("Replace with {{variables}} & Save button must render in Leak Guard dialog");
    visual_cx.simulate_click(replace_btn.center(), Modifiers::none());
    draw_window(visual_cx);

    visual_cx.update(|_, cx| {
        let saved = ws.read(cx).saved();
        assert_eq!(saved.len(), 1);
        assert!(
            leak_guard::scan_request_draft(&saved[0].draft).is_empty(),
            "replaced draft saved to shared workspace must have zero hardcoded secrets"
        );
        assert!(
            mock_sheet.read(cx).is_captured_saved(capture_id),
            "capture row must be marked saved once accepted"
        );
    });
}

#[gpui_kit::test]
fn mock_proxy_sheet_enforces_byte_budget_and_syncs_saved_markers_on_eviction(
    cx: &mut TestAppContext,
) {
    use getcat_core::capture_proxy::CapturedExchange;
    use getcat_core::model::{BodyKind, RawFormat};

    let (cx, _store, _dir) = init_with_store(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    let sheet =
        cx.update(|window, cx| ws.update(cx, |w, cx| w.ensure_mock_proxy_sheet(window, cx)));

    cx.update(|_, cx| {
        // Set a small 16 KiB budget and push 10 captured entries (~5 KiB each including struct size).
        let budget = 16 * 1024;
        sheet.update(cx, |s, cx| {
            s.set_max_captured_bytes_for_test(budget);
            let mut ids = Vec::new();
            for i in 0..10 {
                let id = Ulid::generate();
                ids.push(id);
                let ex = CapturedExchange {
                    id,
                    timestamp_ms: getcat_core::model::now_ms(),
                    is_connect_tunnel: false,
                    method: "POST".into(),
                    url: format!("http://127.0.0.1/item/{i}"),
                    request_headers: vec![],
                    request_body_preview: String::new(),
                    status: 200,
                    response_headers: vec![],
                    response_body_preview: String::new(),
                    duration_ms: 5,
                    draft: Some(RequestDraft {
                        url: format!("http://127.0.0.1/item/{i}"),
                        body: BodyKind::Raw {
                            format: RawFormat::Text,
                            text: "a".repeat(1200),
                        },
                        ..Default::default()
                    }),
                    draft_body_omitted: false,
                    request_body_bytes: 1200,
                };
                if i == 0 {
                    let mut oversized = ex.clone();
                    oversized.response_body_preview = "x".repeat(budget);
                    s.push_captured_for_test(oversized, cx);
                    assert_eq!(s.captured_len(), 0);
                }
                s.push_captured_for_test(ex, cx);
                s.mark_captured_saved(id, cx);
            }
            assert!(
                s.captured_bytes() <= budget,
                "retained bytes ({}) must stay within budget ({budget})",
                s.captured_bytes()
            );
            assert!(
                s.captured_len() < 10,
                "older entries must be evicted under byte budget"
            );
            assert!(
                s.saved_capture_ids_len() <= s.captured_len(),
                "saved_capture_ids ({}) must never outgrow retained rows ({})",
                s.saved_capture_ids_len(),
                s.captured_len()
            );
            assert!(
                !s.is_captured_saved(ids[0]),
                "evicted row's saved marker must be cleaned up"
            );

            s.clear_captured_for_test(cx);
            assert_eq!(s.captured_len(), 0);
            assert_eq!(s.captured_bytes(), 0);
            assert_eq!(s.saved_capture_ids_len(), 0);
        });
    });
}

#[gpui_kit::test]
fn protocol_buffers_enforce_byte_budgets_and_model_compare_prunes_deleted_caches(
    cx: &mut TestAppContext,
) {
    use crate::state::grpc::{GrpcState, GrpcStreamDir, GrpcStreamItem};
    use crate::state::mqtt::MqttState;
    use crate::state::socketio::{SocketIoDir, SocketIoItem, SocketIoState};
    use crate::state::webrtc::{DataDir, WebRtcDataMessage, WebRtcSession};
    use crate::state::websocket::WsConn;
    use crate::ui::model_compare_sheet::ModelCompareSheet;
    use getcat_core::model::{MqttQos, SavedRequest};
    use getcat_core::mqtt::{MqttDir, MqttMessage};
    use getcat_core::ws::{WsDir, WsKind, WsMessage};

    // 1. WebSocket, MQTT, Socket.IO, gRPC, and WebRTC enforce per-tab byte budgets.
    let mut ws_conn = WsConn::default();
    for _ in 0..10 {
        ws_conn.push_with_budget(
            WsMessage {
                dir: WsDir::Received,
                kind: WsKind::Text,
                data: vec![b'x'; 1000],
                at_ms: 0,
            },
            3000,
        );
    }
    assert!(ws_conn.messages.len() <= 3);
    assert!(ws_conn.omitted() >= 7);

    let mut mqtt = MqttState::default();
    for _ in 0..10 {
        mqtt.push_with_budget(
            MqttMessage {
                dir: MqttDir::Received,
                topic: "a/b".into(),
                payload: vec![b'y'; 1000],
                qos: MqttQos::AtMostOnce,
                retain: false,
                at_ms: 0,
            },
            3000,
        );
    }
    assert!(mqtt.messages.len() <= 3);

    let mut sio = SocketIoState::default();
    for _ in 0..10 {
        sio.push_with_budget(
            SocketIoItem {
                dir: SocketIoDir::Received,
                namespace: "/".into(),
                event: "msg".into(),
                args_json: "z".repeat(1000),
                ack_id: None,
                at_ms: 0,
            },
            3000,
        );
    }
    assert!(sio.items.len() <= 3);

    let mut grpc = GrpcState::default();
    for _ in 0..10 {
        grpc.push_stream_item_with_budget(
            GrpcStreamItem {
                dir: GrpcStreamDir::Received,
                text: "g".repeat(1000),
                at_ms: 0,
            },
            3000,
        );
    }
    assert!(grpc.stream_items.len() <= 3);

    let mut rtc = WebRtcSession::default();
    for _ in 0..10 {
        rtc.push_message_with_budget(
            WebRtcDataMessage {
                dir: DataDir::Received,
                channel_label: "ch".into(),
                binary: false,
                payload: vec![b'r'; 1000],
            },
            3000,
        );
    }
    assert!(rtc.messages.len() <= 3);

    // A single oversized message must never defeat a tab's budget.
    ws_conn.push_with_budget(
        WsMessage {
            dir: WsDir::Received,
            kind: WsKind::Text,
            data: vec![0; 3001],
            at_ms: 0,
        },
        3000,
    );
    assert_eq!(ws_conn.messages.len(), 3);
    assert_eq!(ws_conn.stats().received_bytes, 3000);
    mqtt.push_with_budget(
        MqttMessage {
            dir: MqttDir::Received,
            topic: "a".into(),
            payload: vec![0; 3001],
            qos: MqttQos::AtMostOnce,
            retain: false,
            at_ms: 0,
        },
        3000,
    );
    assert_eq!(mqtt.messages.len(), 2);
    sio.push_with_budget(
        SocketIoItem {
            dir: SocketIoDir::Received,
            namespace: "/".into(),
            event: "msg".into(),
            args_json: "a".repeat(3001),
            ack_id: None,
            at_ms: 0,
        },
        3000,
    );
    assert_eq!(sio.items.len(), 2);
    grpc.push_stream_item_with_budget(
        GrpcStreamItem {
            dir: GrpcStreamDir::Received,
            text: "a".repeat(3001),
            at_ms: 0,
        },
        3000,
    );
    assert_eq!(grpc.stream_items.len(), 2);
    rtc.push_message_with_budget(
        WebRtcDataMessage {
            dir: DataDir::Received,
            channel_label: "ch".into(),
            binary: false,
            payload: vec![0; 3001],
        },
        3000,
    );
    assert_eq!(rtc.messages.len(), 2);
    assert_eq!(ws_conn.omitted(), 8);
    assert_eq!(mqtt.omitted(), 9);
    assert_eq!(sio.omitted(), 9);
    assert_eq!(rtc.omitted(), 9);
    assert_eq!(grpc.omitted(), 9);
    mqtt.clear_messages();
    sio.clear_messages();
    grpc.clear_messages();
    assert_eq!((mqtt.omitted(), sio.omitted(), grpc.omitted()), (0, 0, 0));

    // 2. ModelCompareSheet prunes cached price inputs & subscriptions for deleted requests.
    let cx = init(cx);
    let sheet = cx.update(|window, cx| cx.new(|cx| ModelCompareSheet::new(window, cx)));
    let r1 = SavedRequest::new("Model A", RequestDraft::default());
    let r2 = SavedRequest::new("Model B", RequestDraft::default());
    let id1 = r1.id;
    let id2 = r2.id;
    cx.update(|window, cx| {
        sheet.update(cx, |s, cx| {
            s.refresh(&[r1.clone(), r2.clone()], window, cx);
            s.toggle(id1, window, cx);
            s.toggle(id2, window, cx);
            assert_eq!(s.cached_price_count(), 2);
            assert_eq!(s.cached_sub_count(), 2);
            // Delete Model B and refresh -> its price inputs and subscriptions must be dropped.
            s.refresh(&[r1], window, cx);
            assert_eq!(s.cached_price_count(), 1);
            assert_eq!(s.cached_sub_count(), 1);
            assert_eq!(s.columns.len(), 1);
        });
    });
}

#[gpui_kit::test]
fn history_record_shares_existing_entries_without_deep_copying_and_evicts_tail(
    cx: &mut TestAppContext,
) {
    use getcat_core::model::{HistoryEntry, HistoryResponse};
    use getcat_core::store::Loaded;

    cx.executor().allow_parking();
    let (cx, st, dir) = init_with_store(cx);
    let limit = *getcat_core::model::HISTORY_ENTRIES_RANGE.start();
    cx.update(|_, app| {
        crate::state::settings::update(app, |s| s.history.max_entries = limit);
    });
    let ws =
        cx.update(|window, app| app.new(|cx| Workspace::restore(Loaded::default(), window, cx)));

    let make_entry = |url: &str, with_body: bool| -> HistoryEntry {
        let id = Ulid::generate();
        if with_body {
            st.write_history_body(id, b"old-body".to_vec());
        }
        HistoryEntry {
            id,
            timestamp: 1_000,
            draft: RequestDraft {
                url: url.into(),
                ..RequestDraft::default()
            },
            status: Some(200),
            duration_ms: 10,
            body_len: Some(8),
            error: None,
            folder: None,
            response: with_body.then(|| HistoryResponse {
                headers: Vec::new(),
                body_file: true,
                truncated: false,
                content_type: Some("text/plain".into()),
            }),
            saved_id: None,
            saved_name: None,
            env_id: None,
            env_name: None,
            is_sse: false,
            schedule_id: None,
            schedule_name: None,
            status_label: None,
            detail: None,
        }
    };

    let oldest = make_entry("https://example.test/0", true);
    let oldest_id = oldest.id;
    cx.update(|_, app| {
        ws.update(app, |w, cx| w.record_history(oldest, cx));
    });
    let oldest_arc = cx.read(|app| Arc::clone(&ws.read(app).history()[0]));

    // Fill up to `limit` entries and verify the original Arc is preserved without deep-cloning.
    for i in 1..limit {
        let entry = make_entry(&format!("https://example.test/{i}"), false);
        cx.update(|_, app| {
            ws.update(app, |w, cx| w.record_history(entry, cx));
        });
    }
    let kept_second_arc = cx.read(|app| {
        let h = ws.read(app).history();
        assert_eq!(h.len(), limit);
        assert!(
            Arc::ptr_eq(&h[limit - 1], &oldest_arc),
            "existing history entry must be shared by Arc without deep cloning"
        );
        Arc::clone(&h[0])
    });

    // Recording one more entry evicts `oldest`, keeps `kept_second_arc` by Arc identity, and
    // deletes the evicted entry's response body file.
    let overflow = make_entry(&format!("https://example.test/{limit}"), false);
    cx.update(|_, app| {
        ws.update(app, |w, cx| w.record_history(overflow, cx));
    });
    cx.read(|app| {
        let h = ws.read(app).history();
        assert_eq!(h.len(), limit);
        assert!(Arc::ptr_eq(&h[1], &kept_second_arc));
    });
    assert!(st.flush());
    assert!(
        !dir.path()
            .join("history")
            .join(format!("{oldest_id}.body"))
            .exists(),
        "evicted history entry body file must be deleted"
    );
    let persisted = st.load_all().history;
    assert_eq!(persisted.len(), limit);
    assert_eq!(
        persisted[0].draft.url,
        format!("https://example.test/{limit}")
    );
    assert_eq!(
        persisted[1].draft.url,
        format!("https://example.test/{}", limit - 1)
    );
}

#[gpui_kit::test]
fn var_lsp_index_updates_immediately_on_rename_without_disk_access(cx: &mut TestAppContext) {
    use crate::state::var_lsp::VarInspectionSnapshot;
    use getcat_core::store::Loaded;

    cx.executor().allow_parking();
    let (cx, _st, _dir) = init_with_store(cx);
    let ws =
        cx.update(|window, app| app.new(|cx| Workspace::restore(Loaded::default(), window, cx)));

    // Save an HTTP request via Workspace -> live index reflects it with zero disk refresh.
    let saved_id = cx.update(|window, app| {
        ws.update(app, |w, cx| {
            let tab = w.active_tab();
            tab.update(cx, |t, cx| {
                t.url
                    .update(cx, |u, cx| u.set_value("https://api.test/auth", window, cx));
            });
            w.finish_save(tab, "InitialLogin".into(), None, cx)
                .expect("saved")
        })
    });
    cx.read(|app| {
        let (snap, refresh_dir) = VarInspectionSnapshot::from_app(None, app);
        assert!(
            refresh_dir.is_none(),
            "hot SavedHttpRequestIndex must avoid disk access"
        );
        assert!(
            snap.saved_http_requests
                .iter()
                .any(|r| r.id == saved_id && r.name == "InitialLogin")
        );
    });

    // Rename saved request -> index updates immediately without waiting for any TTL or disk read.
    cx.update(|_, app| {
        ws.update(app, |w, cx| {
            w.rename_saved(saved_id, "RenamedAuth", cx);
        });
    });
    cx.read(|app| {
        let (snap, refresh_dir) = VarInspectionSnapshot::from_app(None, app);
        assert!(refresh_dir.is_none());
        assert!(
            snap.saved_http_requests
                .iter()
                .any(|r| r.id == saved_id && r.name == "RenamedAuth")
        );
        assert!(
            !snap
                .saved_http_requests
                .iter()
                .any(|r| r.name == "InitialLogin")
        );
    });
}

#[gpui_kit::test]
fn large_xml_async_rehydrate_and_lazy_json_table_cancellation_and_dehydration(
    cx: &mut TestAppContext,
) {
    use crate::state::response::{
        JSON_TABLE_SYNC_MAX_BYTES, JsonBodyMode, PRETTY_SYNC_REHYDRATE_MAX_BYTES,
    };
    use gpui_kit::component::dock::BasePanel as _;

    cx.executor().allow_parking();
    let cx = init(cx);
    let tab = new_tab(cx);

    // 1. >2 MiB XML response dehydrates and rehydrates asynchronously with XML formatter.
    let xml_target = PRETTY_SYNC_REHYDRATE_MAX_BYTES + 128 * 1024;
    let mut xml = Vec::with_capacity(xml_target + 64);
    xml.extend_from_slice(b"<root><child>");
    xml.resize(xml_target, b'x');
    xml.extend_from_slice(b"</child></root>");
    let xml_body = BodyStore::in_memory(xml);
    let xml_view = ResponseView::prepare(meta("application/xml", xml_body.len()), &xml_body);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((xml_body, xml_view, None)), window, cx);
        });
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(false, window, cx)));
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        assert!(view.pretty.is_none());
        assert!(view.pretty_dehydrated);
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(true, window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| match &tab.read(app).response {
            ResponseState::Done { view, .. } => view.pretty.is_some(),
            _ => false,
        })
    });
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        let text = view.pretty.as_ref().unwrap().doc.text();
        assert!(
            text.starts_with("<root>\n  <child>"),
            "async rehydrate must use XML pretty formatter, got: {}",
            &text[..text.len().min(64)]
        );
    });

    // 2. >256 KiB JSON array of objects defers JsonTable, builds lazily in background,
    //    releases on dehydrate, and discards stale extraction when response changes.
    let mut json_arr = String::from("[");
    let mut row = 0usize;
    while json_arr.len() <= JSON_TABLE_SYNC_MAX_BYTES + 32 * 1024 {
        if row > 0 {
            json_arr.push(',');
        }
        json_arr.push_str(&format!(
            "{{\"id\":{row},\"name\":\"user-{row:05}\",\"pad\":\"abcdefghijklmnopqrstuvwxyz\"}}"
        ));
        row += 1;
    }
    json_arr.push(']');
    let json_body = BodyStore::in_memory(json_arr.into_bytes());
    let json_view = ResponseView::prepare(meta("application/json", json_body.len()), &json_body);
    assert!(json_view.has_json_table());
    assert!(
        json_view.json_table.is_none(),
        "JsonTable must not be eagerly constructed on response arrival"
    );

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.generation += 1;
            let g = t.generation;
            t.apply_outcome(g, Ok((json_body, json_view, None)), window, cx);
        });
    });

    // Opening Table mode starts async extraction and populates `view.json_table`.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.set_json_mode(JsonBodyMode::Table, window, cx);
            assert!(t.is_json_table_loading());
        });
    });
    wait_until(cx, |cx| {
        cx.read(|app| match &tab.read(app).response {
            ResponseState::Done { view, .. } => view.json_table.is_some(),
            _ => false,
        })
    });
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        let tbl = view.json_table.as_ref().unwrap();
        assert_eq!(tbl.rows.len(), row);
        let cols: Vec<&str> = tbl.columns.iter().map(|c| c.as_ref()).collect();
        assert_eq!(cols, vec!["id", "name", "pad"]);
    });

    // Dehydrating releases JsonTable; reactivating rebuilds it lazily in Table mode.
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(false, window, cx)));
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        assert!(view.json_table.is_none());
    });
    cx.update(|window, cx| tab.update(cx, |t, cx| t.set_active(true, window, cx)));
    wait_until(cx, |cx| {
        cx.read(|app| match &tab.read(app).response {
            ResponseState::Done { view, .. } => view.json_table.is_some(),
            _ => false,
        })
    });

    // Triggering async table extraction then immediately replacing the response must cancel
    // the stale table task and never overwrite the new plain-object response.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            if let ResponseState::Done { view, .. } = &mut t.response {
                view.json_table = None;
            }
            t.set_json_mode(JsonBodyMode::Table, window, cx);
            let next_body = BodyStore::in_memory(br#"{"plain":"object"}"#.to_vec());
            let next_view =
                ResponseView::prepare(meta("application/json", next_body.len()), &next_body);
            t.generation += 1;
            let g = t.generation;
            t.apply_outcome(g, Ok((next_body, next_view, None)), window, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|app| {
        let ResponseState::Done { view, .. } = &tab.read(app).response else {
            panic!("expected Done");
        };
        assert!(!view.has_json_table());
        assert!(view.json_table.is_none());
        assert_eq!(view.json_mode, JsonBodyMode::Text);
    });
}

#[gpui_kit::test]
fn runner_load_blocks_start(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cx = init(cx);
    let (url, seen) = recording_json_server("{}");
    let (folder, saved) = runner_fixture(cx, &[("test", url)]);
    let runner = new_runner(cx);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv");
    std::fs::write(&path, "id\n1\n2\n3\n").unwrap();
    cx.update(|_, cx| {
        runner.update(cx, |r, cx| {
            r.select_folder(folder, &saved, cx);
            r.load_data_file(&path, cx);
            assert!(r.data_loading);
            r.start(&saved, cx);
            let started = r.is_running();
            let iterations = r.iteration_count();
            assert!(
                !started,
                "runner started with {iterations} iteration(s) before the three-row file was ready"
            );
        })
    });
    wait_until(cx, |cx| cx.read(|app| !runner.read(app).data_loading));
    cx.update(|_, cx| runner.update(cx, |r, cx| r.start(&saved, cx)));
    wait_runner_done(&runner, cx);
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[gpui_kit::test]
fn protocol_buffers_share_capacity_across_tabs_and_reclaim_on_clear_and_drop(
    cx: &mut TestAppContext,
) {
    use super::buffer::ProtocolPool;
    use super::grpc::{GrpcStreamDir, GrpcStreamItem};
    use getcat_core::ws::{WsDir, WsKind, WsMessage};
    let cx = init(cx);
    cx.update(|_, cx| cx.set_global(ProtocolPool::new(4096)));
    let first = new_tab(cx);
    let second = new_tab(cx);
    let fill = |tab: &mut RequestTab| {
        tab.grpc_state.push_stream_item_with_budget(
            GrpcStreamItem {
                dir: GrpcStreamDir::Received,
                text: "x".repeat(4064),
                at_ms: 0,
            },
            8192,
        );
        assert_eq!(tab.grpc_state.stream_items.len(), 1);
    };
    let append = |tab: &mut RequestTab| {
        tab.ws.push_with_budget(
            WsMessage {
                dir: WsDir::Received,
                kind: WsKind::Text,
                data: vec![0; 1024],
                at_ms: 0,
            },
            8192,
        );
    };
    cx.update(|_, cx| {
        first.update(cx, |t, _| fill(t));
        second.update(cx, |t, _| {
            append(t);
            assert!(t.ws.messages.is_empty());
            assert_eq!(t.ws.omitted(), 1);
        });
        first.update(cx, |t, _| t.grpc_state.clear_messages());
        second.update(cx, |t, _| {
            for _ in 0..10000 {
                append(t);
            }
            assert_eq!(t.ws.messages.len(), 4);
            assert_eq!(t.ws.stats().received_bytes, 4096);
            t.ws.clear_messages();
        });
        first.update(cx, |t, _| fill(t));
    });
    // GPUI releases dropped entities at the end of an update cycle.
    cx.update(|_, _| drop(first));
    cx.update(|_, cx| {
        second.update(cx, |t, _| {
            append(t);
            assert_eq!(t.ws.messages.len(), 1);
        })
    });
}

#[gpui_kit::test]
fn large_protocol_histories_reuse_the_pool_after_eviction_clear_and_drop(cx: &mut TestAppContext) {
    use super::buffer::ProtocolPool;
    use super::grpc::{GrpcStreamDir, GrpcStreamItem};
    use getcat_core::ws::{WsDir, WsKind, WsMessage};

    const SIZE: usize = 256 * 1024;
    let cx = init(cx);
    cx.update(|_, cx| cx.set_global(ProtocolPool::new(SIZE)));
    let first = new_tab(cx);
    let second = new_tab(cx);
    let append = |t: &mut RequestTab, byte| {
        let data = vec![byte; SIZE];
        let ptr = data.as_ptr();
        t.ws.push_with_budget(
            WsMessage {
                dir: WsDir::Received,
                kind: WsKind::Binary,
                data,
                at_ms: 0,
            },
            SIZE,
        );
        assert_eq!(t.ws.messages.len(), 1);
        let retained = &t.ws.messages[0].data;
        assert_ne!(retained.as_ptr(), ptr);
        assert_eq!(retained.len(), SIZE);
        assert_eq!(retained[SIZE - 1], byte);
    };

    cx.update(|_, cx| {
        first.update(cx, |t, _| {
            for byte in 0..8 {
                append(t, byte);
            }
            assert_eq!(t.ws.omitted(), 7);
            assert_eq!(t.ws.stats().received_bytes, SIZE as u64);
            t.ws.clear_messages();
        });
        second.update(cx, |t, _| {
            let text = "猫".repeat((SIZE - 32) / 3);
            t.grpc_state.push_stream_item_with_budget(
                GrpcStreamItem {
                    dir: GrpcStreamDir::Received,
                    text: text.clone(),
                    at_ms: 0,
                },
                SIZE,
            );
            assert_eq!(&*t.grpc_state.stream_items[0].text, text);
        });
    });
    cx.update(|_, _| drop(second));
    cx.update(|_, cx| first.update(cx, |t, _| append(t, 42)));
}

#[test]
fn sidebar_overlay_threshold_and_width_preserve_editor_room() {
    use super::workspace::{
        SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MIN_WIDTH, overlay_sidebar_width, sidebar_uses_overlay,
    };

    // Unmeasured (0) defaults to docked.
    assert!(!sidebar_uses_overlay(0., SIDEBAR_DEFAULT_WIDTH));
    // 800px window -> middle_width = 720px: all valid sidebar widths (280/360/522) use overlay.
    assert!(sidebar_uses_overlay(720., SIDEBAR_MIN_WIDTH));
    assert!(sidebar_uses_overlay(720., SIDEBAR_DEFAULT_WIDTH));
    assert!(sidebar_uses_overlay(720., 522.));
    // 1000px window -> middle_width = 920px: 360px sidebar leaves 560 >= 480 -> docked.
    assert!(!sidebar_uses_overlay(920., SIDEBAR_DEFAULT_WIDTH));
    // 1000px window with wide 522px sidebar leaves 398 < 480 -> overlay.
    assert!(sidebar_uses_overlay(920., 522.));
    // 1280px window -> middle_width = 1200px: even 522px stays docked.
    assert!(!sidebar_uses_overlay(1200., 522.));

    // Overlay width clamps inside middle area while keeping preferred width bounded.
    assert_eq!(overlay_sidebar_width(720., 280.), 280.);
    assert_eq!(overlay_sidebar_width(720., 360.), 360.);
    assert_eq!(overlay_sidebar_width(720., 522.), 522.);
    assert_eq!(overlay_sidebar_width(400., 522.), 376.);
}

#[test]
fn request_sections_partition_keeps_active_visible() {
    use super::request_tab::RequestSection;
    use crate::ui::request_pane::partition_request_sections;

    // Wide request pane shows all 8 sections with no overflow.
    let (vis, ov) = partition_request_sections(700., RequestSection::Params);
    assert_eq!(vis.len(), 8);
    assert!(ov.is_empty());

    // Medium pane (500px) folds Scripts/Docs/Settings, unless one is active.
    let (vis, ov) = partition_request_sections(500., RequestSection::Params);
    assert_eq!(vis.len(), 5);
    assert_eq!(
        ov,
        vec![
            RequestSection::Scripts,
            RequestSection::Docs,
            RequestSection::Settings,
        ]
    );
    let (vis_settings, ov_settings) = partition_request_sections(500., RequestSection::Settings);
    assert!(vis_settings.contains(&RequestSection::Settings));
    assert!(!ov_settings.contains(&RequestSection::Settings));

    // Narrow pane (414px, e.g. 1280px side-by-side with 360px sidebar) folds Ops/Scripts/Docs/Settings.
    let (vis, ov) = partition_request_sections(414., RequestSection::Body);
    assert_eq!(
        vis,
        vec![
            RequestSection::Params,
            RequestSection::Auth,
            RequestSection::Headers,
            RequestSection::Body,
        ]
    );
    assert_eq!(ov.len(), 4);
    let (vis_ops, ov_ops) = partition_request_sections(414., RequestSection::Ops);
    assert!(vis_ops.contains(&RequestSection::Ops));
    assert_eq!(ov_ops.len(), 3);
}

#[test]
fn url_bar_density_tiers_step_down_smoothly() {
    use super::request_tab::{UrlBarDensity, url_bar_density_for};

    assert_eq!(url_bar_density_for(0.), UrlBarDensity::Normal);
    assert_eq!(url_bar_density_for(720.), UrlBarDensity::Normal);
    assert_eq!(url_bar_density_for(600.), UrlBarDensity::Compact);
    assert_eq!(url_bar_density_for(480.), UrlBarDensity::Tight);
}

#[gpui_kit::test]
fn narrow_window_sidebar_opens_as_overlay_and_collapses_on_item_open(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| window.blur(cx));

    let draw = |cx: &mut VisualTestContext, w: f32, h: f32| {
        let element = ws.clone();
        cx.draw(point(px(0.), px(0.)), size(px(w), px(h)), |_, _| {
            element.into_any_element()
        });
    };

    // Draw at 800x520 so middle_width is measured as ~720px (below docked threshold for 360px).
    draw(cx, 800., 520.);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_sidebar_section_in(SidebarSection::Templates, window, cx)
        })
    });
    draw(cx, 800., 520.);
    cx.read(|app| {
        assert!(!ws.read(app).sidebar_collapsed());
        assert!(ws.read(app).sidebar_uses_overlay());
    });
    assert!(
        cx.debug_bounds("sidebar-overlay").is_some(),
        "narrow window should render sidebar as overlay"
    );
    assert!(
        cx.debug_bounds("sidebar-panel").is_none(),
        "narrow window must not dock sidebar beside the URL bar"
    );

    // Opening a template from the overlay auto-collapses the sidebar while preserving width pref.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_template("openai-chat-vision", window, cx)
        })
    });
    cx.read(|app| {
        assert!(ws.read(app).sidebar_collapsed());
        assert_eq!(ws.read(app).sidebar_width(), None);
    });
}

#[gpui_kit::test]
fn auto_stacked_state_updates_on_narrow_pane_threshold(cx: &mut TestAppContext) {
    let cx = init(cx);
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::new(window, cx)));
    cx.update(|window, cx| window.blur(cx));

    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| ws.set_split(SplitDirection::Horizontal, cx));
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    cx.read(|app| {
        let t = tab.read(app);
        t.set_pane_width_for_test(720.);
        assert!(t.is_auto_stacked());
        assert_eq!(t.effective_split(), SplitDirection::Vertical);
        t.set_pane_width_for_test(900.);
        assert!(!t.is_auto_stacked());
        assert_eq!(t.effective_split(), SplitDirection::Horizontal);
    });
}

#[test]
fn response_compact_and_protocol_detail_thresholds() {
    use super::request_tab::{is_response_compact, is_response_narrow, use_detail_replace_mode};

    assert!(!is_response_compact(0.));
    assert!(is_response_compact(164.));
    assert!(!is_response_compact(320.));

    assert!(!is_response_narrow(0.));
    assert!(is_response_narrow(480.));
    assert!(!is_response_narrow(700.));

    assert!(!use_detail_replace_mode(0.));
    assert!(use_detail_replace_mode(180.));
    assert!(!use_detail_replace_mode(320.));
}

#[gpui_kit::test]
fn response_maximize_and_ws_compact_detail_preserve_state(cx: &mut TestAppContext) {
    use getcat_core::ws::{WsDir, WsKind, WsMessage};

    let cx = init(cx);
    let tab = new_tab(cx);

    // Compact response sizing and maximize toggle keep state intact.
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            t.set_response_pane_size_for_test(720., 164.);
            assert!(t.is_response_compact());
            assert!(!t.is_response_narrow());
            assert!(!t.response_maximized);
            t.toggle_response_maximized(cx);
            assert!(t.response_maximized);
            t.toggle_response_maximized(cx);
            assert!(!t.response_maximized);
        });
    });

    // WebSocket compact detail + collapsible composer preserve draft text and row selection.
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let composer = t.ensure_ws_composer(window, cx);
            composer.update(cx, |e, cx| e.set_value(r#"{"ping":"GetCat"}"#, window, cx));
            t.ws_toggle_composer_collapsed(cx);
            assert!(t.ws_composer_collapsed);
            assert_eq!(
                t.ws_composer.as_ref().unwrap().read(cx).text().to_string(),
                r#"{"ping":"GetCat"}"#
            );
            t.ws.messages.push(WsMessage {
                dir: WsDir::Received,
                kind: WsKind::Text,
                data: bytes::Bytes::from_static(br#"{"welcome":true}"#),
                at_ms: 10,
            });
            t.ws_select(0, cx);
            assert_eq!(t.ws.selected, Some(0));
            assert!(t.ws_detail_open);
            t.ws_back_to_list(cx);
            assert!(!t.ws_detail_open);
            assert_eq!(
                t.ws.selected,
                Some(0),
                "returning to list should preserve row highlight"
            );
            t.ws_clear_selection(cx);
            assert_eq!(t.ws.selected, None);
        });
    });
}

#[gpui_kit::test]
fn move_url_query_params_to_table_preserves_wire_order_and_allows_dedup_edit(
    cx: &mut TestAppContext,
) {
    let cx = init(cx);
    let tab = new_tab(cx);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.url.update(cx, |u, cx| {
                u.set_value("http://127.0.0.1:18765/slow?delay=2&type=json", window, cx)
            });
            t.params.update(cx, |p, cx| {
                p.set_values(&[KeyValue::new("delay", "0.1")], window, cx)
            });
            assert!(t.move_url_query_params_to_table(window, cx));
            assert_eq!(
                t.url.read(cx).value().as_ref(),
                "http://127.0.0.1:18765/slow"
            );
            let kvs = t.params.read(cx).values(cx);
            assert_eq!(kvs.len(), 3);
            assert_eq!((kvs[0].key.as_str(), kvs[0].value.as_str()), ("delay", "2"));
            assert_eq!(
                (kvs[1].key.as_str(), kvs[1].value.as_str()),
                ("type", "json")
            );
            assert_eq!(
                (kvs[2].key.as_str(), kvs[2].value.as_str()),
                ("delay", "0.1")
            );
        });
    });
}

#[gpui_kit::test]
fn write_extracted_variable_now_guards_missing_scopes_and_writes_explicit_target(
    cx: &mut TestAppContext,
) {
    let cx = init(cx);
    let tab = new_tab(cx);

    // Without active env or folder, neither Environment nor Folder silently falls back to Global.
    cx.update(|_, cx| {
        tab.update(cx, |t, cx| {
            assert_eq!(
                t.write_extracted_variable_now("lastDelay", "2.0", VarScope::Environment, cx),
                Err(OpSkip::NoActiveEnvironment)
            );
            assert_eq!(
                t.write_extracted_variable_now("lastDelay", "2.0", VarScope::Folder, cx),
                Err(OpSkip::NoFolder)
            );
            assert!(variables::variables(cx).globals.is_empty());

            // Explicit Global writes directly into globals.
            assert_eq!(
                t.write_extracted_variable_now("lastDelay", "2.0", VarScope::Global, cx),
                Ok(())
            );
            assert_eq!(variables::variables(cx).globals[0].key, "lastDelay");
            assert_eq!(variables::variables(cx).globals[0].value, "2.0");
        });
    });

    // With an active environment, Environment scope writes only to that environment.
    let env_id = cx.update(|_, cx| {
        let env = Environment::new("dev");
        let id = env.id;
        variables::update(cx, |s| {
            s.environments.push(env);
            s.active_environment = Some(id);
        });
        tab.update(cx, |t, cx| {
            assert_eq!(
                t.write_extracted_variable_now("envDelay", "2.0", VarScope::Environment, cx),
                Ok(())
            );
        });
        id
    });
    cx.read(|cx| {
        let env = variables::variables(cx).env(Some(env_id)).unwrap();
        assert_eq!(env.variables[0].key, "envDelay");
        assert_eq!(env.variables[0].value, "2.0");
    });
}

#[test]
fn ops_report_counts_failed_and_scope_skips_excluding_request_failed() {
    use super::response::OpsReport;
    use getcat_core::model::{PostOp, PostOpKind, ResponseSource};
    use getcat_core::ops::PostReport;

    let dummy = PostOp {
        enabled: true,
        kind: PostOpKind::Extract {
            scope: VarScope::Environment,
            key: "k".into(),
            source: ResponseSource::JsonPath {
                path: "$.delay".into(),
            },
        },
    };
    let report = OpsReport {
        pre: Vec::new(),
        pre_scripts: Vec::new(),
        post: PostReport {
            results: vec![
                (
                    dummy.clone(),
                    OpOutcome::Skipped(OpSkip::NoActiveEnvironment),
                ),
                (dummy.clone(), OpOutcome::Skipped(OpSkip::RequestFailed)),
                (dummy, OpOutcome::Failed(OpFailure::Missing)),
            ],
            extracted: Vec::new(),
            script_outcomes: Vec::new(),
            script_mutations: Vec::new(),
        },
    };
    assert_eq!(report.passed(), 0);
    assert_eq!(report.failed(), 1);
    assert_eq!(report.skipped_scope(), 1);
}

#[gpui_kit::test]
fn open_history_entry_tracks_origin_without_sending_and_clears_on_save(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let cx = init(cx);
    let mut loaded = getcat_core::store::Loaded::default();
    let mut entry = history_entry_with(|e| {
        e.draft.method = Method::Post;
        e.draft.url = "http://127.0.0.1:18765/status/404?order=42".into();
        e.status = Some(404);
    });
    entry.timestamp = getcat_core::model::now_ms();
    let entry_id = entry.id;
    loaded.history = vec![entry];

    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::restore(loaded, window, cx)));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_history_entry(entry_id, window, cx));
    });
    let tab = cx.read(|app| ws.read(app).active_tab());
    cx.read(|app| {
        let t = tab.read(app);
        assert!(t.history_origin.is_some());
        assert_eq!(t.history_origin.as_ref().unwrap().status, Some(404));
        assert!(matches!(t.response, ResponseState::Idle));
        assert!(t.tab_tooltip(app).contains("404"));
        assert!(t.history_origin_badge().unwrap().contains("404"));
    });

    // Saving clears the history provenance badge.
    cx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.finish_save(tab.clone(), "Saved 404".into(), None, cx);
        });
    });
    cx.read(|app| {
        assert!(tab.read(app).history_origin.is_none());
    });
}

#[gpui_kit::test]
fn empty_url_send_uses_structured_localized_prompt_and_clears_on_edit(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let cx = init(cx);
    let tab = new_tab(cx);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| t.send(window, cx));
    });
    cx.read(|app| {
        let t = tab.read(app);
        assert_eq!(t.prepare_error, Some(RequestError::EmptyUrl));
        assert_eq!(
            crate::ui::text::prepare_error_line(&RequestError::EmptyUrl).as_ref(),
            "Please enter a request URL"
        );
    });

    // Chinese locale has zero raw English "URL must not be empty" jargon.
    rust_i18n::set_locale(crate::i18n::ZH_CN);
    assert_eq!(
        crate::ui::text::prepare_error_line(&RequestError::EmptyUrl).as_ref(),
        "请输入请求地址"
    );
    rust_i18n::set_locale(crate::i18n::EN);

    // Typing a URL clears the empty-URL error automatically.
    change_url(&tab, "https://example.com", cx);
    cx.read(|app| {
        assert!(tab.read(app).prepare_error.is_none());
    });
}

#[gpui_kit::test]
fn logo_and_rail_home_reset_to_clean_main_view_across_themes(cx: &mut TestAppContext) {
    use crate::state::workspace::{MainViewMode, ToolSection};
    use gpui_kit::component::{Theme, ThemeMode};

    cx.executor().allow_parking();
    let (ws, cx, _store, _dir) = workspace_in_root_window(cx);

    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        cx.update(|_, cx| Theme::change(mode, None, cx));
        draw_window(cx);

        let rail = cx
            .debug_bounds("sidebar-rail")
            .expect("sidebar rail must render");
        let logo = cx.debug_bounds("logo").expect("logo button must render");
        let rail_home = cx
            .debug_bounds("rail-home")
            .expect("home rail button must render");
        let rail_overview = cx
            .debug_bounds("rail-workspace-overview")
            .expect("workspace overview rail button must render");

        for (name, b) in [
            ("logo", logo),
            ("rail-home", rail_home),
            ("rail-workspace-overview", rail_overview),
        ] {
            assert!(
                b.size.width > px(0.) && b.size.height > px(0.),
                "{name} collapsed in {mode:?}: {:?}",
                b.size
            );
            assert!(
                b.left() >= rail.left()
                    && b.right() <= rail.right()
                    && b.top() >= rail.top()
                    && b.bottom() <= rail.bottom(),
                "{name} ({b:?}) must sit inside sidebar-rail ({rail:?}) in {mode:?}"
            );
        }
        assert!(
            logo.bottom() <= rail_home.top() && rail_home.bottom() <= rail_overview.top(),
            "top rail controls must stack without overlap: logo={logo:?}, home={rail_home:?}, overview={rail_overview:?}"
        );
    }

    cx.read(|app| {
        assert!(ws.read(app).is_clean_main_view());
    });

    // Click Workspace Overview and open Saved sidebar, then click rail-home to reset cleanly.
    let rail_overview = cx
        .debug_bounds("rail-workspace-overview")
        .expect("workspace overview button");
    cx.simulate_click(rail_overview.center(), Modifiers::none());
    cx.update(|window, cx| {
        ws.update(cx, |w, cx| {
            w.open_sidebar_section_in(SidebarSection::Saved, window, cx)
        });
    });
    draw_window(cx);
    cx.read(|app| {
        let w = ws.read(app);
        assert_eq!(w.main_view(), MainViewMode::WorkspaceOverview);
        assert!(!w.sidebar_collapsed());
        assert!(!w.is_clean_main_view());
    });

    let rail_home = cx.debug_bounds("rail-home").expect("home button");
    cx.simulate_click(rail_home.center(), Modifiers::none());
    draw_window(cx);
    cx.read(|app| {
        let w = ws.read(app);
        assert_eq!(w.main_view(), MainViewMode::Requests);
        assert!(w.sidebar_collapsed());
        assert!(w.is_clean_main_view());
    });

    // Open Overview, History sidebar, and MCP drawer, then click Logo to reset everything.
    cx.update(|window, cx| {
        ws.update(cx, |w, cx| {
            w.open_workspace_overview(cx);
            w.open_sidebar_section_in(SidebarSection::History, window, cx);
            w.toggle_mcp_server_drawer(window, cx);
        });
    });
    draw_window(cx);
    cx.read(|app| {
        let w = ws.read(app);
        assert_eq!(w.main_view(), MainViewMode::WorkspaceOverview);
        assert!(!w.sidebar_collapsed());
        assert!(w.is_mcp_server_open());
        assert!(!w.is_clean_main_view());
    });

    let logo = cx.debug_bounds("logo").expect("logo button");
    cx.simulate_click(logo.center(), Modifiers::none());
    draw_window(cx);
    cx.read(|app| {
        let w = ws.read(app);
        assert_eq!(w.main_view(), MainViewMode::Requests);
        assert!(!w.is_mcp_server_open());
        assert!(w.sidebar_collapsed());
        assert!(w.is_clean_main_view());
    });

    // Open a right-hand tool drawer in Requests, click Overview to dismiss it and reveal Overview,
    // then click rail-home to return cleanly to Requests.
    cx.update(|window, cx| {
        ws.update(cx, |w, cx| {
            w.open_tool_section(ToolSection::Variables, window, cx)
        });
    });
    draw_window(cx);
    cx.read(|app| {
        let w = ws.read(app);
        assert_eq!(w.open_tool(), Some(ToolSection::Variables));
        assert!(!w.is_clean_main_view());
    });

    let rail_overview = cx
        .debug_bounds("rail-workspace-overview")
        .expect("workspace overview button");
    cx.simulate_click(rail_overview.center(), Modifiers::none());
    draw_window(cx);
    cx.read(|app| {
        let w = ws.read(app);
        assert_eq!(w.open_tool(), None);
        assert_eq!(w.main_view(), MainViewMode::WorkspaceOverview);
        assert!(!w.is_clean_main_view());
    });

    let rail_home = cx.debug_bounds("rail-home").expect("home button");
    cx.simulate_click(rail_home.center(), Modifiers::none());
    draw_window(cx);
    cx.read(|app| {
        assert!(ws.read(app).is_clean_main_view());
    });
}

#[gpui_kit::test]
fn mislabeled_text_html_json_response_formats_pretty_and_preserves_raw(cx: &mut TestAppContext) {
    use gpui_kit::component::dock::BasePanel as _;

    let cx = init(cx);
    let tab = new_tab(cx);
    let raw_json = "{\n    \"code\":\"1\",\n    \"city\":\"北京\",\n    \"data\":[\n        {\"date\":\"\",\n        \"temperature\":\" ~ \"\n        }\n    ]\n}";
    let body = BodyStore::in_memory(raw_json.as_bytes().to_vec());
    let view = ResponseView::prepare(meta("text/html; charset=utf-8", body.len()), &body);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            assert!(t.pretty);
            let ResponseState::Done { view, .. } = &t.response else {
                panic!("expected Done");
            };
            assert_eq!(view.kind, getcat_core::detect::ContentKind::Json);
            assert_eq!(view.kind.editor_language(), "json");
            let pretty_text = t.copy_target_text().expect("pretty body text");
            assert!(pretty_text.contains("\n  \"code\": \"1\","));
            assert!(pretty_text.contains("\n      \"date\": \"\","));
            assert_eq!(
                t.response_editor()
                    .expect("A-tier editor")
                    .read(cx)
                    .text()
                    .to_string(),
                pretty_text
            );

            t.set_pretty(false, window, cx);
            assert_eq!(t.copy_target_text().as_deref(), Some(raw_json));
            assert_eq!(
                t.response_editor()
                    .expect("A-tier editor")
                    .read(cx)
                    .text()
                    .to_string(),
                raw_json
            );

            // Switch back to Pretty, dehydrate in background, and reactivate -> still JSON pretty.
            t.set_pretty(true, window, cx);
            t.set_active(false, window, cx);
            t.set_active(true, window, cx);
            assert_eq!(t.copy_target_text().as_deref(), Some(pretty_text.as_str()));
        });
    });
}

#[gpui_kit::test]
fn llm_display_defaults_global_and_per_request_override_without_dirtying_on_toolbar_toggle(
    cx: &mut TestAppContext,
) {
    use crate::state::request_tab::LlmJsonMode;
    use getcat_core::model::{LlmContentMode, LlmViewMode};

    let cx = init(cx);
    let tab = new_tab(cx);

    let llm_json_bytes = br#"{
        "id": "chatcmpl-123",
        "object": "chat.completion",
        "model": "gpt-4o-mini",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "reasoning_content": "Let me think carefully.",
                "content": "**Hello** world!"
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 120,
            "completion_tokens": 45,
            "total_tokens": 165,
            "completion_tokens_details": { "reasoning_tokens": 20 }
        }
    }"#;

    // 1. Default global settings: Rendered + Concise.
    let body1 = BodyStore::in_memory(llm_json_bytes.to_vec());
    let view1 = ResponseView::prepare(meta("application/json", body1.len()), &body1);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.mark_clean(cx);
            let g = t.generation;
            t.apply_outcome(g, Ok((body1, view1, None)), window, cx);
            assert_eq!(t.llm_json_mode, LlmJsonMode::Concise);
            assert!(t.sse_markdown);
            assert!(!t.dirty);
            assert_eq!(t.copy_target_text().as_deref(), Some("**Hello** world!"));

            // Temporary toolbar toggles must never mutate options or mark dirty.
            t.set_llm_json_mode(LlmJsonMode::Advanced, window, cx);
            t.set_done_sse_markdown(false, window, cx);
            t.toggle_llm_outline_collapsed(cx);
            assert!(!t.dirty);
            assert!(t.options.llm_content_mode.is_none());
            assert!(t.options.llm_view_mode.is_none());
        });
    });

    // 2. Global settings: Extracted + Advanced.
    cx.update(|_, cx| {
        settings::update(cx, |s| {
            s.llm_content_mode = LlmContentMode::Extracted;
            s.llm_view_mode = LlmViewMode::Advanced;
        });
    });
    let body2 = BodyStore::in_memory(llm_json_bytes.to_vec());
    let view2 = ResponseView::prepare(meta("application/json", body2.len()), &body2);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body2, view2, None)), window, cx);
            assert_eq!(t.llm_json_mode, LlmJsonMode::Advanced);
            assert_eq!(t.sse_mode, SseBodyMode::Advanced);
            assert!(!t.sse_markdown);
            assert!(t.llm_adv.think_raw);
            assert!(t.llm_adv.answer_raw);
        });
    });

    // 3. Per-request override -> Raw takes precedence over global settings.
    let body3 = BodyStore::in_memory(llm_json_bytes.to_vec());
    let view3 = ResponseView::prepare(meta("application/json", body3.len()), &body3);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let mut opts = t.options.clone();
            opts.llm_content_mode = Some(LlmContentMode::Raw);
            t.set_options(opts, cx);
            assert!(t.dirty, "changing saved RequestOptions marks tab dirty");
            let g = t.generation;
            t.apply_outcome(g, Ok((body3, view3, None)), window, cx);
            assert_eq!(t.llm_json_mode, LlmJsonMode::Source);
            assert_eq!(t.sse_mode, SseBodyMode::Raw);
            assert!(!t.sse_markdown);
        });
    });
}

#[gpui_kit::test]
fn llm_sse_think_tags_stripping_concise_and_advanced_directory_navigation(cx: &mut TestAppContext) {
    use crate::state::request_tab::{LlmJsonMode, LlmSectionId};
    use getcat_core::sse::SseEventCategory;

    let cx = init(cx);
    let tab = new_tab(cx);

    let sse_payload = concat!(
        "data: {\"id\":\"cmpl-1\",\"model\":\"deepseek-r1\",\"choices\":[{\"delta\":{\"content\":\"<think>Step 1: analyze\\n</think>Final answer here.\"}}]}\n\n",
        "data: {\"id\":\"cmpl-1\",\"model\":\"deepseek-r1\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\\\"Tokyo\\\"}\"}}]}}]}\n\n",
        "data: {\"id\":\"cmpl-1\",\"model\":\"deepseek-r1\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":50,\"total_tokens\":150}}\n\n",
        "data: [DONE]\n\n"
    );
    let body = BodyStore::in_memory(sse_payload.as_bytes().to_vec());
    let mut m = meta("text/event-stream", body.len());
    m.headers
        .push(("x-ratelimit-limit-requests".into(), "100".into()));
    m.headers
        .push(("x-ratelimit-remaining-requests".into(), "82".into()));
    let view = ResponseView::prepare(m, &body);

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
            assert_eq!(t.sse_mode, SseBodyMode::Text);
            // Inline <think> stripped in Concise view by default.
            assert_eq!(t.copy_target_text().as_deref(), Some("Final answer here."));

            // Disabling inline <think> stripping restores raw content in Concise view.
            let mut opts = t.options.clone();
            opts.llm_parse_think_tags = Some(false);
            t.set_options(opts, cx);
            assert_eq!(
                t.copy_target_text().as_deref(),
                Some("<think>Step 1: analyze\n</think>Final answer here.")
            );

            // Re-enable stripping and switch to Advanced view.
            let mut opts = t.options.clone();
            opts.llm_parse_think_tags = Some(true);
            t.set_options(opts, cx);
            t.set_sse_mode(SseBodyMode::Advanced, window, cx);
            assert_eq!(t.copy_target_text().as_deref(), Some("Final answer here."));

            // Focus-only left rail navigation: select section -> toggle tool KV table -> filter.
            t.select_llm_section(LlmSectionId::ToolCall(0), cx);
            assert_eq!(t.llm_adv.active_section, Some(LlmSectionId::ToolCall(0)));
            t.select_llm_section(LlmSectionId::Usage, cx);
            assert_eq!(t.llm_adv.active_section, Some(LlmSectionId::Usage));
            t.set_llm_tool_kv_mode(0, true, cx);
            assert!(t.llm_adv.tool_kv_mode.contains(&0));
            t.set_llm_think_raw(true, cx);
            t.set_llm_answer_raw(true, cx);
            t.set_llm_event_filter(Some(SseEventCategory::ToolCall), cx);
            assert_eq!(t.llm_adv.event_filter, Some(SseEventCategory::ToolCall));

            // Cmd+F from Advanced SSE switches to Raw so the read-only editor can be searched.
            t.find_in_response(window, cx);
            assert_eq!(t.sse_mode, SseBodyMode::Raw);
            assert!(t.response_editor().is_some());
        });
    });

    // Also verify Cmd+F from Advanced non-streaming LLM JSON switches to Source.
    let json_bytes = br#"{"id":"chatcmpl-9","object":"chat.completion","model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"Done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#;
    let body_j = BodyStore::in_memory(json_bytes.to_vec());
    let view_j = ResponseView::prepare(meta("application/json", body_j.len()), &body_j);
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body_j, view_j, None)), window, cx);
            t.set_llm_json_mode(LlmJsonMode::Advanced, window, cx);
            t.find_in_response(window, cx);
            assert_eq!(t.llm_json_mode, LlmJsonMode::Source);
            assert!(t.response_editor().is_some());
        });
    });
}

#[gpui_kit::test]
fn llm_live_raw_mode_and_advanced_renders_in_light_and_dark_themes(cx: &mut TestAppContext) {
    use crate::state::request_tab::{LlmJsonMode, LlmSectionId};
    use gpui_kit::component::{Theme, ThemeMode};

    let cx = init(cx);
    let tab = new_tab(cx);

    // 1. Live streaming in Raw mode preserves wire bytes; Concise hides pre-answer thinking.
    let mut live = crate::state::response::SseLive::with_keep_raw(true);
    let chunk1 = b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Planning...\"}}]}\n\n";
    let chunk2 = b"data: {\"choices\":[{\"delta\":{\"content\":\"Answer!\"}}]}\n\n";
    live.push(chunk1, Duration::from_millis(20));
    live.push(chunk2, Duration::from_millis(80));
    assert!(live.raw_text().contains("Planning..."));
    assert_eq!(live.first_thinking, Some(Duration::from_millis(20)));
    assert_eq!(live.first_answer, Some(Duration::from_millis(80)));

    let live_view = cx.update(|_, cx| {
        let weak = tab.downgrade();
        let scroll = tab.read(cx).sse_live_scroll.clone();
        cx.new(|_| {
            crate::ui::response_pane::SseLiveView::new(SseBodyMode::Raw, false, true, weak, scroll)
        })
    });
    cx.update(|_, cx| {
        live_view.update(cx, |v, cx| {
            v.sync_live(&live, SseBodyMode::Raw, false, true, cx);
            v.sync_live(&live, SseBodyMode::Advanced, true, true, cx);
            v.sync_live(&live, SseBodyMode::Text, true, true, cx);
        });
    });

    // 2. Render rich LLM response (thinking + truncated invalid tool JSON + citations + logprobs +
    //    rate-limit headers) in both Light and Dark themes across Concise and every Advanced
    //    focused section, including collapsed rail state.
    let rich_json = br#"{
        "id": "chatcmpl-rich",
        "object": "chat.completion",
        "model": "gpt-4o-2024-11-20",
        "system_fingerprint": "fp_abc123",
        "service_tier": "default",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "reasoning_content": "Checking tool schema before calling.",
                "content": "Here is the summary.",
                "tool_calls": [
                    {
                        "id": "call_ok",
                        "type": "function",
                        "function": { "name": "lookup", "arguments": "{\"q\":\"rust\"}" }
                    },
                    {
                        "id": "call_bad",
                        "type": "function",
                        "function": { "name": "write_file", "arguments": "{\"path\":\"/tmp/a" }
                    }
                ]
            },
            "finish_reason": "length",
            "logprobs": {
                "content": [
                    { "token": "Here", "logprob": -0.05, "top_logprobs": [{"token": "Here", "logprob": -0.05}, {"token": "The", "logprob": -3.1}] },
                    { "token": " is", "logprob": -0.4, "top_logprobs": [] },
                    { "token": " summary", "logprob": -1.2, "top_logprobs": [] }
                ]
            }
        }],
        "usage": {
            "prompt_tokens": 1000,
            "completion_tokens": 300,
            "total_tokens": 1300,
            "prompt_tokens_details": { "cached_tokens": 600 },
            "completion_tokens_details": { "reasoning_tokens": 120 }
        }
    }"#;

    let body = BodyStore::in_memory(rich_json.to_vec());
    let mut m = meta("application/json", body.len());
    m.headers
        .push(("x-ratelimit-limit-tokens".into(), "100000".into()));
    m.headers
        .push(("x-ratelimit-remaining-tokens".into(), "92500".into()));
    m.headers
        .push(("x-ratelimit-reset-tokens".into(), "12s".into()));
    let view = ResponseView::prepare(m, &body);
    assert!(
        view.llm_json
            .as_ref()
            .expect("llm json")
            .report
            .has_warning()
    );

    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            let g = t.generation;
            t.apply_outcome(g, Ok((body, view, None)), window, cx);
        });
    });

    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        cx.update(|window, cx| {
            Theme::change(mode, Some(window), cx);
            tab.update(cx, |t, cx| {
                t.set_llm_json_mode(LlmJsonMode::Concise, window, cx);
            });
        });
        draw_window(cx);

        cx.update(|window, cx| {
            tab.update(cx, |t, cx| {
                t.set_llm_json_mode(LlmJsonMode::Advanced, window, cx);
            });
        });
        draw_window(cx);

        for sec in [
            LlmSectionId::Thinking,
            LlmSectionId::ToolCall(0),
            LlmSectionId::ToolCall(1),
            LlmSectionId::Answer,
            LlmSectionId::Logprobs,
            LlmSectionId::Usage,
            LlmSectionId::Metadata,
            LlmSectionId::Ledger,
        ] {
            cx.update(|_, cx| {
                tab.update(cx, |t, cx| {
                    t.select_llm_section(sec, cx);
                });
            });
            draw_window(cx);
        }

        // Verify collapsed rail state (icon-only expand button inside section header).
        cx.update(|_, cx| {
            tab.update(cx, |t, cx| {
                t.set_llm_tool_kv_mode(0, true, cx);
                t.select_llm_section(LlmSectionId::ToolCall(0), cx);
                t.toggle_llm_outline_collapsed(cx);
            });
        });
        draw_window(cx);

        cx.update(|_, cx| {
            tab.update(cx, |t, cx| {
                t.toggle_llm_outline_collapsed(cx);
                t.set_llm_tool_kv_mode(0, false, cx);
            });
        });
    }
}
