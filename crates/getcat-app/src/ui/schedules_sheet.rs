//! Right-hand drawer for managing scheduled HTTP requests and folder runs.

use getcat_core::model::{RequestKind, Ulid, now_ms};
use getcat_core::schedule::{
    ALL_WEEKDAYS, CronSchedule, MIN_INTERVAL_SECS, MisfirePolicy, ScheduleTarget, ScheduleTrigger,
    ScheduledTask, cli_run_command, crontab_entry, launchd_plist, windows_schtasks_command,
};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputEvent, InputState},
    switch::Switch,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{Locale, tr};
use crate::state::collections;
use crate::state::schedules::SchedulesState;
use crate::state::settings;
use crate::state::variables;

pub const SCHEDULES_SHEET_WIDTH: f32 = 520.;

/// Events emitted from `SchedulesSheet` back to `Workspace`.
#[derive(Debug, Clone)]
pub enum SchedulesSheetEvent {
    OpenHistory(Ulid),
    Notify(SharedString),
    OpenSettingsGeneral,
    PromptEnableNotifications,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SheetMode {
    List,
    Edit,
    Detail(Ulid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriggerKind {
    Once,
    Interval,
    Daily,
    Cron,
}

impl TriggerKind {
    const ALL: [TriggerKind; 4] = [
        TriggerKind::Once,
        TriggerKind::Interval,
        TriggerKind::Daily,
        TriggerKind::Cron,
    ];

    fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }

    fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(TriggerKind::Daily)
    }
}

pub struct SchedulesSheet {
    pub state: Entity<SchedulesState>,
    mode: SheetMode,
    editing_id: Option<Ulid>,
    name_input: Entity<InputState>,
    target_is_folder: bool,
    target_request_id: Option<Ulid>,
    target_folder_id: Option<Ulid>,
    environment_id: Option<Ulid>,
    trigger_kind: TriggerKind,
    once_input: Entity<InputState>,
    interval_input: Entity<InputState>,
    time_input: Entity<InputState>,
    weekdays: u8,
    cron_input: Entity<InputState>,
    misfire: MisfirePolicy,
    max_runs_input: Entity<InputState>,
    persist_vars: bool,
    notify_failure: bool,
    enabled_draft: bool,
    form_error: Option<SharedString>,
    export_open: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SchedulesSheetEvent> for SchedulesSheet {}

fn format_local_ymd_hm(ms: i64) -> String {
    let Ok(ts) = jiff::Timestamp::from_millisecond(ms) else {
        return String::new();
    };
    let zdt = ts.to_zoned_datetime(jiff::tz::TimeZone::system());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        zdt.year(),
        zdt.month(),
        zdt.day(),
        zdt.hour(),
        zdt.minute()
    )
}

fn parse_local_ymd_hm(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (date_s, time_s) = trimmed.split_once(' ')?;
    let mut dp = date_s.split('-');
    let year: i16 = dp.next()?.parse().ok()?;
    let month: i8 = dp.next()?.parse().ok()?;
    let day: i8 = dp.next()?.parse().ok()?;
    let mut tp = time_s.split(':');
    let hour: i8 = tp.next()?.parse().ok()?;
    let minute: i8 = tp.next()?.parse().ok()?;
    let dt = jiff::civil::DateTime::new(year, month, day, hour, minute, 0, 0).ok()?;
    let zdt = dt.to_zoned_datetime(jiff::tz::TimeZone::system()).ok()?;
    Some(zdt.timestamp().as_millisecond())
}

fn parse_hm(text: &str) -> (u8, u8) {
    let mut parts = text.trim().split(':');
    let h = parts
        .next()
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(9)
        .min(23);
    let m = parts
        .next()
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(0)
        .min(59);
    (h, m)
}

/// Human-readable trigger summary shared between the Schedules drawer and the Activity sidebar.
pub fn trigger_summary(trigger: &ScheduleTrigger) -> SharedString {
    match trigger {
        ScheduleTrigger::Once { at_ms } => {
            tr!("schedules.once_label", time = format_local_ymd_hm(*at_ms))
        }
        ScheduleTrigger::Interval { every_secs } => {
            let secs = (*every_secs).max(MIN_INTERVAL_SECS);
            if secs.is_multiple_of(3600) {
                tr!("schedules.interval_hour_label", hours = secs / 3600)
            } else if secs.is_multiple_of(60) {
                tr!("schedules.interval_min_label", mins = secs / 60)
            } else {
                tr!("schedules.interval_label", secs = secs)
            }
        }
        ScheduleTrigger::Daily { hour, minute, .. } => {
            tr!(
                "schedules.daily_label",
                time = format!("{hour:02}:{minute:02}")
            )
        }
        ScheduleTrigger::Cron { expr } => {
            tr!("schedules.cron_label", expr = expr.trim())
        }
    }
}

/// Formats relative time until `target_ms` (e.g. `12s`, `4m 10s`, `2h 15m`, `3d 1h`).
pub fn format_countdown(target_ms: i64, now: i64) -> String {
    let delta_secs = target_ms.saturating_sub(now) / 1000;
    if delta_secs <= 0 {
        return "0s".to_string();
    }
    if delta_secs < 60 {
        return format!("{delta_secs}s");
    }
    let mins = delta_secs / 60;
    let secs = delta_secs % 60;
    if mins < 60 {
        return format!("{mins}m {secs:02}s");
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours < 24 {
        return format!("{hours}h {rem_mins:02}m");
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    format!("{days}d {rem_hours}h")
}

impl SchedulesSheet {
    pub fn new(state: Entity<SchedulesState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("schedules.field_name_placeholder"))
        });
        let once_input = cx.new(|cx| InputState::new(window, cx).placeholder("YYYY-MM-DD HH:MM"));
        let interval_input = cx.new(|cx| InputState::new(window, cx).placeholder("60"));
        let time_input = cx.new(|cx| InputState::new(window, cx).placeholder("09:00"));
        let cron_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("schedules.cron_placeholder")));
        let max_runs_input = cx.new(|cx| InputState::new(window, cx).placeholder(""));

        let mut subs = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.name_input.update(cx, |s, cx| {
                    s.set_placeholder(tr!("schedules.field_name_placeholder"), window, cx)
                });
                this.cron_input.update(cx, |s, cx| {
                    s.set_placeholder(tr!("schedules.cron_placeholder"), window, cx)
                });
            }),
        ];
        subs.push(cx.subscribe(&cron_input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        }));

        Self {
            state,
            mode: SheetMode::List,
            editing_id: None,
            name_input,
            target_is_folder: false,
            target_request_id: None,
            target_folder_id: None,
            environment_id: None,
            trigger_kind: TriggerKind::Daily,
            once_input,
            interval_input,
            time_input,
            weekdays: ALL_WEEKDAYS,
            cron_input,
            misfire: MisfirePolicy::Skip,
            max_runs_input,
            persist_vars: false,
            notify_failure: true,
            enabled_draft: true,
            form_error: None,
            export_open: false,
            _subs: subs,
        }
    }

    pub fn open_new_with_target(
        &mut self,
        target: Option<ScheduleTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_id = None;
        self.form_error = None;
        self.enabled_draft = true;
        self.misfire = MisfirePolicy::Skip;
        self.persist_vars = false;
        self.notify_failure = true;
        self.trigger_kind = TriggerKind::Daily;
        self.weekdays = ALL_WEEKDAYS;
        self.environment_id = variables::variables(cx).active_environment;

        let default_once = format_local_ymd_hm(now_ms() + 3_600_000);
        self.once_input
            .update(cx, |s, cx| s.set_value(default_once, window, cx));
        self.interval_input
            .update(cx, |s, cx| s.set_value("300", window, cx));
        self.time_input
            .update(cx, |s, cx| s.set_value("09:00", window, cx));
        self.cron_input
            .update(cx, |s, cx| s.set_value("0 9 * * *", window, cx));
        self.max_runs_input
            .update(cx, |s, cx| s.set_value("", window, cx));

        let default_name = match &target {
            Some(ScheduleTarget::Request { saved_id }) => {
                self.target_is_folder = false;
                self.target_request_id = Some(*saved_id);
                self.target_folder_id = None;
                self.state
                    .read(cx)
                    .saved()
                    .iter()
                    .find(|r| r.id == *saved_id)
                    .map(|r| r.name.clone())
                    .unwrap_or_default()
            }
            Some(ScheduleTarget::Folder { folder_id }) => {
                self.target_is_folder = true;
                self.target_folder_id = Some(*folder_id);
                self.target_request_id = None;
                collections::collections(cx).path_label(*folder_id)
            }
            None => {
                self.target_is_folder = false;
                self.target_request_id = self
                    .state
                    .read(cx)
                    .saved()
                    .iter()
                    .find(|r| r.draft.kind == RequestKind::Http)
                    .map(|r| r.id);
                self.target_folder_id = collections::collections(cx).folders.first().map(|f| f.id);
                String::new()
            }
        };
        self.name_input
            .update(cx, |s, cx| s.set_value(default_name, window, cx));
        self.mode = SheetMode::Edit;
        cx.notify();
    }

    pub fn open_detail(&mut self, id: Ulid, cx: &mut Context<Self>) {
        if self.state.read(cx).task(id).is_some() {
            self.state.update(cx, |s, _| s.selected = Some(id));
            self.mode = SheetMode::Detail(id);
            self.export_open = false;
            cx.notify();
        } else {
            self.mode = SheetMode::List;
            cx.notify();
        }
    }

    fn open_edit(&mut self, id: Ulid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.state.read(cx).task(id).cloned() else {
            return;
        };
        self.editing_id = Some(task.id);
        self.form_error = None;
        self.enabled_draft = task.enabled;
        self.environment_id = task.environment_id;
        self.misfire = task.misfire;
        self.persist_vars = task.persist_var_changes;
        self.notify_failure = task.notify_on_failure;
        self.name_input
            .update(cx, |s, cx| s.set_value(task.name.clone(), window, cx));
        match task.target {
            ScheduleTarget::Request { saved_id } => {
                self.target_is_folder = false;
                self.target_request_id = Some(saved_id);
            }
            ScheduleTarget::Folder { folder_id } => {
                self.target_is_folder = true;
                self.target_folder_id = Some(folder_id);
            }
        }
        match task.trigger {
            ScheduleTrigger::Once { at_ms } => {
                self.trigger_kind = TriggerKind::Once;
                self.once_input.update(cx, |s, cx| {
                    s.set_value(format_local_ymd_hm(at_ms), window, cx)
                });
            }
            ScheduleTrigger::Interval { every_secs } => {
                self.trigger_kind = TriggerKind::Interval;
                self.interval_input
                    .update(cx, |s, cx| s.set_value(every_secs.to_string(), window, cx));
            }
            ScheduleTrigger::Daily {
                hour,
                minute,
                weekdays,
            } => {
                self.trigger_kind = TriggerKind::Daily;
                self.weekdays = if weekdays == 0 {
                    ALL_WEEKDAYS
                } else {
                    weekdays
                };
                self.time_input.update(cx, |s, cx| {
                    s.set_value(format!("{hour:02}:{minute:02}"), window, cx)
                });
            }
            ScheduleTrigger::Cron { expr } => {
                self.trigger_kind = TriggerKind::Cron;
                self.cron_input
                    .update(cx, |s, cx| s.set_value(expr, window, cx));
            }
        }
        let max_runs = task.max_runs.map(|m| m.to_string()).unwrap_or_default();
        self.max_runs_input
            .update(cx, |s, cx| s.set_value(max_runs, window, cx));
        self.mode = SheetMode::Edit;
        cx.notify();
    }

    fn build_task_from_form(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<ScheduledTask, SharedString> {
        let name = self.name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return Err(tr!("schedules.error_name"));
        }
        let target = if self.target_is_folder {
            let Some(folder_id) = self.target_folder_id else {
                return Err(tr!("schedules.error_target"));
            };
            ScheduleTarget::Folder { folder_id }
        } else {
            let Some(saved_id) = self.target_request_id else {
                return Err(tr!("schedules.error_target"));
            };
            ScheduleTarget::Request { saved_id }
        };
        let trigger = match self.trigger_kind {
            TriggerKind::Once => {
                let raw = self.once_input.read(cx).value().to_string();
                let Some(at_ms) = parse_local_ymd_hm(&raw) else {
                    return Err(tr!("schedules.error_once"));
                };
                ScheduleTrigger::Once { at_ms }
            }
            TriggerKind::Interval => {
                let raw = self.interval_input.read(cx).value().to_string();
                let secs = raw
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(60)
                    .max(MIN_INTERVAL_SECS);
                ScheduleTrigger::Interval { every_secs: secs }
            }
            TriggerKind::Daily => {
                let (hour, minute) = parse_hm(&self.time_input.read(cx).value());
                let weekdays = if self.weekdays == 0 {
                    ALL_WEEKDAYS
                } else {
                    self.weekdays
                };
                ScheduleTrigger::Daily {
                    hour,
                    minute,
                    weekdays,
                }
            }
            TriggerKind::Cron => {
                let expr = self.cron_input.read(cx).value().trim().to_string();
                if let Err(err) = CronSchedule::parse(&expr) {
                    return Err(tr!("schedules.cron_invalid", error = err.to_string()));
                }
                ScheduleTrigger::Cron { expr }
            }
        };
        let max_runs = self
            .max_runs_input
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0);
        Ok(ScheduledTask {
            id: self.editing_id.unwrap_or_else(Ulid::generate),
            name,
            enabled: self.enabled_draft,
            target,
            environment_id: self.environment_id,
            trigger,
            misfire: self.misfire,
            max_runs,
            run_count: 0,
            persist_var_changes: self.persist_vars,
            notify_on_failure: self.notify_failure,
            created_at_ms: now_ms(),
            last_run_at_ms: None,
            recent_runs: Vec::new(),
        })
    }

    fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = match self.build_task_from_form(cx) {
            Ok(t) => t,
            Err(err) => {
                self.form_error = Some(err);
                cx.notify();
                return;
            }
        };
        self.form_error = None;

        // Guard unattended automation against protected production environments.
        let protected_env_name = if task.enabled {
            task.environment_id.and_then(|env_id| {
                variables::variables(cx)
                    .environments
                    .iter()
                    .find(|e| e.id == env_id && e.protected)
                    .map(|e| e.name.clone())
            })
        } else {
            None
        };

        if let Some(env_name) = protected_env_name {
            let sheet = cx.entity().downgrade();
            let is_edit = self.editing_id.is_some();
            window.open_dialog(cx, move |dialog, _, _| {
                let sheet = sheet.clone();
                let task = task.clone();
                dialog
                    .title(tr!("schedules.env_protected_title"))
                    .child(
                        div()
                            .text_sm()
                            .child(tr!("schedules.env_protected_desc", env = env_name.clone())),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                Button::new("sched-protect-cancel")
                                    .outline()
                                    .label(tr!("schedules.cancel"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("sched-protect-ok")
                                    .danger()
                                    .label(tr!("schedules.env_protected_confirm"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(s) = sheet.upgrade() {
                                            let task = task.clone();
                                            s.update(cx, |s, cx| s.commit_task(task, is_edit, cx));
                                        }
                                        window.close_dialog(cx);
                                    }),
                            ),
                    )
            });
            return;
        }

        let is_edit = self.editing_id.is_some();
        self.commit_task(task, is_edit, cx);
    }

    fn commit_task(&mut self, task: ScheduledTask, is_edit: bool, cx: &mut Context<Self>) {
        let id = task.id;
        let should_prompt_notifications = !is_edit
            && task.enabled
            && task.notify_on_failure
            && !settings::current(cx).system_notifications;
        self.state.update(cx, |s, cx| {
            if is_edit {
                s.update_task(task, cx);
            } else {
                s.create_task(task, cx);
            }
        });
        self.mode = SheetMode::Detail(id);
        if should_prompt_notifications {
            cx.emit(SchedulesSheetEvent::PromptEnableNotifications);
        }
        cx.notify();
    }

    fn confirm_delete(&self, id: Ulid, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let sheet = sheet.clone();
            dialog
                .title(tr!("schedules.delete_confirm", name = name.clone()))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("sched-del-cancel")
                                .outline()
                                .label(tr!("schedules.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("sched-del-ok")
                                .danger()
                                .label(tr!("schedules.delete"))
                                .on_click(move |_, window, cx| {
                                    if let Some(s) = sheet.upgrade() {
                                        s.update(cx, |s, cx| {
                                            s.state.update(cx, |st, cx| st.delete_task(id, cx));
                                            s.mode = SheetMode::List;
                                            cx.notify();
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let tasks: Vec<ScheduledTask> = state.tasks().to_vec();
        let now = now_ms();
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().group_box;
        let primary = cx.theme().primary;
        let success = cx.theme().success;
        let danger = cx.theme().danger;

        let header = v_flex()
            .gap_2()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(crate::ui::tint_bg(
                        cx.theme().secondary,
                        0.45,
                        cx.theme().background,
                        cx,
                    ))
                    .border_1()
                    .border_color(border.opacity(0.6))
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("schedules.notice")),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("sched-new")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Plus).size_3p5())
                        .label(tr!("schedules.new"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_with_target(None, window, cx);
                        })),
                ),
            );

        if tasks.is_empty() {
            return v_flex()
                .gap_4()
                .pb_4()
                .child(header)
                .child(
                    v_flex()
                        .py_10()
                        .items_center()
                        .gap_2()
                        .text_center()
                        .child(
                            Icon::new(gpui_kit::assets::IconName::Clock)
                                .size_6()
                                .text_color(muted),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(tr!("schedules.empty_title")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("schedules.empty_hint")),
                        ),
                )
                .into_any_element();
        }

        let rows: Vec<AnyElement> = tasks
            .into_iter()
            .enumerate()
            .map(|(ix, task)| {
                let id = task.id;
                let executing = state.is_executing(id);
                let next_ms = state.next_run(id);
                let rule = trigger_summary(&task.trigger);
                let target_tag = match task.target {
                    ScheduleTarget::Request { .. } => tr!("schedules.target_request"),
                    ScheduleTarget::Folder { .. } => tr!("schedules.target_folder"),
                };
                let status_line: SharedString = if executing {
                    tr!("schedules.running_now")
                } else if !task.enabled {
                    tr!("schedules.disabled")
                } else if let Some(next) = next_ms {
                    tr!(
                        "schedules.next_run",
                        time = format!(
                            "{} ({})",
                            format_local_ymd_hm(next),
                            format_countdown(next, now)
                        )
                    )
                } else {
                    tr!("schedules.disabled")
                };
                let last_el = match task.last_run() {
                    Some(last) if last.succeeded => {
                        let detail = last
                            .status
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| format!("{}✓", last.passed));
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(crate::ui::status_indicator(
                                crate::ui::StatusTone::Success,
                                success,
                                cx,
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(success)
                                    .child(tr!("schedules.last_run_ok", detail = detail)),
                            )
                    }
                    Some(last) => {
                        let detail = last
                            .error
                            .clone()
                            .or_else(|| last.status.map(|s| format!("HTTP {s}")))
                            .unwrap_or_else(|| format!("{}✗", last.failed));
                        h_flex()
                            .gap_1()
                            .items_center()
                            .min_w_0()
                            .child(crate::ui::status_indicator(
                                crate::ui::StatusTone::Danger,
                                danger,
                                cx,
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(danger)
                                    .truncate()
                                    .child(tr!("schedules.last_run_fail", detail = detail)),
                            )
                    }
                    None => h_flex().gap_1().items_center().child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.never_run")),
                    ),
                };
                let task_name = task.name.clone();
                let task_name_del = task.name.clone();

                v_flex()
                    .id(("sched-card", ix))
                    .p_3()
                    .gap_2()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(border.opacity(0.8))
                    .bg(card_bg)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .id(("sched-open", ix))
                                    .flex_1()
                                    .min_w_0()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_detail(id, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(cx.theme().radius)
                                                    .bg(primary.opacity(0.14))
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(primary)
                                                    .child(target_tag),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .truncate()
                                                    .child(task.name.clone()),
                                            ),
                                    ),
                            )
                            .child(
                                Switch::new(("sched-toggle", ix))
                                    .small()
                                    .checked(task.enabled)
                                    .accessibility_label(task_name.clone())
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        let enabled = *checked;
                                        this.state
                                            .update(cx, |s, cx| s.set_enabled(id, enabled, cx));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .text_color(muted)
                            .child(rule)
                            .child("\u{b7}")
                            .child(div().flex_1().min_w_0().truncate().child(status_line)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .child(div().flex_1().min_w_0().child(last_el))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_none()
                                    .child(
                                        Button::new(("sched-run", ix))
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(IconName::Play).size_3p5())
                                            .accessibility_label(tr!("schedules.run_now"))
                                            .tooltip(tr!("schedules.run_now"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.state.update(cx, |s, cx| s.run_now(id, cx));
                                            })),
                                    )
                                    .child(
                                        Button::new(("sched-edit", ix))
                                            .ghost()
                                            .xsmall()
                                            .label(tr!("schedules.edit"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_edit(id, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("sched-del", ix))
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(IconName::Delete).size_3p5())
                                            .accessibility_label(tr!("schedules.delete"))
                                            .tooltip(tr!("schedules.delete"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.confirm_delete(
                                                    id,
                                                    task_name_del.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .gap_2p5()
            .pb_4()
            .child(header)
            .children(rows)
            .into_any_element()
    }

    fn render_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let primary = cx.theme().primary;
        let danger = cx.theme().danger;
        let saved_http: Vec<(Ulid, String)> = self
            .state
            .read(cx)
            .saved()
            .iter()
            .filter(|r| r.draft.kind == RequestKind::Http)
            .map(|r| (r.id, r.name.clone()))
            .collect();
        let folders: Vec<(Ulid, String)> = {
            let cols = collections::collections(cx);
            cols.folders
                .iter()
                .map(|f| (f.id, cols.path_label(f.id)))
                .collect()
        };
        let envs: Vec<(Option<Ulid>, String, bool)> =
            std::iter::once((None, tr!("schedules.env_none").to_string(), false))
                .chain(
                    variables::variables(cx)
                        .environments
                        .iter()
                        .map(|e| (Some(e.id), e.name.clone(), e.protected)),
                )
                .collect();

        let trigger_detail: AnyElement = match self.trigger_kind {
            TriggerKind::Once => v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("schedules.field_once_at")),
                )
                .child(Input::new(&self.once_input).small())
                .into_any_element(),
            TriggerKind::Interval => v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("schedules.field_interval_secs")),
                )
                .child(Input::new(&self.interval_input).small())
                .into_any_element(),
            TriggerKind::Daily => {
                let day_labels = [
                    tr!("schedules.weekday_mon"),
                    tr!("schedules.weekday_tue"),
                    tr!("schedules.weekday_wed"),
                    tr!("schedules.weekday_thu"),
                    tr!("schedules.weekday_fri"),
                    tr!("schedules.weekday_sat"),
                    tr!("schedules.weekday_sun"),
                ];
                v_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("schedules.field_time")),
                            )
                            .child(Input::new(&self.time_input).small()),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("schedules.field_weekdays")),
                            )
                            .child(h_flex().gap_1().flex_wrap().children(
                                day_labels.into_iter().enumerate().map(|(i, label)| {
                                    let bit = 1u8 << (i as u8);
                                    let on = (self.weekdays & bit) != 0;
                                    Button::new(("sched-wd", i))
                                        .xsmall()
                                        .when(on, |b| b.primary())
                                        .when(!on, |b| b.outline())
                                        .label(label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.weekdays ^= bit;
                                            cx.notify();
                                        }))
                                }),
                            )),
                    )
                    .into_any_element()
            }
            TriggerKind::Cron => {
                let expr = self.cron_input.read(cx).value().to_string();
                let preview = match CronSchedule::parse(&expr) {
                    Ok(parsed) => {
                        let tz = jiff::tz::TimeZone::system();
                        let next: Vec<String> = parsed
                            .next_n(now_ms(), &tz, 3)
                            .into_iter()
                            .map(format_local_ymd_hm)
                            .collect();
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.cron_preview", list = next.join(" · ")))
                    }
                    Err(err) => div()
                        .text_xs()
                        .text_color(danger)
                        .child(tr!("schedules.cron_invalid", error = err.to_string())),
                };
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.field_cron")),
                    )
                    .child(Input::new(&self.cron_input).small())
                    .child(preview)
                    .into_any_element()
            }
        };

        v_flex()
            .gap_3()
            .pb_4()
            .child(
                h_flex().child(
                    Button::new("sched-back")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::ChevronLeft).size_3p5())
                        .label(tr!("schedules.back"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.mode = SheetMode::List;
                            cx.notify();
                        })),
                ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.field_name")),
                    )
                    .child(Input::new(&self.name_input).small()),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.field_target_kind")),
                    )
                    .child(
                        TabBar::new("sched-target-kind")
                            .segmented()
                            .xsmall()
                            .selected_index(usize::from(self.target_is_folder))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.target_is_folder = *ix == 1;
                                cx.notify();
                            }))
                            .child(Tab::new().label(tr!("schedules.target_request")))
                            .child(Tab::new().label(tr!("schedules.target_folder"))),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.field_target")),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .p_2()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(border)
                            .max_h(px(120.))
                            .overflow_hidden()
                            .children(if self.target_is_folder {
                                folders
                                    .into_iter()
                                    .enumerate()
                                    .map(|(ix, (id, name))| {
                                        let active = self.target_folder_id == Some(id);
                                        Button::new(("sched-target-f", ix))
                                            .xsmall()
                                            .when(active, |b| b.primary())
                                            .when(!active, |b| b.outline())
                                            .label(name)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.target_folder_id = Some(id);
                                                cx.notify();
                                            }))
                                            .into_any_element()
                                    })
                                    .collect::<Vec<_>>()
                            } else {
                                saved_http
                                    .into_iter()
                                    .enumerate()
                                    .map(|(ix, (id, name))| {
                                        let active = self.target_request_id == Some(id);
                                        Button::new(("sched-target-r", ix))
                                            .xsmall()
                                            .when(active, |b| b.primary())
                                            .when(!active, |b| b.outline())
                                            .label(name)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.target_request_id = Some(id);
                                                cx.notify();
                                            }))
                                            .into_any_element()
                                    })
                                    .collect::<Vec<_>>()
                            }),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.field_env")),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .children(envs.into_iter().enumerate().map(
                                |(ix, (env_id, name, protected))| {
                                    let active = self.environment_id == env_id;
                                    let label: SharedString = if protected {
                                        format!("{name} \u{1f6e1}").into()
                                    } else {
                                        name.into()
                                    };
                                    Button::new(("sched-env", ix))
                                        .xsmall()
                                        .when(active, |b| b.primary())
                                        .when(!active, |b| b.outline())
                                        .label(label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.environment_id = env_id;
                                            cx.notify();
                                        }))
                                },
                            )),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.field_trigger")),
                    )
                    .child(
                        TabBar::new("sched-trigger-tabs")
                            .segmented()
                            .xsmall()
                            .selected_index(self.trigger_kind.index())
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.trigger_kind = TriggerKind::from_index(*ix);
                                cx.notify();
                            }))
                            .child(Tab::new().label(tr!("schedules.trigger_once")))
                            .child(Tab::new().label(tr!("schedules.trigger_interval")))
                            .child(Tab::new().label(tr!("schedules.trigger_daily")))
                            .child(Tab::new().label(tr!("schedules.trigger_cron"))),
                    )
                    .child(trigger_detail),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.field_misfire")),
                    )
                    .child(
                        TabBar::new("sched-misfire-tabs")
                            .segmented()
                            .xsmall()
                            .selected_index(usize::from(self.misfire == MisfirePolicy::RunOnce))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.misfire = if *ix == 1 {
                                    MisfirePolicy::RunOnce
                                } else {
                                    MisfirePolicy::Skip
                                };
                                cx.notify();
                            }))
                            .child(Tab::new().label(tr!("schedules.misfire_skip")))
                            .child(Tab::new().label(tr!("schedules.misfire_run_once"))),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("schedules.field_max_runs")),
                    )
                    .child(Input::new(&self.max_runs_input).small()),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_start()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tr!("schedules.field_persist_vars")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("schedules.field_persist_vars_desc")),
                            ),
                    )
                    .child(
                        Switch::new("sched-persist-vars")
                            .small()
                            .checked(self.persist_vars)
                            .accessibility_label(tr!("schedules.field_persist_vars"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.persist_vars = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(tr!("schedules.field_notify_failure")),
                    )
                    .child(
                        Switch::new("sched-notify-fail")
                            .small()
                            .checked(self.notify_failure)
                            .accessibility_label(tr!("schedules.field_notify_failure"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.notify_failure = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .when(
                self.notify_failure && !settings::current(cx).system_notifications,
                |v| {
                    v.child(
                        h_flex()
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .rounded(cx.theme().radius)
                            .bg(crate::ui::tint_bg(
                                cx.theme().secondary,
                                0.45,
                                cx.theme().background,
                                cx,
                            ))
                            .border_1()
                            .border_color(border.opacity(0.7))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("schedules.notifications_disabled_hint")),
                            )
                            .child(
                                Button::new("sched-enable-notifications")
                                    .ghost()
                                    .xsmall()
                                    .label(tr!("schedules.enable_notifications_btn"))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(SchedulesSheetEvent::OpenSettingsGeneral);
                                    })),
                            ),
                    )
                },
            )
            .when_some(self.form_error.clone(), |v, err| {
                v.child(div().text_xs().text_color(danger).child(err))
            })
            .child(
                h_flex()
                    .pt_2()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("sched-cancel")
                            .outline()
                            .small()
                            .label(tr!("schedules.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = SheetMode::List;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("sched-save")
                            .primary()
                            .small()
                            .label(tr!("schedules.save"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let _ = primary;
                                this.save_form(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_detail(&self, id: Ulid, cx: &mut Context<Self>) -> AnyElement {
        let Some(task) = self.state.read(cx).task(id).cloned() else {
            return self.render_list(cx);
        };
        let state = self.state.read(cx);
        let executing = state.is_executing(id);
        let next_ms = state.next_run(id);
        let now = now_ms();
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let success = cx.theme().success;
        let danger = cx.theme().danger;
        let primary = cx.theme().primary;

        let target_arg = match task.target {
            ScheduleTarget::Folder { folder_id } => {
                collections::collections(cx).path_label(folder_id)
            }
            ScheduleTarget::Request { saved_id } => saved_id.to_string(),
        };
        let env_name = task.environment_id.and_then(|env_id| {
            variables::variables(cx)
                .environments
                .iter()
                .find(|e| e.id == env_id)
                .map(|e| e.name.clone())
        });
        let cli_cmd = cli_run_command(&task, &target_arg, env_name.as_deref(), None, None);
        let cron_line = crontab_entry(&task, &target_arg, env_name.as_deref(), None, None);
        let plist = launchd_plist(&task, &target_arg, env_name.as_deref(), None, None);
        let schtasks =
            windows_schtasks_command(&task, &target_arg, env_name.as_deref(), None, None);
        let task_name_del = task.name.clone();

        let copy_row = |id_tag: &'static str, label: SharedString, value: String| {
            let value_for_copy = value.clone();
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(label))
                        .child(
                            Button::new(id_tag)
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Copy).size_3p5())
                                .accessibility_label(tr!("common.copy"))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        value_for_copy.clone(),
                                    ));
                                    cx.emit(SchedulesSheetEvent::Notify(tr!("schedules.copied")));
                                })),
                        ),
                )
                .child(
                    div()
                        .px_2()
                        .py_1p5()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().secondary.opacity(0.4))
                        .text_xs()
                        .font_family("JetBrains Mono NL")
                        .child(value),
                )
        };

        v_flex()
            .gap_3()
            .pb_4()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        Button::new("sched-detail-back")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::ChevronLeft).size_3p5())
                            .label(tr!("schedules.back"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = SheetMode::List;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sched-detail-toggle")
                            .small()
                            .checked(task.enabled)
                            .accessibility_label(task.name.clone())
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                let enabled = *checked;
                                this.state
                                    .update(cx, |s, cx| s.set_enabled(id, enabled, cx));
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(task.name.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .text_color(muted)
                            .child(trigger_summary(&task.trigger))
                            .child("\u{b7}")
                            .child(tr!("schedules.run_count_label", count = task.run_count))
                            .when(executing, |h| {
                                h.child("\u{b7}").child(
                                    div()
                                        .text_color(primary)
                                        .child(tr!("schedules.running_now")),
                                )
                            })
                            .when_some(next_ms.filter(|_| !executing), |h, next| {
                                h.child("\u{b7}").child(tr!(
                                    "schedules.next_run",
                                    time = format!(
                                        "{} ({})",
                                        format_local_ymd_hm(next),
                                        format_countdown(next, now)
                                    )
                                ))
                            }),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("sched-detail-run")
                            .primary()
                            .small()
                            .icon(Icon::new(IconName::Play).size_3p5())
                            .label(tr!("schedules.run_now"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.run_now(id, cx));
                            })),
                    )
                    .child(
                        Button::new("sched-detail-edit")
                            .outline()
                            .small()
                            .label(tr!("schedules.edit"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_edit(id, window, cx);
                            })),
                    )
                    .child(
                        Button::new("sched-detail-del")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Delete).size_3p5())
                            .accessibility_label(tr!("schedules.delete"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_delete(id, task_name_del.clone(), window, cx);
                            })),
                    ),
            )
            .child(div().h(px(1.)).bg(border))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(tr!("schedules.recent_runs")),
                    )
                    .when(task.recent_runs.is_empty(), |v| {
                        v.child(
                            div()
                                .py_3()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("schedules.recent_empty")),
                        )
                    })
                    .children(task.recent_runs.iter().enumerate().map(|(ix, run)| {
                        let hist_id = run.history_id;
                        let color = if run.succeeded { success } else { danger };
                        let status_text = run.status.map(|s| s.to_string()).unwrap_or_else(|| {
                            if run.succeeded {
                                "OK".to_string()
                            } else {
                                "ERR".to_string()
                            }
                        });
                        h_flex()
                            .id(("sched-hist-row", ix))
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(border.opacity(0.5))
                            .when(hist_id.is_some(), |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(cx.theme().list_hover))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if let Some(hid) = hist_id {
                                            cx.emit(SchedulesSheetEvent::OpenHistory(hid));
                                        }
                                    }))
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color)
                                    .child(status_text),
                            )
                            .child(div().flex_1().min_w_0().text_xs().truncate().child(format!(
                                "{} · {}ms",
                                format_local_ymd_hm(run.started_at_ms),
                                run.duration_ms
                            )))
                            .when_some(run.error.clone(), |h, err| {
                                h.child(
                                    div()
                                        .max_w(px(180.))
                                        .truncate()
                                        .text_xs()
                                        .text_color(danger)
                                        .child(err),
                                )
                            })
                    })),
            )
            .child(div().h(px(1.)).bg(border))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        Button::new("sched-export-toggle")
                            .ghost()
                            .small()
                            .icon(Icon::new(if self.export_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            }))
                            .label(tr!("schedules.export_title"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_open = !this.export_open;
                                cx.notify();
                            })),
                    )
                    .when(self.export_open, |v| {
                        v.child(copy_row(
                            "sched-copy-cli",
                            tr!("schedules.export_cli"),
                            cli_cmd,
                        ))
                        .child(match cron_line {
                            Some(line) => {
                                copy_row("sched-copy-cron", tr!("schedules.export_cron"), line)
                                    .into_any_element()
                            }
                            None => div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("schedules.export_once_na"))
                                .into_any_element(),
                        })
                        .child(copy_row(
                            "sched-copy-launchd",
                            tr!("schedules.export_launchd"),
                            plist,
                        ))
                        .child(copy_row(
                            "sched-copy-schtasks",
                            tr!("schedules.export_schtasks"),
                            schtasks,
                        ))
                    }),
            )
            .into_any_element()
    }
}

impl Render for SchedulesSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.mode {
            SheetMode::List => self.render_list(cx),
            SheetMode::Edit => self.render_form(cx),
            SheetMode::Detail(id) => self.render_detail(id, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SchedulesSheet, SchedulesSheetEvent, SchedulesState};
    use crate::state::settings;
    use getcat_core::model::{Ulid, now_ms};
    use getcat_core::schedule::{MisfirePolicy, ScheduleTarget, ScheduleTrigger, ScheduledTask};
    use gpui_kit::{AppContext as _, TestAppContext};
    use std::cell::Cell;
    use std::rc::Rc;

    fn sample_task(notify_on_failure: bool) -> ScheduledTask {
        ScheduledTask {
            id: Ulid::generate(),
            name: "Health check".to_string(),
            enabled: true,
            target: ScheduleTarget::Request {
                saved_id: Ulid::generate(),
            },
            environment_id: None,
            trigger: ScheduleTrigger::Interval { every_secs: 60 },
            misfire: MisfirePolicy::Skip,
            max_runs: None,
            run_count: 0,
            persist_var_changes: false,
            notify_on_failure,
            created_at_ms: now_ms(),
            last_run_at_ms: None,
            recent_runs: Vec::new(),
        }
    }

    #[gpui_kit::test]
    fn creating_schedule_prompts_to_enable_notifications_only_when_disabled(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            settings::install(cx, None);
        });
        let win = cx.add_empty_window();
        let prompts = Rc::new(Cell::new(0usize));
        let prompts_clone = prompts.clone();
        let sheet = win.update(|window, cx| {
            let state = cx.new(|_| SchedulesState::default());
            let sheet = cx.new(|cx| SchedulesSheet::new(state, window, cx));
            cx.subscribe(&sheet, move |_, ev: &SchedulesSheetEvent, _| {
                if matches!(ev, SchedulesSheetEvent::PromptEnableNotifications) {
                    prompts_clone.set(prompts_clone.get() + 1);
                }
            })
            .detach();
            sheet
        });

        // Default system_notifications is false -> creating enabled notify_on_failure task emits prompt.
        win.update(|_, cx| {
            assert!(!settings::current(cx).system_notifications);
            sheet.update(cx, |s, cx| s.commit_task(sample_task(true), false, cx));
        });
        win.run_until_parked();
        assert_eq!(prompts.get(), 1);

        // Editing an existing task does not re-prompt.
        win.update(|_, cx| {
            sheet.update(cx, |s, cx| s.commit_task(sample_task(true), true, cx));
        });
        win.run_until_parked();
        assert_eq!(prompts.get(), 1);

        // Creating with notify_on_failure=false does not prompt.
        win.update(|_, cx| {
            sheet.update(cx, |s, cx| s.commit_task(sample_task(false), false, cx));
        });
        win.run_until_parked();
        assert_eq!(prompts.get(), 1);

        // Once system_notifications is enabled, creating a new task does not prompt.
        win.update(|_, cx| {
            settings::update(cx, |s| s.system_notifications = true);
            sheet.update(cx, |s, cx| s.commit_task(sample_task(true), false, cx));
        });
        win.run_until_parked();
        assert_eq!(prompts.get(), 1);
    }
}
