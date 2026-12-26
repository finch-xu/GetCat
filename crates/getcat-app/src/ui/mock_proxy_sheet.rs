//! Right slide-over drawer for Local Mock Server (`getcat_core::mock_server`) and
//! Local HTTP Capture Proxy (`getcat_core::capture_proxy`).
//!
//! Kept as an independent GPUI entity so rendering never re-enters `Workspace`.
//! Workspace supplies the current saved requests when starting the mock server and handles
//! "Open in Tab" / "Save to Collection" events for captured proxy requests.

use std::collections::HashSet;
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
    mock_handle: Option<MockServerHandle>,
    mock_url: Option<String>,
    mock_route_count: usize,
    mock_error: Option<SharedString>,
    mock_hits: Vec<MockHitEvent>,
    mock_copied: bool,
    mock_copy_gen: u64,
    mock_task: Option<Task<()>>,
    // Capture proxy state
    proxy_port_input: Entity<InputState>,
    proxy_starting: bool,
    proxy_handle: Option<CaptureProxyHandle>,
    proxy_url: Option<String>,
    proxy_error: Option<SharedString>,
    captured: Vec<CapturedExchange>,
    saved_capture_ids: HashSet<Ulid>,
    proxy_copied: bool,
    proxy_copy_gen: u64,
    proxy_task: Option<Task<()>>,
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
            mock_handle: None,
            mock_url: None,
            mock_route_count: 0,
            mock_error: None,
            mock_hits: Vec::new(),
            mock_copied: false,
            mock_copy_gen: 0,
            mock_task: None,
            proxy_port_input,
            proxy_starting: false,
            proxy_handle: None,
            proxy_url: None,
            proxy_error: None,
            captured: Vec::new(),
            saved_capture_ids: HashSet::new(),
            proxy_copied: false,
            proxy_copy_gen: 0,
            proxy_task: None,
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
        if self.mock_starting || self.mock_handle.is_some() {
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
                    let ok = this.update(cx, |s, cx| {
                        s.mock_starting = false;
                        s.mock_url = Some(url);
                        s.mock_route_count = route_count;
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
                while let Ok(ev) = rx.try_recv() {
                    batch.push(ev);
                }
                let alive = this.update(cx, |s, cx| {
                    for ev in batch {
                        s.mock_hits.insert(0, ev);
                    }
                    if s.mock_hits.len() > MAX_LOG_ENTRIES {
                        s.mock_hits.truncate(MAX_LOG_ENTRIES);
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
        if let Some(mut handle) = self.mock_handle.take() {
            handle.trigger_shutdown();
        }
        self.mock_url = None;
        self.mock_route_count = 0;
        self.mock_copied = false;
        cx.notify();
    }

    pub fn start_proxy(&mut self, cx: &mut Context<Self>) {
        if self.proxy_starting || self.proxy_handle.is_some() {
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
                    let ok = this.update(cx, |s, cx| {
                        s.proxy_starting = false;
                        s.proxy_url = Some(url);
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
                while let Ok(ev) = rx.try_recv() {
                    batch.push(ev);
                }
                let alive = this.update(cx, |s, cx| {
                    for ev in batch {
                        s.captured.insert(0, ev);
                    }
                    if s.captured.len() > MAX_LOG_ENTRIES {
                        s.captured.truncate(MAX_LOG_ENTRIES);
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
        if let Some(mut handle) = self.proxy_handle.take() {
            handle.trigger_shutdown();
        }
        self.proxy_url = None;
        self.proxy_copied = false;
        cx.notify();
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
    pub fn push_captured_for_test(&mut self, exchange: CapturedExchange, cx: &mut Context<Self>) {
        self.captured.insert(0, exchange);
        cx.notify();
    }

    /// Clears captured exchanges, mock hit logs, and saved markers after reloading a new workspace.
    pub fn reset_for_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_mock(cx);
        self.stop_proxy(cx);
        self.mock_hits.clear();
        self.mock_error = None;
        self.captured.clear();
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
        let starting = self.mock_starting;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().group_box;
        let mono = cx.theme().mono_font_family.clone();
        let radius = cx.theme().radius;
        let now = now_ms();

        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("collab_tools_ui.mock.server_desc")),
            )
            .child(
                h_flex()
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
                                    .disabled(running || starting)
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
                                    .disabled(running || starting)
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
                            .disabled(starting)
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
                    .w_full()
                    .items_center()
                    .justify_between()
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
                    .when(!self.mock_hits.is_empty(), |row| {
                        row.child(
                            Button::new("mock-clear-hits")
                                .ghost()
                                .xsmall()
                                .label(tr!("collab_tools_ui.mock.clear"))
                                .accessibility_label(tr!("collab_tools_ui.mock.clear"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mock_hits.clear();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(if self.mock_hits.is_empty() {
                div()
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
                v_flex()
                    .id("mock-hit-log")
                    .role(Role::List)
                    .aria_label(tr!("collab_tools_ui.mock.hit_log_aria"))
                    .w_full()
                    .gap_1()
                    .children(self.mock_hits.iter().enumerate().map(|(ix, hit)| {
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
                                    .child(div().flex_none().text_xs().text_color(muted).child(
                                        format_duration(Duration::from_millis(hit.duration_ms)),
                                    )),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .justify_between()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(div().min_w_0().truncate().child(matched_label))
                                    .child(div().flex_none().child(time_label)),
                            )
                    }))
                    .into_any_element()
            })
    }

    fn render_proxy_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.proxy_handle.is_some();
        let starting = self.proxy_starting;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().group_box;
        let mono = cx.theme().mono_font_family.clone();
        let radius = cx.theme().radius;
        let now = now_ms();

        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("collab_tools_ui.proxy.desc")),
            )
            .child(
                h_flex()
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
                                    .disabled(running || starting)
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
                            .disabled(starting)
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
                    .w_full()
                    .items_center()
                    .justify_between()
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
                    .when(!self.captured.is_empty(), |row| {
                        row.child(
                            Button::new("proxy-clear-captured")
                                .ghost()
                                .xsmall()
                                .label(tr!("collab_tools_ui.mock.clear"))
                                .accessibility_label(tr!("collab_tools_ui.mock.clear"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.captured.clear();
                                    this.saved_capture_ids.clear();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(if self.captured.is_empty() {
                div()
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
                v_flex()
                    .id("capture-proxy-list")
                    .role(Role::List)
                    .aria_label(tr!("collab_tools_ui.proxy.list_aria"))
                    .w_full()
                    .gap_1p5()
                    .children(self.captured.iter().enumerate().map(|(ix, ex)| {
                        let ex_id = ex.id;
                        let badge_fg = Method::parse(&ex.method)
                            .map(|m| badge_color(RequestBadge::Method(m), cx))
                            .unwrap_or(muted);
                        let s_color = status_color(ex.status, cx);
                        let (time_label, _) = format_history_time(ex.timestamp_ms, now);
                        let draft_open = ex.draft.clone();
                        let draft_save = ex.draft.clone();
                        let display_url =
                            getcat_core::crypto::leak_guard::redact_sensitive_url_query(&ex.url);
                        let save_name = captured_request_name(&ex.method, &ex.url);
                        let already_saved = self.saved_capture_ids.contains(&ex_id);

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
                                            .child(format_duration(Duration::from_millis(
                                                ex.duration_ms,
                                            ))),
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
                                            .child(div().text_xs().text_color(muted).child(time_label))
                                            .when(ex.is_connect_tunnel, |row| {
                                                row.child(Tag::secondary().xsmall().child(
                                                    tr!("collab_tools_ui.proxy.tunnel_badge"),
                                                ))
                                            }),
                                    )
                                    .when_some(draft_open, |row, draft_for_tab| {
                                        let draft_for_save = draft_save;
                                        let save_name = save_name.clone();
                                        row.child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .child(
                                                    Button::new(("proxy-open-tab", ix))
                                                        .outline()
                                                        .xsmall()
                                                        .label(tr!(
                                                            "collab_tools_ui.proxy.open_in_tab"
                                                        ))
                                                        .accessibility_label(tr!(
                                                            "collab_tools_ui.proxy.open_in_tab"
                                                        ))
                                                        .on_click(cx.listener(move |_, _, _, cx| {
                                                            cx.emit(
                                                                MockProxySheetEvent::OpenCapturedDraft(
                                                                    draft_for_tab.clone(),
                                                                ),
                                                            );
                                                        })),
                                                )
                                                .when_some(draft_for_save, |r, d| {
                                                    r.child(
                                                        Button::new(("proxy-save-col", ix))
                                                            .outline()
                                                            .xsmall()
                                                            .disabled(already_saved)
                                                            .when(already_saved, |b| {
                                                                b.icon(
                                                                    Icon::new(IconName::Check)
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
                                                                move |_this, _, _, cx| {
                                                                    cx.emit(
                                                                        MockProxySheetEvent::SaveCapturedDraft {
                                                                            id: ex_id,
                                                                            name: save_name.clone(),
                                                                            draft: d.clone(),
                                                                        },
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                }),
                                        )
                                    }),
                            )
                    }))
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
            .w_full()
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
