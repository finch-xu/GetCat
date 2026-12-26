//! 「运行集合」抽屉：选文件夹、调整请求顺序与勾选、设置选项、运行 / 停止、看结果、导出报告。
//!
//! 与其他抽屉同一条约束：`Sheet` builder 里只 `.child(entity.clone())`，不碰 `Workspace`。
//! 需要已保存请求列表的动作（选文件夹、开始运行）以事件交给 `Workspace` 处理——它持有最新的列表。

use std::path::PathBuf;
use std::time::Duration;

use getcat_core::model::Ulid;
use getcat_core::runner::{loadtest, report};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, IndexPath, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::collections::{self, CollectionsHandle};
use crate::state::folder_tree;
use crate::state::runner::{
    LoadStopMode, MAX_DELAY_MS, MAX_ITERATIONS, MAX_LOAD_CONCURRENCY, MAX_LOAD_DURATION_SECS,
    MAX_LOAD_TOTAL_REQUESTS, RunFinished, RunPhase, RunnerMode, RunnerState,
};
use crate::ui::{badge_color, format_bytes, format_duration, status_color};

pub const RUNNER_SHEET_WIDTH: f32 = 620.;
/// 结果列表一次最多画这么多行；再多的看导出报告。
pub const RESULTS_RENDER_LIMIT: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportFormat {
    Html,
    Json,
    Junit,
}

/// 交给 `Workspace` 处理的动作。
#[derive(Debug, Clone)]
pub enum RunnerSheetEvent {
    SelectFolder(Ulid),
    Start,
}

pub struct RunnerSheet {
    pub state: Entity<RunnerState>,
    folder_select: Entity<SelectState<Vec<SharedString>>>,
    folders: Vec<(Ulid, String)>,
    iterations: Entity<InputState>,
    delay: Entity<InputState>,
    load_concurrency: Entity<InputState>,
    load_duration: Entity<InputState>,
    load_total_requests: Entity<InputState>,
    /// 导出结果（成功路径或错误），显示在导出按钮旁。
    notice: Option<Result<PathBuf, String>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunnerSheetEvent> for RunnerSheet {}

impl RunnerSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|_| RunnerState::default());
        let folder_select = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let iterations = cx.new(|cx| InputState::new(window, cx).default_value("1"));
        let delay = cx.new(|cx| InputState::new(window, cx).default_value("0"));
        let load_concurrency = cx.new(|cx| InputState::new(window, cx).default_value("10"));
        let load_duration = cx.new(|cx| InputState::new(window, cx).default_value("10"));
        let load_total_requests = cx.new(|cx| InputState::new(window, cx).default_value("100"));
        let subs = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.subscribe(&state, |this, _, _: &RunFinished, cx| {
                this.notice = None;
                cx.notify();
            }),
            cx.subscribe_in(
                &folder_select,
                window,
                |this, sel, _: &SelectEvent<Vec<SharedString>>, _, cx| {
                    let ix = sel.read(cx).selected_index(cx).map(|p| p.row);
                    if let Some((id, _)) = ix.and_then(|ix| this.folders.get(ix)) {
                        cx.emit(RunnerSheetEvent::SelectFolder(*id));
                    }
                },
            ),
            cx.subscribe_in(
                &iterations,
                window,
                |this, input, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let n = parse_clamped(&input.read(cx).value(), 1, MAX_ITERATIONS as u64);
                        this.state.update(cx, |s, _| s.iterations = n as u32);
                    }
                },
            ),
            cx.subscribe_in(&delay, window, |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let ms = parse_clamped(&input.read(cx).value(), 0, MAX_DELAY_MS);
                    this.state.update(cx, |s, _| s.delay_ms = ms);
                }
            }),
            cx.subscribe_in(
                &load_concurrency,
                window,
                |this, input, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let n =
                            parse_clamped(&input.read(cx).value(), 1, MAX_LOAD_CONCURRENCY as u64);
                        this.state.update(cx, |s, _| s.load_concurrency = n as u32);
                    }
                },
            ),
            cx.subscribe_in(
                &load_duration,
                window,
                |this, input, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let secs =
                            parse_clamped(&input.read(cx).value(), 1, MAX_LOAD_DURATION_SECS);
                        this.state.update(cx, |s, _| s.load_duration_secs = secs);
                    }
                },
            ),
            cx.subscribe_in(
                &load_total_requests,
                window,
                |this, input, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let n = parse_clamped(&input.read(cx).value(), 1, MAX_LOAD_TOTAL_REQUESTS);
                        this.state.update(cx, |s, _| s.load_total_requests = n);
                    }
                },
            ),
            cx.observe_global_in::<CollectionsHandle>(window, |this, window, cx| {
                this.refresh_folders(window, cx);
            }),
        ];
        let mut sheet = Self {
            state,
            folder_select,
            folders: Vec::new(),
            iterations,
            delay,
            load_concurrency,
            load_duration,
            load_total_requests,
            notice: None,
            _subscriptions: subs,
        };
        sheet.refresh_folders(window, cx);
        sheet
    }

    /// Clears previous-workspace runner state and re-syncs the folder picker after a workspace switch.
    pub fn reset_for_workspace(
        &mut self,
        saved: &[getcat_core::model::SavedRequest],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = None;
        self.state
            .update(cx, |s, cx| s.reset_for_workspace(saved, cx));
        self.refresh_folders(window, cx);
        cx.notify();
    }

    /// 下拉跟上文件夹树（新建 / 改名 / 删除），选中项跟随运行器当前文件夹。
    pub fn refresh_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.folders = folder_tree::folder_options(collections::collections(cx));
        let items: Vec<SharedString> = self
            .folders
            .iter()
            .map(|(_, label)| SharedString::from(label.clone()))
            .collect();
        let current = self.state.read(cx).folder;
        let selected = self
            .folders
            .iter()
            .position(|(id, _)| Some(*id) == current)
            .map(IndexPath::new);
        self.folder_select.update(cx, |s, cx| {
            s.set_items(items, window, cx);
            s.set_selected_index(selected, window, cx);
        });
        cx.notify();
    }

    fn choose_data_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("common.choose")),
        });
        let state = self.state.clone();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            state.update(cx, |s, cx| s.load_data_file(&path, cx));
        })
        .detach();
    }

    pub fn report_text(&self, format: ReportFormat, cx: &App) -> Option<String> {
        let state = self.state.read(cx);
        let suite = state
            .folder
            .map(|id| collections::collections(cx).path_label(id))
            .unwrap_or_else(|| "GetCat".into());
        match state.mode {
            RunnerMode::Functional => {
                let summary = state.summary.as_ref()?;
                Some(match format {
                    ReportFormat::Html => report::to_html(summary, &suite),
                    ReportFormat::Json => report::to_json(summary),
                    ReportFormat::Junit => report::to_junit(summary, &suite),
                })
            }
            RunnerMode::LoadTest => {
                let summary = state.load_summary.as_ref()?;
                Some(match format {
                    ReportFormat::Html => loadtest::to_html(summary, &suite),
                    ReportFormat::Json => loadtest::to_json(summary),
                    ReportFormat::Junit => loadtest::to_junit(summary, &suite),
                })
            }
        }
    }

    fn export(&mut self, format: ReportFormat, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.report_text(format, cx) else {
            return;
        };
        let is_load = self.state.read(cx).mode == RunnerMode::LoadTest;
        let name = match (format, is_load) {
            (ReportFormat::Html, false) => "getcat-report.html",
            (ReportFormat::Html, true) => "getcat-loadtest-report.html",
            (ReportFormat::Json, false) => "getcat-report.json",
            (ReportFormat::Json, true) => "getcat-loadtest-report.json",
            (ReportFormat::Junit, false) => "getcat-report.xml",
            (ReportFormat::Junit, true) => "getcat-loadtest-report.xml",
        };
        let dir = dirs_home();
        let rx = cx.prompt_for_new_path(&dir, Some(name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(dest))) = rx.await else {
                return;
            };
            let result = cx
                .background_spawn({
                    let dest = dest.clone();
                    async move {
                        getcat_core::store::write_atomic_user(&dest, text.as_bytes())
                            .map_err(|e| e.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.notice = Some(result.map(|()| dest));
                cx.notify();
            });
        })
        .detach();
    }

    fn render_rows(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let running = state.is_running();
        let muted = cx.theme().muted_foreground;
        let count = state.rows.len();
        let mut list = v_flex()
            .id("runner-rows")
            .role(Role::List)
            .aria_label(tr!("runner.requests_aria"))
            .gap_0p5();
        for (ix, row) in state.rows.iter().enumerate() {
            let name = row.item.name.clone();
            let folder_label = row
                .item
                .folder
                .filter(|f| Some(*f) != state.folder)
                .map(|f| collections::collections(cx).path_label(f));
            list = list.child(
                h_flex()
                    .id(("runner-row", ix))
                    .gap_2()
                    .items_center()
                    .child(
                        Checkbox::new(("runner-include", ix))
                            .checked(row.enabled)
                            .accessibility_label(tr!("runner.include", name = name.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.toggle_row(ix, cx))
                            })),
                    )
                    .child(
                        div()
                            .w_12()
                            .flex_none()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(badge_color(row.item.draft.badge(), cx))
                            .child(row.item.draft.badge().label()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().truncate().child(name.clone()))
                            .when_some(folder_label, |el, label| {
                                el.child(div().text_xs().text_color(muted).truncate().child(label))
                            }),
                    )
                    .child(
                        Button::new(("runner-up", ix))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::ArrowUp))
                            .disabled(running || ix == 0)
                            .accessibility_label(tr!("runner.move_up", name = name.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.move_row(ix, true, cx))
                            })),
                    )
                    .child(
                        Button::new(("runner-down", ix))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::ArrowDown))
                            .disabled(running || ix + 1 == count)
                            .accessibility_label(tr!("runner.move_down", name = name))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.move_row(ix, false, cx))
                            })),
                    ),
            );
        }
        let skipped = state.skipped_non_http;
        list.when(skipped > 0, |l| {
            l.child(
                div()
                    .pt_1()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("runner.skipped_non_http", count = skipped.to_string())),
            )
        })
    }

    fn render_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let running = state.is_running();
        let muted = cx.theme().muted_foreground;
        let has_data = state.data.is_some();
        let field = |label: SharedString, input: &Entity<InputState>, disabled: bool| {
            v_flex()
                .flex_1()
                .gap_1()
                .child(div().text_xs().child(label.clone()))
                .child(
                    Input::new(input)
                        .small()
                        .disabled(disabled)
                        .aria_label(label),
                )
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(field(
                        tr!("runner.iterations"),
                        &self.iterations,
                        running || has_data,
                    ))
                    .child(field(tr!("runner.delay"), &self.delay, running)),
            )
            .child(
                Checkbox::new("runner-stop-on-failure")
                    .checked(state.stop_on_failure)
                    .label(tr!("runner.stop_on_failure"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        let checked = *checked;
                        this.state.update(cx, |s, cx| {
                            s.stop_on_failure = checked;
                            cx.notify();
                        })
                    })),
            )
            .child(
                v_flex()
                    .child(
                        Checkbox::new("runner-keep-variables")
                            .checked(state.keep_variables)
                            .label(tr!("runner.keep_variables"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                let checked = *checked;
                                this.state.update(cx, |s, cx| {
                                    s.keep_variables = checked;
                                    cx.notify();
                                })
                            })),
                    )
                    .child(
                        div()
                            .pl_6()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("runner.keep_variables_hint")),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_xs().child(tr!("runner.data")))
                    .child(
                        Button::new("runner-choose-data")
                            .outline()
                            .xsmall()
                            .label(tr!("runner.choose_data"))
                            .accessibility_label(tr!("runner.choose_data"))
                            .loading(state.data_loading)
                            .disabled(running)
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.choose_data_file(window, cx)
                                }),
                            ),
                    )
                    .when_some(state.data.as_ref(), |el, data| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .truncate()
                                .child(tr!(
                                    "runner.data_rows",
                                    name = data.name(),
                                    rows = data.rows.len().to_string()
                                )),
                        )
                        .child(
                            Button::new("runner-clear-data")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Close))
                                .disabled(running)
                                .accessibility_label(tr!("runner.clear_data"))
                                .tooltip(tr!("runner.clear_data"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| s.clear_data(cx))
                                })),
                        )
                    }),
            )
            .when_some(state.data_error.clone(), |el, error| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(tr!("runner.data_error", error = error)),
                )
            })
    }

    fn render_load_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let running = state.is_running();
        let stop_mode = state.load_stop_mode;
        let muted = cx.theme().muted_foreground;
        let field = |label: SharedString, input: &Entity<InputState>, disabled: bool| {
            v_flex()
                .flex_1()
                .gap_1()
                .child(div().text_xs().child(label.clone()))
                .child(
                    Input::new(input)
                        .small()
                        .disabled(disabled)
                        .aria_label(label),
                )
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("collab_tools_ui.runner.stop_by")),
                    )
                    .child(
                        Button::new("runner-load-by-duration")
                            .xsmall()
                            .disabled(running)
                            .when(stop_mode == LoadStopMode::Duration, |b| b.primary())
                            .when(stop_mode != LoadStopMode::Duration, |b| b.outline())
                            .label(tr!("collab_tools_ui.runner.duration_secs"))
                            .accessibility_label(tr!("collab_tools_ui.runner.duration_secs"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.set_load_stop_mode(LoadStopMode::Duration, cx)
                                });
                            })),
                    )
                    .child(
                        Button::new("runner-load-by-requests")
                            .xsmall()
                            .disabled(running)
                            .when(stop_mode == LoadStopMode::TotalRequests, |b| b.primary())
                            .when(stop_mode != LoadStopMode::TotalRequests, |b| b.outline())
                            .label(tr!("collab_tools_ui.runner.total_requests"))
                            .accessibility_label(tr!("collab_tools_ui.runner.total_requests"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.set_load_stop_mode(LoadStopMode::TotalRequests, cx)
                                });
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(field(
                        tr!("collab_tools_ui.runner.concurrency"),
                        &self.load_concurrency,
                        running,
                    ))
                    .child(match stop_mode {
                        LoadStopMode::Duration => field(
                            tr!("collab_tools_ui.runner.duration_secs"),
                            &self.load_duration,
                            running,
                        ),
                        LoadStopMode::TotalRequests => field(
                            tr!("collab_tools_ui.runner.total_requests"),
                            &self.load_total_requests,
                            running,
                        ),
                    }),
            )
    }

    fn render_load_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let Some(summary) = &state.load_summary else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().group_box;
        let radius = cx.theme().radius;
        let success_pct = if summary.total_requests > 0 {
            (summary.succeeded as f64 / summary.total_requests as f64) * 100.0
        } else {
            0.0
        };
        let kpi = |id: &'static str, label: SharedString, value: String| {
            v_flex()
                .id(id)
                .flex_1()
                .min_w(px(120.))
                .p_2p5()
                .gap_0p5()
                .rounded(radius)
                .border_1()
                .border_color(border)
                .bg(card_bg)
                .child(div().text_xs().text_color(muted).child(label))
                .child(div().text_base().font_weight(FontWeight::BOLD).child(value))
        };
        v_flex()
            .id("runner-load-results")
            .w_full()
            .gap_3()
            .child(div().text_xs().text_color(muted).child(tr!(
                "collab_tools_ui.runner.load_totals",
                total = summary.total_requests.to_string(),
                succeeded = summary.succeeded.to_string(),
                failed = summary.failed.to_string(),
                duration = format_duration(Duration::from_millis(summary.duration_ms)),
                bytes = format_bytes(summary.bytes_received)
            )))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_2()
                    .child(kpi(
                        "load-kpi-rps",
                        tr!("collab_tools_ui.runner.kpi_rps"),
                        format!("{:.1}", summary.rps),
                    ))
                    .child(kpi(
                        "load-kpi-success",
                        tr!("collab_tools_ui.runner.kpi_success"),
                        format!("{success_pct:.1}%"),
                    ))
                    .child(kpi(
                        "load-kpi-avg",
                        tr!("collab_tools_ui.runner.kpi_avg"),
                        format!("{:.1} ms", summary.latency_avg_ms),
                    ))
                    .child(kpi(
                        "load-kpi-p50",
                        tr!("collab_tools_ui.runner.kpi_p50"),
                        format!("{:.1} ms", summary.latency_p50_ms),
                    ))
                    .child(kpi(
                        "load-kpi-p95",
                        tr!("collab_tools_ui.runner.kpi_p95"),
                        format!("{:.1} ms", summary.latency_p95_ms),
                    ))
                    .child(kpi(
                        "load-kpi-p99",
                        tr!("collab_tools_ui.runner.kpi_p99"),
                        format!("{:.1} ms", summary.latency_p99_ms),
                    )),
            )
            .when(!summary.status_counts.is_empty(), |col| {
                let total_f = summary.total_requests.max(1) as f64;
                col.child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(tr!("collab_tools_ui.runner.status_breakdown")),
                        )
                        .child(h_flex().w_full().flex_wrap().gap_1p5().children(
                            summary.status_counts.iter().map(|(code, count)| {
                                let pct = (*count as f64 / total_f) * 100.0;
                                let color = status_color(*code, cx);
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(radius)
                                    .border_1()
                                    .border_color(color.opacity(0.35))
                                    .bg(crate::ui::tint_bg(color, 0.10, cx.theme().background, cx))
                                    .text_xs()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(color)
                                            .child(code.to_string()),
                                    )
                                    .child(
                                        div()
                                            .text_color(cx.theme().foreground)
                                            .child(format!("{count} ({pct:.0}%)")),
                                    )
                            }),
                        )),
                )
            })
            .when(!summary.error_counts.is_empty(), |col| {
                col.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().danger)
                                .child(tr!("collab_tools_ui.runner.error_breakdown")),
                        )
                        .children(summary.error_counts.iter().take(10).map(|(err, count)| {
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .text_xs()
                                .child(Tag::danger().xsmall().child(format!("{count}x")))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(cx.theme().danger)
                                        .child(err.clone()),
                                )
                        })),
                )
            })
            .into_any_element()
    }

    fn render_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let muted = cx.theme().muted_foreground;
        let multi = state.planned_iterations() > 1
            || state.summary.as_ref().is_some_and(|s| s.iterations > 1);
        let results = state.results();
        let total = results.len();
        let mut list = v_flex()
            .id("runner-results")
            .role(Role::List)
            .aria_label(tr!("runner.results_aria"))
            .gap_1();
        for (ix, r) in results.iter().take(RESULTS_RENDER_LIMIT).enumerate() {
            let passed = r.passed();
            let checks: Vec<report::Check> = if passed {
                Vec::new()
            } else {
                report::checks(r)
                    .into_iter()
                    .filter(report::Check::failed)
                    .collect()
            };
            let status: SharedString = r
                .status
                .map(|s| s.to_string().into())
                .unwrap_or_else(|| tr!("runner.no_status"));
            list = list.child(
                v_flex()
                    .id(("runner-result", ix))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_sm()
                            .child(
                                Icon::new(if passed {
                                    IconName::Check
                                } else {
                                    IconName::Close
                                })
                                .size_4()
                                .text_color(if passed {
                                    cx.theme().success
                                } else {
                                    cx.theme().danger
                                }),
                            )
                            .when(multi, |el| {
                                el.child(div().text_xs().text_color(muted).child(tr!(
                                    "runner.iteration",
                                    n = (r.iteration + 1).to_string()
                                )))
                            })
                            .child(div().flex_1().min_w_0().truncate().child(r.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(
                                        r.status.map(|s| status_color(s, cx)).unwrap_or(muted),
                                    )
                                    .child(status),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format_duration(Duration::from_millis(r.duration_ms))),
                            ),
                    )
                    .when_some(r.error.clone(), |el, err| {
                        el.child(
                            div()
                                .pl_6()
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(err),
                        )
                    })
                    .children(checks.into_iter().map(|c| {
                        div()
                            .pl_6()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(format!("{}: {}", c.name, c.message.unwrap_or_default()))
                    })),
            );
        }
        if total > RESULTS_RENDER_LIMIT {
            list = list.child(div().text_xs().text_color(muted).child(tr!(
                "runner.results_truncated",
                shown = RESULTS_RENDER_LIMIT.to_string(),
                total = total.to_string()
            )));
        }
        list
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let muted = cx.theme().muted_foreground;
        let mut el = v_flex().gap_1().text_sm();
        match &state.phase {
            RunPhase::Idle => {}
            RunPhase::Running { done, total } => {
                if state.mode == RunnerMode::LoadTest {
                    el = el.child(
                        div()
                            .text_color(muted)
                            .child(tr!("collab_tools_ui.runner.load_running")),
                    );
                } else {
                    el = el.child(div().text_color(muted).child(tr!(
                        "runner.progress",
                        done = done.to_string(),
                        total = total.to_string()
                    )));
                }
            }
            RunPhase::Done => {
                if let Some(s) = &state.summary {
                    el = el.child(div().font_weight(FontWeight::SEMIBOLD).child(tr!(
                        "runner.summary",
                        passed = s.passed().to_string(),
                        failed = s.failed().to_string(),
                        duration = format_duration(Duration::from_millis(s.duration_ms))
                    )));
                    if s.cancelled {
                        el = el.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("runner.cancelled")),
                        );
                    } else if s.stopped {
                        el = el.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("runner.stopped")),
                        );
                    }
                }
                if let Some(error) = &state.error {
                    el = el.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(tr!("runner.error", error = error.clone())),
                    );
                }
            }
        }
        el
    }
}

/// 「另存为」对话框的起始目录：用户主目录，取不到就用当前目录。
fn dirs_home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 数字输入：非数字当作下限，超出范围夹住。
fn parse_clamped(text: &str, min: u64, max: u64) -> u64 {
    text.trim().parse::<u64>().unwrap_or(min).clamp(min, max)
}

impl Render for RunnerSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let mode = state.mode;
        let running = state.is_running();
        let has_folder = state.folder.is_some();
        let has_rows = !state.rows.is_empty();
        let enabled = state.enabled_count();
        let data_loading = state.data_loading;
        let total_rows = state.rows.len();
        let has_summary = state.has_exportable_report();
        let muted = cx.theme().muted_foreground;
        let mode_ix = match mode {
            RunnerMode::Functional => 0,
            RunnerMode::LoadTest => 1,
        };

        let body = v_flex()
            .gap_3()
            .child(
                TabBar::new("runner-mode-tabs")
                    .underline()
                    .small()
                    .w_full()
                    .selected_index(mode_ix)
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        let next = if *ix == 1 {
                            RunnerMode::LoadTest
                        } else {
                            RunnerMode::Functional
                        };
                        this.notice = None;
                        this.state.update(cx, |s, cx| s.set_mode(next, cx));
                    }))
                    .child(Tab::new().label(tr!("collab_tools_ui.runner.mode_functional")))
                    .child(Tab::new().label(tr!("collab_tools_ui.runner.mode_load_test"))),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().child(tr!("runner.folder")))
                    .child(
                        Select::new(&self.folder_select)
                            .small()
                            .placeholder(tr!("runner.folder_placeholder"))
                            .accessibility_label(tr!("runner.folder"))
                            .disabled(running),
                    ),
            )
            .when(!has_folder, |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(tr!("runner.no_folder")),
                )
            })
            .when(has_folder && !has_rows, |el| {
                el.child(div().text_sm().text_color(muted).child(tr!("runner.empty")))
            })
            .when(has_rows, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr!(
                                    "runner.requests",
                                    enabled = enabled.to_string(),
                                    total = total_rows.to_string()
                                )),
                        )
                        .child(
                            Button::new("runner-select-all")
                                .ghost()
                                .xsmall()
                                .label(tr!("runner.select_all"))
                                .disabled(running)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| s.set_all_enabled(true, cx))
                                })),
                        )
                        .child(
                            Button::new("runner-select-none")
                                .ghost()
                                .xsmall()
                                .label(tr!("runner.select_none"))
                                .disabled(running)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |s, cx| s.set_all_enabled(false, cx))
                                })),
                        ),
                )
                .child(self.render_rows(cx))
                .child(match mode {
                    RunnerMode::Functional => self.render_options(cx).into_any_element(),
                    RunnerMode::LoadTest => self.render_load_options(cx).into_any_element(),
                })
            })
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(if running {
                        Button::new("runner-stop")
                            .danger()
                            .small()
                            .label(tr!("runner.stop"))
                            .accessibility_label(tr!("runner.stop"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.stop(cx))
                            }))
                    } else {
                        let label = match mode {
                            RunnerMode::Functional => tr!("runner.run"),
                            RunnerMode::LoadTest => tr!("collab_tools_ui.runner.run_load_test"),
                        };
                        Button::new("runner-run")
                            .primary()
                            .small()
                            .icon(Icon::new(IconName::Play))
                            .label(label.clone())
                            .accessibility_label(label)
                            .disabled(enabled == 0 || data_loading)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(RunnerSheetEvent::Start)))
                    })
                    .child(div().flex_1())
                    .when(has_summary, |el| {
                        el.child(
                            Button::new("runner-export-html")
                                .outline()
                                .small()
                                .icon(Icon::new(IconName::FileText).size_3p5())
                                .label(tr!("collab_tools_ui.runner.export_html"))
                                .accessibility_label(tr!("collab_tools_ui.runner.export_html"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.export(ReportFormat::Html, window, cx)
                                })),
                        )
                        .child(
                            Button::new("runner-export-json")
                                .ghost()
                                .small()
                                .label(tr!("runner.export_json"))
                                .accessibility_label(tr!("runner.export_json"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.export(ReportFormat::Json, window, cx)
                                })),
                        )
                        .child(
                            Button::new("runner-export-junit")
                                .ghost()
                                .small()
                                .label(tr!("runner.export_junit"))
                                .accessibility_label(tr!("runner.export_junit"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.export(ReportFormat::Junit, window, cx)
                                })),
                        )
                    }),
            )
            .when_some(self.notice.clone(), |el, notice| {
                el.child(match notice {
                    Ok(path) => div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("runner.exported", path = path.display().to_string())),
                    Err(e) => div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(tr!("runner.export_failed", error = e)),
                })
            })
            .child(self.render_status(cx))
            .child(match mode {
                RunnerMode::Functional => self.render_results(cx).into_any_element(),
                RunnerMode::LoadTest => self.render_load_results(cx),
            });

        div()
            .id("runner-sheet")
            .size_full()
            .overflow_y_scroll()
            .child(body)
    }
}
