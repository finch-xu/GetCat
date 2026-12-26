//! Right slide-over drawer for Local Mock Server (`getcat_core::mock_server`) and
//! Local HTTP Capture Proxy (`getcat_core::capture_proxy`).
//!
//! Kept as an independent GPUI entity so rendering never re-enters `Workspace`.
//! Workspace supplies the current saved requests when starting the mock server and handles
//! "Open in Tab" / "Save to Collection" events for captured proxy requests.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use getcat_core::capture_proxy::{
    CaptureProxy, CaptureProxyConfig, CaptureProxyHandle, CapturedExchange, DEFAULT_PROXY_PORT,
};
use getcat_core::mock_server::{
    DEFAULT_MOCK_PORT, MockHitEvent, MockRouter, MockServer, MockServerConfig, MockServerHandle,
};
use getcat_core::model::{Method, RequestBadge, RequestDraft, SavedRequest, Ulid, now_ms};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, IndexPath, Sizable, ThemeStyled as _,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    select::{Select, SelectEvent, SelectState},
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_tokio::Tokio;

use crate::i18n::{Locale, tr};
use crate::state::collections::{self, CollectionsHandle};
use crate::state::folder_tree;
use crate::state::variables;
use crate::ui::{badge_color, format_duration, format_history_time, status_color};

/// Width of the Mock & Capture drawer.
pub const MOCK_PROXY_SHEET_WIDTH: f32 = 560.;

const MAX_LOG_ENTRIES: usize = 500;
/// Maximum retained byte budget across all captured exchanges in the UI list (headers, previews,
/// and stored drafts combined). Whichever limit (`MAX_LOG_ENTRIES` or `MAX_CAPTURED_BYTES`) is
/// reached first triggers oldest-entry eviction.
pub(crate) const MAX_CAPTURED_BYTES: usize =
    64 * 1024 * 1024 - getcat_core::capture_proxy::MAX_QUEUED_BYTES;
/// Maximum events drained per UI batch so bursts cannot stall frame rendering.
const MAX_EVENT_BATCH: usize = 64;
const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MockProxyTab {
    #[default]
    MockServer,
    CaptureProxy,
}

/// Actions delegated back to `Workspace`.
#[derive(Debug, Clone)]
pub enum MockProxySheetEvent {
    StartMock,
    OpenCapturedDraft(RequestDraft),
    SaveCapturedDraft {
        id: Ulid,
        name: String,
        draft: RequestDraft,
    },
}

pub struct MockProxySheet {
    tab: MockProxyTab,
    // Mock server state
    folder_select: Entity<SelectState<Vec<SharedString>>>,
    /// `None` at index 0 means "All folders"; subsequent entries map to folder IDs.
    folder_options: Vec<Option<Ulid>>,
    selected_folder: Option<Ulid>,
    mock_port_input: Entity<InputState>,
    mock_starting: bool,
    mock_stopping: bool,
    mock_handle: Option<MockServerHandle>,
    mock_url: Option<String>,
    mock_route_count: usize,
    mock_error: Option<SharedString>,
    mock_hits: VecDeque<MockHitEvent>,
    mock_dropped_counter: Option<Arc<AtomicU64>>,
    mock_dropped_events: u64,
    mock_list_scroll: UniformListScrollHandle,
    mock_copied: bool,
    mock_copy_gen: u64,
    mock_task: Option<Task<()>>,
    mock_stop_task: Option<Task<()>>,
    // Capture proxy state
    proxy_port_input: Entity<InputState>,
    proxy_starting: bool,
    proxy_stopping: bool,
    proxy_handle: Option<CaptureProxyHandle>,
    proxy_url: Option<String>,
    proxy_error: Option<SharedString>,
    captured: VecDeque<CapturedExchange>,
    captured_bytes: usize,
    max_captured_bytes: usize,
    proxy_dropped_counter: Option<Arc<AtomicU64>>,
    proxy_dropped_events: u64,
    proxy_list_scroll: UniformListScrollHandle,
    saved_capture_ids: HashSet<Ulid>,
    proxy_copied: bool,
    proxy_copy_gen: u64,
    proxy_task: Option<Task<()>>,
    proxy_stop_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<MockProxySheetEvent> for MockProxySheet {}

impl MockProxySheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folder_select = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let mock_port_input =
            cx.new(|cx| InputState::new(window, cx).default_value(DEFAULT_MOCK_PORT.to_string()));
        let proxy_port_input =
            cx.new(|cx| InputState::new(window, cx).default_value(DEFAULT_PROXY_PORT.to_string()));

        let subs = vec![
            cx.subscribe_in(
                &folder_select,
                window,
                |this, sel, _: &SelectEvent<Vec<SharedString>>, _, cx| {
                    let ix = sel.read(cx).selected_index(cx).map(|p| p.row).unwrap_or(0);
                    this.selected_folder = this.folder_options.get(ix).copied().flatten();
                    cx.notify();
                },
            ),
            cx.observe_global_in::<CollectionsHandle>(window, |this, window, cx| {
                this.refresh_folders(window, cx);
            }),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.refresh_folders(window, cx);
            }),
        ];

        let mut sheet = Self {
            tab: MockProxyTab::default(),
            folder_select,
            folder_options: Vec::new(),
            selected_folder: None,
            mock_port_input,
            mock_starting: false,
            mock_stopping: false,
            mock_handle: None,
            mock_url: None,
            mock_route_count: 0,
            mock_error: None,
            mock_hits: VecDeque::new(),
            mock_dropped_counter: None,
            mock_dropped_events: 0,
            mock_list_scroll: UniformListScrollHandle::new(),
            mock_copied: false,
            mock_copy_gen: 0,
            mock_task: None,
            mock_stop_task: None,
            proxy_port_input,
            proxy_starting: false,
            proxy_stopping: false,
            proxy_handle: None,
            proxy_url: None,
            proxy_error: None,
            captured: VecDeque::new(),
            captured_bytes: 0,
            max_captured_bytes: MAX_CAPTURED_BYTES,
            proxy_dropped_counter: None,
            proxy_dropped_events: 0,
            proxy_list_scroll: UniformListScrollHandle::new(),
            saved_capture_ids: HashSet::new(),
            proxy_copied: false,
            proxy_copy_gen: 0,
            proxy_task: None,
            proxy_stop_task: None,
            _subscriptions: subs,
        };
        sheet.refresh_folders(window, cx);
        sheet
    }

    pub fn is_any_running(&self) -> bool {
        self.mock_handle.is_some() || self.proxy_handle.is_some()
    }

    pub fn refresh_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut options = vec![None];
        let mut labels = vec![tr!("collab_tools_ui.mock.all_folders")];
        for (id, label) in folder_tree::folder_options(collections::collections(cx)) {
            options.push(Some(id));
            labels.push(SharedString::from(label));
        }
        self.folder_options = options;
        let selected_row = self
            .folder_options
            .iter()
            .position(|opt| *opt == self.selected_folder)
            .unwrap_or(0);
        if selected_row == 0 {
            self.selected_folder = None;
        }
        self.folder_select.update(cx, |s, cx| {
            s.set_items(labels, window, cx);
            s.set_selected_index(Some(IndexPath::new(selected_row)), window, cx);
        });
        cx.notify();
    }

    /// Starts the local HTTP mock server compiled against the latest saved requests.
    pub fn start_mock(&mut self, saved: &[SavedRequest], cx: &mut Context<Self>) {
        if self.mock_starting || self.mock_stopping || self.mock_handle.is_some() {
            return;
        }
        let port_str = self.mock_port_input.read(cx).value();
        let Ok(port) = port_str.trim().parse::<u16>() else {
            self.mock_error = Some(tr!("collab_tools_ui.mock.invalid_port"));
            cx.notify();
            return;
        };

        let sets = variables::variables(cx).clone();
        let env_id = sets.active_environment;
        let router = MockRouter::compile(
            collections::collections(cx),
            saved,
            &sets,
            self.selected_folder,
            env_id,
        );
        let route_count = router.routes().len();
        let config = MockServerConfig {
            port,
            ..MockServerConfig::default()
        };

        self.mock_starting = true;
        self.mock_error = None;
        self.mock_dropped_events = 0;
        self.mock_dropped_counter = None;
        cx.notify();

        let start_fut = Tokio::spawn_result(cx, async move {
            MockServer::start(config, router)
                .await
                .map_err(anyhow::Error::from)
        });
        self.mock_task = Some(cx.spawn(async move |this, cx| {
            let started = start_fut.await;
            let rx = match started {
                Ok((handle, rx)) => {
                    let url = handle.url();
                    let dropped_counter = handle.dropped_events_counter();
                    let ok = this.update(cx, |s, cx| {
                        s.mock_starting = false;
                        s.mock_url = Some(url);
                        s.mock_route_count = route_count;
                        s.mock_dropped_counter = Some(dropped_counter);
                        s.mock_handle = Some(handle);
                        s.mock_error = None;
                        cx.notify();
                    });
                    if ok.is_err() {
                        return;
                    }
                    rx
                }
                Err(err) => {
                    let _ = this.update(cx, |s, cx| {
                        s.mock_starting = false;
                        s.mock_error = Some(err.to_string().into());
                        s.mock_task = None;
                        cx.notify();
                    });
                    return;
                }
            };

            let mut rx = rx;
            while let Some(first) = rx.recv().await {
                let mut batch = vec![first];
                while batch.len() < MAX_EVENT_BATCH {
                    match rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                let alive = this.update(cx, |s, cx| {
                    for ev in batch {
                        s.mock_hits.push_front(ev);
                        if s.mock_hits.len() > MAX_LOG_ENTRIES {
                            s.mock_hits.pop_back();
                        }
                    }
                    if let Some(counter) = &s.mock_dropped_counter {
                        s.mock_dropped_events = counter.load(Ordering::Relaxed);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
        }));
    }

    pub fn stop_mock(&mut self, cx: &mut Context<Self>) {
        self.mock_starting = false;
        self.mock_task = None;
        self.mock_url = None;
        self.mock_route_count = 0;
        self.mock_copied = false;
        if let Some(handle) = self.mock_handle.take() {
            self.mock_stopping = true;
            let stop_fut = Tokio::spawn(cx, async move {
                handle.shutdown().await;
            });
            self.mock_stop_task = Some(cx.spawn(async move |this, cx| {
                let _ = stop_fut.await;
                let _ = this.update(cx, |s, cx| {
                    s.mock_stopping = false;
                    s.mock_stop_task = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    pub fn start_proxy(&mut self, cx: &mut Context<Self>) {
        if self.proxy_starting || self.proxy_stopping || self.proxy_handle.is_some() {
            return;
        }
        let port_str = self.proxy_port_input.read(cx).value();
        let Ok(port) = port_str.trim().parse::<u16>() else {
            self.proxy_error = Some(tr!("collab_tools_ui.mock.invalid_port"));
            cx.notify();
            return;
        };
        let config = CaptureProxyConfig {
            port,
            ..CaptureProxyConfig::default()
        };

        self.proxy_starting = true;
        self.proxy_error = None;
        self.proxy_dropped_events = 0;
        self.proxy_dropped_counter = None;
        cx.notify();

        let start_fut = Tokio::spawn_result(cx, async move {
            CaptureProxy::start(config)
                .await
                .map_err(anyhow::Error::from)
        });
        self.proxy_task = Some(cx.spawn(async move |this, cx| {
            let started = start_fut.await;
            let rx = match started {
                Ok((handle, rx)) => {
                    let url = handle.proxy_url();
                    let dropped_counter = handle.dropped_events_counter();
                    let ok = this.update(cx, |s, cx| {
                        s.proxy_starting = false;
                        s.proxy_url = Some(url);
                        s.proxy_dropped_counter = Some(dropped_counter);
                        s.proxy_handle = Some(handle);
                        s.proxy_error = None;
                        cx.notify();
                    });
                    if ok.is_err() {
                        return;
                    }
                    rx
                }
                Err(err) => {
                    let _ = this.update(cx, |s, cx| {
                        s.proxy_starting = false;
                        s.proxy_error = Some(err.to_string().into());
                        s.proxy_task = None;
                        cx.notify();
                    });
                    return;
                }
            };

            let mut rx = rx;
            while let Some(first) = rx.recv().await {
                let mut batch = vec![first];
                while batch.len() < MAX_EVENT_BATCH {
                    match rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                let alive = this.update(cx, |s, cx| {
                    for ev in batch {
                        s.push_captured(ev.into_exchange());
                    }
                    if let Some(counter) = &s.proxy_dropped_counter {
                        s.proxy_dropped_events = counter.load(Ordering::Relaxed);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
        }));
    }

    pub fn stop_proxy(&mut self, cx: &mut Context<Self>) {
        self.proxy_starting = false;
        self.proxy_task = None;
        self.proxy_url = None;
        self.proxy_copied = false;
        if let Some(handle) = self.proxy_handle.take() {
            self.proxy_stopping = true;
            let stop_fut = Tokio::spawn(cx, async move {
                handle.shutdown().await;
            });
            self.proxy_stop_task = Some(cx.spawn(async move |this, cx| {
                let _ = stop_fut.await;
                let _ = this.update(cx, |s, cx| {
                    s.proxy_stopping = false;
                    s.proxy_stop_task = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    fn push_captured(&mut self, ev: CapturedExchange) {
        let entry_bytes = ev.estimated_bytes();
        if entry_bytes > self.max_captured_bytes {
            return;
        }
        self.captured.push_front(ev);
        self.captured_bytes = self.captured_bytes.saturating_add(entry_bytes);
        while self.captured.len() > MAX_LOG_ENTRIES || self.captured_bytes > self.max_captured_bytes
        {
            if let Some(evicted) = self.captured.pop_back() {
                self.captured_bytes = self
                    .captured_bytes
                    .saturating_sub(evicted.estimated_bytes());
                self.saved_capture_ids.remove(&evicted.id);
            } else {
                break;
            }
        }
    }

    fn clear_captured(&mut self, cx: &mut Context<Self>) {
        self.captured.clear();
        self.captured_bytes = 0;
        self.saved_capture_ids.clear();
        self.proxy_dropped_events = 0;
        cx.notify();
    }

    fn open_captured_by_id(&self, id: Ulid, cx: &mut Context<Self>) {
        if let Some(draft) = self
            .captured
            .iter()
            .find(|ex| ex.id == id)
            .and_then(|ex| ex.draft.clone())
        {
            cx.emit(MockProxySheetEvent::OpenCapturedDraft(draft));
        }
    }

    fn save_captured_by_id(&self, id: Ulid, cx: &mut Context<Self>) {
        if self.saved_capture_ids.contains(&id) {
            return;
        }
        if let Some(ex) = self.captured.iter().find(|ex| ex.id == id)
            && let Some(draft) = ex.draft.clone()
        {
            let name = captured_request_name(&ex.method, &ex.url);
            cx.emit(MockProxySheetEvent::SaveCapturedDraft { id, name, draft });
        }
    }

    /// Stops workspace-bound servers before switching away from the current workspace.
    pub fn stop_for_workspace_switch(&mut self, cx: &mut Context<Self>) {
        self.stop_mock(cx);
        self.stop_proxy(cx);
    }

    /// Marks a captured exchange as saved only after `Workspace` actually accepts the save.
    pub fn mark_captured_saved(&mut self, id: Ulid, cx: &mut Context<Self>) {
        if self.captured.iter().any(|ex| ex.id == id) && self.saved_capture_ids.insert(id) {
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn is_captured_saved(&self, id: Ulid) -> bool {
        self.saved_capture_ids.contains(&id)
    }

    #[cfg(test)]
    pub fn captured_len(&self) -> usize {
        self.captured.len()
    }

    #[cfg(test)]
    pub fn captured_bytes(&self) -> usize {
        self.captured_bytes
    }

    #[cfg(test)]
    pub fn saved_capture_ids_len(&self) -> usize {
        self.saved_capture_ids.len()
    }

    #[cfg(test)]
    pub fn set_max_captured_bytes_for_test(&mut self, limit: usize) {
        self.max_captured_bytes = limit;
    }

    #[cfg(test)]
    pub fn push_captured_for_test(&mut self, exchange: CapturedExchange, cx: &mut Context<Self>) {
        self.push_captured(exchange);
        cx.notify();
    }

    #[cfg(test)]
    pub fn clear_captured_for_test(&mut self, cx: &mut Context<Self>) {
        self.clear_captured(cx);
    }

    /// Clears captured exchanges, mock hit logs, and saved markers after reloading a new workspace.
    pub fn reset_for_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_mock(cx);
        self.stop_proxy(cx);
        self.mock_hits.clear();
        self.mock_dropped_events = 0;
        self.mock_dropped_counter = None;
        self.mock_error = None;
        self.captured.clear();
        self.captured_bytes = 0;
        self.proxy_dropped_events = 0;
        self.proxy_dropped_counter = None;
        self.saved_capture_ids.clear();
        self.proxy_error = None;
        self.selected_folder = None;
        self.refresh_folders(window, cx);
        cx.notify();
    }

    fn copy_mock_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.mock_url.clone() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        self.mock_copied = true;
        self.mock_copy_gen = self.mock_copy_gen.wrapping_add(1);
        let generation = self.mock_copy_gen;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPY_FEEDBACK_DURATION).await;
            let _ = this.update(cx, |s, cx| {
                if s.mock_copy_gen == generation && s.mock_copied {
                    s.mock_copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn copy_proxy_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.proxy_url.clone() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        self.proxy_copied = true;
        self.proxy_copy_gen = self.proxy_copy_gen.wrapping_add(1);
        let generation = self.proxy_copy_gen;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPY_FEEDBACK_DURATION).await;
            let _ = this.update(cx, |s, cx| {
                if s.proxy_copy_gen == generation && s.proxy_copied {
                    s.proxy_copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_mock_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.mock_handle.is_some();
        let busy = self.mock_starting || self.mock_stopping;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().group_box;
        let mono = cx.theme().mono_font_family.clone();
        let radius = cx.theme().radius;

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("collab_tools_ui.mock.server_desc")),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .gap_2()
                    .items_end()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .child(tr!("collab_tools_ui.mock.folder_label")),
                            )
                            .child(
                                Select::new(&self.folder_select)
                                    .small()
                                    .disabled(running || busy)
                                    .accessibility_label(tr!("collab_tools_ui.mock.folder_label")),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(108.))
                            .flex_none()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .child(tr!("collab_tools_ui.mock.port_label")),
                            )
                            .child(
                                Input::new(&self.mock_port_input)
                                    .small()
                                    .disabled(running || busy)
                                    .aria_label(tr!("collab_tools_ui.mock.port_label")),
                            ),
                    )
                    .child(if running {
                        Button::new("mock-server-stop")
                            .danger()
                            .small()
                            .icon(Icon::new(IconName::Square).size_3p5())
                            .label(tr!("collab_tools_ui.mock.stop"))
                            .accessibility_label(tr!("collab_tools_ui.mock.stop"))
                            .on_click(cx.listener(|this, _, _, cx| this.stop_mock(cx)))
                    } else {
                        Button::new("mock-server-start")
                            .primary()
                            .small()
                            .disabled(busy)
                            .icon(Icon::new(IconName::Play).size_3p5())
                            .label(tr!("collab_tools_ui.mock.start"))
                            .accessibility_label(tr!("collab_tools_ui.mock.start"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(MockProxySheetEvent::StartMock);
                            }))
                    }),
            )
            .when_some(self.mock_error.clone(), |col, err| {
                col.child(Alert::error("mock-server-error", err).xsmall())
            })
            .when_some(self.mock_url.clone(), |col, url| {
                col.child(
                    v_flex()
                        .flex_none()
                        .w_full()
                        .p_3()
                        .gap_2()
                        .rounded(radius)
                        .border_1()
                        .border_color(cx.theme().success.opacity(0.45))
                        .bg(crate::ui::tint_bg(
                            cx.theme().success,
                            0.08,
                            cx.theme().background,
                            cx,
                        ))
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .size_2()
                                                .rounded_full_style(cx)
                                                .bg(cx.theme().success),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(tr!(
                                                    "collab_tools_ui.mock.running_routes",
                                                    count = self.mock_route_count
                                                )),
                                        ),
                                )
                                .child(
                                    Button::new("mock-copy-url")
                                        .outline()
                                        .xsmall()
                                        .icon(
                                            Icon::new(if self.mock_copied {
                                                IconName::Check
                                            } else {
                                                IconName::Copy
                                            })
                                            .size_3(),
                                        )
                                        .label(if self.mock_copied {
                                            tr!("mcp_server.copied")
                                        } else {
                                            tr!("common.copy")
                                        })
                                        .accessibility_label(tr!("collab_tools_ui.mock.copy_url"))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.copy_mock_url(cx)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(cx.theme().foreground)
                                .child(url),
                        ),
                )
            })
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child(tr!(
                                        "collab_tools_ui.mock.hit_log_title",
                                        count = self.mock_hits.len()
                                    )),
                            )
                            .when(self.mock_dropped_events > 0, |row| {
                                row.child(Tag::warning().xsmall().child(tr!(
                                    "collab_tools_ui.mock.dropped_events",
                                    count = self.mock_dropped_events
                                )))
                            }),
                    )
                    .when(!self.mock_hits.is_empty(), |row| {
                        row.child(
                            Button::new("mock-clear-hits")
                                .ghost()
                                .xsmall()
                                .label(tr!("collab_tools_ui.mock.clear"))
                                .accessibility_label(tr!("collab_tools_ui.mock.clear"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mock_hits.clear();
                                    this.mock_dropped_events = 0;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(if self.mock_hits.is_empty() {
                div()
                    .flex_none()
                    .w_full()
                    .p_4()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("collab_tools_ui.mock.hit_log_empty"))
                    .into_any_element()
            } else {
                uniform_list(
                    "mock-hit-log",
                    self.mock_hits.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        let muted = cx.theme().muted_foreground;
                        let border = cx.theme().border;
                        let card_bg = cx.theme().group_box;
                        let mono = cx.theme().mono_font_family.clone();
                        let radius = cx.theme().radius;
                        let now = now_ms();
                        range
                            .filter_map(|ix| {
                                let hit = this.mock_hits.get(ix)?;
                                let badge_fg = Method::parse(&hit.method)
                                    .map(|m| badge_color(RequestBadge::Method(m), cx))
                                    .unwrap_or(muted);
                                let s_color = status_color(hit.status, cx);
                                let (time_label, _) = format_history_time(hit.timestamp_ms, now);
                                let matched_label: SharedString = hit
                                    .matched_request_name
                                    .clone()
                                    .map(SharedString::from)
                                    .unwrap_or_else(|| tr!("collab_tools_ui.mock.unmatched"));
                                Some(
                                    div().w_full().pb_1().child(
                                        v_flex()
                                            .id(("mock-hit", ix))
                                            .w_full()
                                            .px_2p5()
                                            .py_1p5()
                                            .gap_0p5()
                                            .rounded(radius)
                                            .border_1()
                                            .border_color(border)
                                            .bg(card_bg)
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .w_11()
                                                            .flex_none()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(badge_fg)
                                                            .child(hit.method.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_xs()
                                                            .font_family(mono.clone())
                                                            .truncate()
                                                            .child(hit.path.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_none()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(s_color)
                                                            .child(hit.status.to_string()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_none()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .child(format_duration(
                                                                Duration::from_millis(
                                                                    hit.duration_ms,
                                                                ),
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .justify_between()
                                                    .gap_2()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .child(matched_label),
                                                    )
                                                    .child(div().flex_none().child(time_label)),
                                            ),
                                    ),
                                )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .min_h(px(200.))
                .w_full()
                .track_scroll(&self.mock_list_scroll)
                .into_any_element()
            })
    }

    fn render_proxy_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.proxy_handle.is_some();
        let busy = self.proxy_starting || self.proxy_stopping;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().group_box;
        let mono = cx.theme().mono_font_family.clone();
        let radius = cx.theme().radius;

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("collab_tools_ui.proxy.desc")),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .gap_2()
                    .items_end()
                    .child(
                        v_flex()
                            .w(px(120.))
                            .flex_none()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .child(tr!("collab_tools_ui.mock.port_label")),
                            )
                            .child(
                                Input::new(&self.proxy_port_input)
                                    .small()
                                    .disabled(running || busy)
                                    .aria_label(tr!("collab_tools_ui.mock.port_label")),
                            ),
                    )
                    .child(if running {
                        Button::new("capture-proxy-stop")
                            .danger()
                            .small()
                            .icon(Icon::new(IconName::Square).size_3p5())
                            .label(tr!("collab_tools_ui.mock.stop"))
                            .accessibility_label(tr!("collab_tools_ui.mock.stop"))
                            .on_click(cx.listener(|this, _, _, cx| this.stop_proxy(cx)))
                    } else {
                        Button::new("capture-proxy-start")
                            .primary()
                            .small()
                            .disabled(busy)
                            .icon(Icon::new(IconName::Play).size_3p5())
                            .label(tr!("collab_tools_ui.mock.start"))
                            .accessibility_label(tr!("collab_tools_ui.mock.start"))
                            .on_click(cx.listener(|this, _, _, cx| this.start_proxy(cx)))
                    }),
            )
            .when_some(self.proxy_error.clone(), |col, err| {
                col.child(Alert::error("capture-proxy-error", err).xsmall())
            })
            .when_some(self.proxy_url.clone(), |col, url| {
                let env_cmd = format!("HTTP_PROXY={url} HTTPS_PROXY={url}");
                col.child(
                    v_flex()
                        .flex_none()
                        .w_full()
                        .p_3()
                        .gap_1p5()
                        .rounded(radius)
                        .border_1()
                        .border_color(cx.theme().success.opacity(0.45))
                        .bg(crate::ui::tint_bg(
                            cx.theme().success,
                            0.08,
                            cx.theme().background,
                            cx,
                        ))
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .size_2()
                                                .rounded_full_style(cx)
                                                .bg(cx.theme().success),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(tr!("collab_tools_ui.proxy.listening")),
                                        ),
                                )
                                .child(
                                    Button::new("proxy-copy-url")
                                        .outline()
                                        .xsmall()
                                        .icon(
                                            Icon::new(if self.proxy_copied {
                                                IconName::Check
                                            } else {
                                                IconName::Copy
                                            })
                                            .size_3(),
                                        )
                                        .label(if self.proxy_copied {
                                            tr!("mcp_server.copied")
                                        } else {
                                            tr!("common.copy")
                                        })
                                        .accessibility_label(tr!("collab_tools_ui.proxy.copy_url"))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.copy_proxy_url(cx)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(cx.theme().foreground)
                                .child(env_cmd),
                        ),
                )
            })
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child(tr!(
                                        "collab_tools_ui.proxy.captured_title",
                                        count = self.captured.len()
                                    )),
                            )
                            .when(self.proxy_dropped_events > 0, |row| {
                                row.child(Tag::warning().xsmall().child(tr!(
                                    "collab_tools_ui.proxy.dropped_events",
                                    count = self.proxy_dropped_events
                                )))
                            }),
                    )
                    .when(!self.captured.is_empty(), |row| {
                        row.child(
                            Button::new("proxy-clear-captured")
                                .ghost()
                                .xsmall()
                                .label(tr!("collab_tools_ui.mock.clear"))
                                .accessibility_label(tr!("collab_tools_ui.mock.clear"))
                                .on_click(cx.listener(|this, _, _, cx| this.clear_captured(cx))),
                        )
                    }),
            )
            .child(if self.captured.is_empty() {
                div()
                    .flex_none()
                    .w_full()
                    .p_4()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("collab_tools_ui.proxy.empty"))
                    .into_any_element()
            } else {
                uniform_list(
                    "capture-proxy-list",
                    self.captured.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        let muted = cx.theme().muted_foreground;
                        let border = cx.theme().border;
                        let card_bg = cx.theme().group_box;
                        let mono = cx.theme().mono_font_family.clone();
                        let radius = cx.theme().radius;
                        let now = now_ms();
                        range
                            .filter_map(|ix| {
                                let ex = this.captured.get(ix)?;
                                let ex_id = ex.id;
                                let badge_fg = Method::parse(&ex.method)
                                    .map(|m| badge_color(RequestBadge::Method(m), cx))
                                    .unwrap_or(muted);
                                let s_color = status_color(ex.status, cx);
                                let (time_label, _) = format_history_time(ex.timestamp_ms, now);
                                let display_url =
                                    getcat_core::crypto::leak_guard::redact_sensitive_url_query(
                                        &ex.url,
                                    );
                                let has_draft = ex.draft.is_some();
                                let body_omitted = ex.draft_body_omitted;
                                let already_saved = this.saved_capture_ids.contains(&ex_id);

                                Some(
                                    div().w_full().pb_1p5().child(
                                        v_flex()
                                            .id(("captured-exchange", ix))
                                            .w_full()
                                            .p_2p5()
                                            .gap_1p5()
                                            .rounded(radius)
                                            .border_1()
                                            .border_color(border)
                                            .bg(card_bg)
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .flex_none()
                                                            .min_w(px(44.))
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(badge_fg)
                                                            .child(ex.method.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_xs()
                                                            .font_family(mono.clone())
                                                            .truncate()
                                                            .child(display_url),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_none()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(s_color)
                                                            .child(ex.status.to_string()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_none()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .child(format_duration(
                                                                Duration::from_millis(
                                                                    ex.duration_ms,
                                                                ),
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        h_flex()
                                                            .gap_1p5()
                                                            .items_center()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(muted)
                                                                    .child(time_label),
                                                            )
                                                            .when(ex.is_connect_tunnel, |row| {
                                                                row.child(
                                                                    Tag::secondary()
                                                                        .xsmall()
                                                                        .child(tr!(
                                                                            "collab_tools_ui.proxy.tunnel_badge"
                                                                        )),
                                                                )
                                                            })
                                                            .when(body_omitted, |row| {
                                                                row.child(
                                                                    Tag::warning()
                                                                        .xsmall()
                                                                        .child(tr!(
                                                                            "collab_tools_ui.proxy.body_omitted_badge"
                                                                        )),
                                                                )
                                                            }),
                                                    )
                                                    .when(has_draft, |row| {
                                                        row.child(
                                                            h_flex()
                                                                .gap_1p5()
                                                                .items_center()
                                                                .child(
                                                                    Button::new((
                                                                        "proxy-open-tab",
                                                                        ix,
                                                                    ))
                                                                    .outline()
                                                                    .xsmall()
                                                                    .label(tr!(
                                                                        "collab_tools_ui.proxy.open_in_tab"
                                                                    ))
                                                                    .accessibility_label(tr!(
                                                                        "collab_tools_ui.proxy.open_in_tab"
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            this.open_captured_by_id(
                                                                                ex_id, cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    Button::new((
                                                                        "proxy-save-col",
                                                                        ix,
                                                                    ))
                                                                    .outline()
                                                                    .xsmall()
                                                                    .disabled(already_saved)
                                                                    .when(already_saved, |b| {
                                                                        b.icon(
                                                                            Icon::new(
                                                                                IconName::Check,
                                                                            )
                                                                            .size_3(),
                                                                        )
                                                                    })
                                                                    .label(if already_saved {
                                                                        tr!("collab_tools_ui.proxy.saved")
                                                                    } else {
                                                                        tr!(
                                                                            "collab_tools_ui.proxy.save_to_collection"
                                                                        )
                                                                    })
                                                                    .accessibility_label(tr!(
                                                                        "collab_tools_ui.proxy.save_to_collection"
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            this.save_captured_by_id(
                                                                                ex_id, cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                ),
                                                        )
                                                    }),
                                            ),
                                    ),
                                )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .min_h(px(200.))
                .w_full()
                .track_scroll(&self.proxy_list_scroll)
                .into_any_element()
            })
    }
}

fn captured_request_name(method: &str, raw_url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(raw_url) {
        let path = parsed.path();
        if !path.is_empty() && path != "/" {
            return format!("{} {}", method.to_ascii_uppercase(), path);
        }
        if let Some(host) = parsed.host_str() {
            return format!("{} {}", method.to_ascii_uppercase(), host);
        }
    }
    format!("{} {}", method.to_ascii_uppercase(), raw_url)
}

impl Render for MockProxySheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected_ix = match self.tab {
            MockProxyTab::MockServer => 0,
            MockProxyTab::CaptureProxy => 1,
        };
        v_flex()
            .id("mock-proxy-sheet")
            .size_full()
            .min_h_0()
            .gap_3()
            .pb_4()
            .child(
                TabBar::new("mock-proxy-tabs")
                    .underline()
                    .small()
                    .w_full()
                    .selected_index(selected_ix)
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.tab = if *ix == 1 {
                            MockProxyTab::CaptureProxy
                        } else {
                            MockProxyTab::MockServer
                        };
                        cx.notify();
                    }))
                    .child(Tab::new().label(tr!("collab_tools_ui.mock.tab_server")))
                    .child(Tab::new().label(tr!("collab_tools_ui.proxy.tab_capture"))),
            )
            .child(match self.tab {
                MockProxyTab::MockServer => self.render_mock_tab(cx).into_any_element(),
                MockProxyTab::CaptureProxy => self.render_proxy_tab(cx).into_any_element(),
            })
    }
}
