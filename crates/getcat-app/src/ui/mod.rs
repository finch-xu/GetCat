//! UI 公共小工具：颜色映射与数字格式化。

pub mod auth_editor;
pub mod body_view;
pub mod client_certs_editor;
pub mod code_sheet;
pub mod command_palette;
pub mod compare_sheet;
pub mod cookies_sheet;
pub mod curl_sheet;
pub mod data_directory;
pub mod diag_view;
pub mod dns_editor;
pub mod dock_renderer;
pub mod folder_settings_sheet;
pub mod git_drawer;
pub mod global_headers_sheet;
pub mod grpc_view;
pub mod import_sheet;
pub mod kind_menu;
pub mod kv_table;
pub mod llm_inspector;
pub mod mcp_server_sheet;
pub mod mcp_view;
pub mod mock_proxy_sheet;
pub mod mqtt_view;
pub mod network_editors;
pub mod ops_table;
pub mod request_options;
pub mod request_pane;
pub mod response_filter;
pub mod response_info;
pub mod response_pane;
pub mod result_viewer;
pub mod runner_sheet;
pub mod schedules_sheet;
pub mod selectable_lines;
pub mod settings_dialog;
pub mod sidebar;
pub mod socketio_view;
pub mod storage_view;
pub mod stun_turn_view;
pub mod tab_strip;
pub mod templates_panel;
pub mod text;
pub mod third_party;
pub mod timeline_view;
pub mod tool_rail;
pub mod url_bar;
pub mod variables_sheet;
pub mod webrtc_view;
pub mod workspace_dialog;
pub mod workspace_overview;
pub mod ws_view;

use std::rc::Rc;
use std::time::Duration;

use getcat_core::model::{RenderMode, RequestBadge, utc_second_label, utc_ymd};
use gpui_kit::base::{
    MotionStatus, ResizablePanelGroup, ResizeHandleContext, ResizeHandleState, Transition,
    TransitionId, spring, transition, transition_with_status,
};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, IconNamed as _, Sizable,
    button::Button,
    menu::{DropdownMenu as _, PopupMenuItem},
    resolve_icon_path,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, Axis, Context, Div, Easing, ElementId, FontWeight, Hsla, IntoElement,
    ParentElement as _, Pixels, SharedString, Styled as _, Svg, TimedTransformation,
    Transformation, Window, deferred, div, px, svg,
};

use crate::i18n::tr;

use crate::theme::palette;

fn omitted_history(count: usize, cx: &App) -> Option<Div> {
    (count > 0).then(|| {
        div()
            .text_xs()
            .text_color(cx.theme().warning)
            .child(tr!("common.history_omitted", count = count.to_string()))
    })
}

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 及以上用 {:.1} 会显示成 "1024.0"：继续进到下一单位
    while value >= 1023.95 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn format_duration(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    let rounded = ms.round();
    if rounded < 1000.0 {
        format!("{} ms", rounded.max(1.0) as u64)
    } else {
        format!("{:.2} s", ms / 1000.0)
    }
}

/// Elapsed time of a running item: `3.2s`, `42s`, `05:18`, `1:02:03`.
pub fn format_elapsed_clock(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 10 {
        format!("{:.1}s", d.as_secs_f64())
    } else if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{}:{:02}:{:02}", secs / 3600, secs % 3600 / 60, secs % 60)
    }
}

/// Elapsed threshold where live tickers relax from 10 Hz (`100ms`) to 1 Hz (`1000ms`)
/// and live elapsed labels switch from sub-second precision to whole seconds.
pub const ELAPSED_SLOW_THRESHOLD: Duration = Duration::from_secs(10);

/// Fast ticker interval while elapsed < [`ELAPSED_SLOW_THRESHOLD`] in default render mode.
pub const ELAPSED_TICK_FAST: Duration = Duration::from_millis(100);

/// Slow ticker interval once elapsed >= [`ELAPSED_SLOW_THRESHOLD`] in default render mode.
pub const ELAPSED_TICK_SLOW: Duration = Duration::from_secs(1);

/// Fast ticker interval in quality render mode (~60 Hz).
pub const ELAPSED_TICK_QUALITY_FAST: Duration = Duration::from_millis(16);

/// Slow ticker interval in quality render mode (10 Hz, keeping hundredth-second precision).
pub const ELAPSED_TICK_QUALITY_SLOW: Duration = Duration::from_millis(100);

/// Adaptive sleep interval for live in-flight elapsed tickers in the given [`RenderMode`].
pub fn elapsed_tick_interval_for(elapsed: Duration, mode: RenderMode) -> Duration {
    match mode {
        RenderMode::Default => {
            if elapsed < ELAPSED_SLOW_THRESHOLD {
                ELAPSED_TICK_FAST
            } else {
                ELAPSED_TICK_SLOW
            }
        }
        RenderMode::Quality => {
            if elapsed < ELAPSED_SLOW_THRESHOLD {
                ELAPSED_TICK_QUALITY_FAST
            } else {
                ELAPSED_TICK_QUALITY_SLOW
            }
        }
    }
}

/// Formats live elapsed time for the active [`RenderMode`]: `Default` keeps sub-second
/// precision under 10 s (`312 ms`, `3.25 s`) and switches to whole-second clock format (`10s`,
/// `01:05`, `1:02:03`) at 10 s+; `Quality` preserves sub-second precision past 10 s to match
/// its higher ticker cadence.
pub fn format_live_elapsed_for(d: Duration, mode: RenderMode) -> String {
    match mode {
        RenderMode::Default => {
            if d < ELAPSED_SLOW_THRESHOLD {
                format_duration(d)
            } else {
                format_elapsed_clock(d)
            }
        }
        RenderMode::Quality => format_duration(d),
    }
}

/// Frame-rate cap for scene-level loading spinners in [`RenderMode::Default`].
/// 30 FPS divides both 60 Hz and 120 Hz displays evenly while halving Metal wakeups during
/// active requests and SSE streams.
pub const SPINNER_DEFAULT_MAX_FPS: f32 = 30.0;

/// Maximum frame rate for [`animated_spinner`] under the given [`RenderMode`], or `None` when
/// uncapped (native display refresh rate).
pub(crate) fn spinner_max_fps(mode: RenderMode) -> Option<f32> {
    match mode {
        RenderMode::Default => Some(SPINNER_DEFAULT_MAX_FPS),
        RenderMode::Quality => None,
    }
}

/// Scene-level loading spinner matching `Spinner::new().xsmall()` size & icon, driven by
/// GPUI's `Svg::with_timed_transformation` so it advances in the scene without triggering
/// `Window::draw()`. Caps at 30 FPS in `RenderMode::Default` and runs uncapped (native
/// display refresh rate) in `RenderMode::Quality`. Automatically stops under `reduce_motion`.
pub(crate) fn animated_spinner(cx: &App) -> Svg {
    let mut spin =
        TimedTransformation::rotation(Duration::from_millis(800), Transformation::default())
            .with_easing(Easing::EaseInOut);
    if let Some(fps) = spinner_max_fps(crate::state::settings::current(cx).render_mode) {
        spin = spin.with_max_fps(fps);
    }
    svg()
        .flex_shrink_0()
        .size_3()
        .text_color(cx.theme().foreground)
        .path(resolve_icon_path(IconName::Loader.path(), cx))
        .with_timed_transformation(spin)
}

/// Normalized motion state for edge-anchored drawers supporting enter, exit,
/// and mid-flight reversal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DrawerMotion {
    pub should_render: bool,
    pub progress: f32,
    pub exiting: bool,
}

/// Samples enter/exit motion for a drawer using the active theme's
/// [`MotionTokens`](gpui_kit::component::theme::MotionTokens) and [`RenderMode`].
///
/// - In `RenderMode::Default`, uses `transition_with_status` with `duration_normal` /
///   `easing_enter` for opening and `duration_fast` / `easing_exit` for closing. Using
///   `transition_with_status` instead of `Presence` preserves the active easing policy across
///   mid-flight reversals so asymmetric enter/exit curves stay continuous.
/// - In `RenderMode::Quality`, uses a critically damped normalized `spring` derived
///   from `motion.spring_move` so repeated toggles preserve velocity and reverse smoothly.
///
/// Both primitives automatically honor `cx.reduce_motion()`.
pub(crate) fn drawer_presence(
    id: impl Into<TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> DrawerMotion {
    let motion = cx.theme().motion_tokens().clone();
    match crate::state::settings::current(cx).render_mode {
        RenderMode::Default => {
            let policy = if open {
                Transition::new(motion.duration_normal).easing(motion.easing_enter.clone())
            } else {
                Transition::new(motion.duration_fast).easing(motion.easing_exit.clone())
            };
            let sample = transition_with_status(
                id,
                if open { 1.0_f32 } else { 0.0_f32 },
                policy,
                window,
                cx,
            );
            let progress = sample.value.clamp(0.0, 1.0);
            let running = matches!(sample.status, MotionStatus::Delayed | MotionStatus::Running);
            DrawerMotion {
                should_render: open || progress != 0.0 || running,
                progress,
                exiting: !open && (progress != 0.0 || running),
            }
        }
        RenderMode::Quality => {
            // `spring_move` defaults to pixel-scale epsilon (0.1) and slight bounce (0.85);
            // override to critically damped normalized units for edge-anchored drawers.
            let policy = motion.spring_move.with_damping(1.0).with_epsilon(0.002);
            let target = if open { 1.0_f32 } else { 0.0_f32 };
            let progress = spring(id, target, policy, window, cx);
            let should_render = open || progress != 0.0;
            let exiting = !open && progress != 0.0;
            DrawerMotion {
                should_render,
                progress: progress.clamp(0.0, 1.0),
                exiting,
            }
        }
    }
}

/// Samples normalized `0.0..=1.0` progress for collapsible sections using
/// [`MotionTokens`](gpui_kit::component::theme::MotionTokens) and [`RenderMode`].
///
/// - In `RenderMode::Default`, uses `transition` with `duration_fast` and `easing_move`.
/// - In `RenderMode::Quality`, uses `spring` with `spring_control`.
pub(crate) fn reveal_progress(
    id: impl Into<TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let motion = cx.theme().motion_tokens().clone();
    let target = if open { 1.0_f32 } else { 0.0_f32 };
    match crate::state::settings::current(cx).render_mode {
        RenderMode::Default => transition(
            id,
            target,
            Transition::new(motion.duration_fast).easing(motion.easing_move.clone()),
            window,
            cx,
        )
        .clamp(0.0, 1.0),
        RenderMode::Quality => {
            spring(id, target, motion.spring_control, window, cx).clamp(0.0, 1.0)
        }
    }
}

/// Last-run time of a history row: a compact label (`just now`, `5m`, `3h`, `2d`, `12-03`,
/// `2025-12-03`) and the exact UTC time for the tooltip.
pub fn format_history_time(timestamp_ms: i64, now_ms: i64) -> (SharedString, SharedString) {
    const MIN: i64 = 60_000;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    let diff = now_ms.saturating_sub(timestamp_ms);
    let compact: SharedString = if diff < MIN {
        tr!("sidebar.history.time_just_now")
    } else if diff < HOUR {
        tr!("sidebar.history.time_mins", n = diff / MIN)
    } else if diff < DAY {
        tr!("sidebar.history.time_hours", n = diff / HOUR)
    } else if diff < 7 * DAY {
        tr!("sidebar.history.time_days", n = diff / DAY)
    } else {
        match (utc_ymd(timestamp_ms), utc_ymd(now_ms)) {
            (Some((y, m, d)), Some((now_y, _, _))) if y == now_y => format!("{m:02}-{d:02}").into(),
            (Some((y, m, d)), _) => format!("{y:04}-{m:02}-{d:02}").into(),
            _ => SharedString::default(),
        }
    };
    let full = utc_second_label(timestamp_ms).unwrap_or_default().into();
    (compact, full)
}

/// 压在窗口底上的卡片：请求、响应与侧栏面板都用它，圆角取主题的 `radius_lg`。
/// 内容自己负责滚动；这里只裁圆角。
pub fn card(cx: &App) -> Div {
    div()
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .rounded(cx.theme().radius_lg)
        .overflow_hidden()
}

/// Resizable split between floating cards: leaves the gap completely clean at rest (Style A),
/// and smoothly reveals a centered rounded grab pill on hover, press, or drag.
///
/// Returning `Some(...)` even when `Idle` is essential: returning `None` falls back to
/// `gpui-base`'s built-in 1 px full-height border line.
pub fn card_gap_resizable(id: impl Into<ElementId>, axis: Axis) -> ResizablePanelGroup {
    let group = match axis {
        Axis::Horizontal => gpui_kit::base::h_resizable(id),
        Axis::Vertical => gpui_kit::base::v_resizable(id),
    };
    group.with_handle_appearance(Rc::new(|handle, window, cx| {
        Some(render_card_gap_handle(handle, window, cx))
    }))
}

fn render_card_gap_handle(
    handle: &ResizeHandleContext,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    const INDICATOR_THICKNESS: Pixels = px(3.);
    let axis = handle.axis();
    let (target_length, target_opacity) = match handle.state() {
        ResizeHandleState::Idle => (px(0.), 0.),
        ResizeHandleState::Hovered => (px(20.), 0.35),
        ResizeHandleState::Pressed => (px(28.), 0.6),
        ResizeHandleState::Dragging => (px(44.), 0.9),
    };
    let motion = cx.theme().motion_tokens();
    let policy = Transition::new(motion.duration_fast).easing(motion.easing_move.clone());
    let length = transition(
        "card-gap-handle-length",
        target_length,
        policy.clone(),
        window,
        cx,
    );
    let opacity = transition(
        "card-gap-handle-opacity",
        target_opacity,
        policy,
        window,
        cx,
    )
    .clamp(0., 1.);

    div()
        .flex_none()
        .flex()
        .map(|band| match axis {
            Axis::Horizontal => band.w(px(1.)).h_full().items_center(),
            Axis::Vertical => band.h(px(1.)).w_full().items_start().justify_center(),
        })
        .when(length > px(0.5), |band| {
            let pill = div()
                .flex_none()
                .rounded_full()
                .bg(cx.theme().muted_foreground)
                .opacity(opacity)
                .map(|p| match axis {
                    Axis::Horizontal => p
                        .w(INDICATOR_THICKNESS)
                        .h(length)
                        .ml((INDICATOR_THICKNESS - px(1.)) * -0.5),
                    Axis::Vertical => p
                        .h(INDICATOR_THICKNESS)
                        .w(length)
                        .mt((INDICATOR_THICKNESS - px(1.)) * -0.5),
                });
            band.child(match handle.edge() {
                Some(_) => deferred(pill).into_any_element(),
                None => pill.into_any_element(),
            })
        })
        .into_any_element()
}

/// 发送时 logo 晃一下的总时长。
pub const LOGO_WIGGLE_DURATION: Duration = Duration::from_millis(600);

/// logo 晃动在进度 `delta`（0..=1）处的水平位移（px）：振幅 3 px、指数衰减的两个来回，
/// 起止都是 0——停下来时正好回到原位，不会「跳」一下。
pub fn logo_wiggle_offset(delta: f32) -> f32 {
    const AMPLITUDE: f32 = 3.;
    AMPLITUDE * (-4. * delta).exp() * (delta * 4. * std::f32::consts::PI).sin()
}

/// HTTP 方法的语义色，取自产品 token 层（见 [`crate::theme::Palette`]）。
#[cfg(test)]
pub fn method_color(method: getcat_core::model::Method, cx: &App) -> Hsla {
    badge_color(RequestBadge::Method(method), cx)
}

/// Text color of a request badge (method, WS or MCP).
pub fn badge_color(badge: RequestBadge, cx: &App) -> Hsla {
    palette(cx).badge(badge)
}

/// WS and MCP badges sit on a light tint of their own color so they read as a different kind
/// of request; HTTP methods stay plain text.
/// Semantic status tone used by [`status_indicator`] so shape/icon can reinforce color
/// when the OS "Differentiate Without Color" accessibility option is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    Success,
    Info,
    Warning,
    Danger,
    Muted,
}

/// Renders a compact status indicator.
///
/// Uses a simple colored dot normally, and switches to distinct icons/shapes when
/// `differentiate_without_color` is enabled so status is never conveyed by hue alone.
pub fn status_indicator(tone: StatusTone, color: Hsla, cx: &App) -> AnyElement {
    if !crate::accessibility::state(cx).differentiate_without_color {
        return div()
            .size_1p5()
            .flex_none()
            .rounded_full()
            .bg(color)
            .into_any_element();
    }
    match tone {
        StatusTone::Success => Icon::new(IconName::Check)
            .size_3()
            .text_color(color)
            .flex_none()
            .into_any_element(),
        StatusTone::Danger => Icon::new(IconName::Close)
            .size_3()
            .text_color(color)
            .flex_none()
            .into_any_element(),
        StatusTone::Warning => Icon::new(IconName::TriangleAlert)
            .size_3()
            .text_color(color)
            .flex_none()
            .into_any_element(),
        StatusTone::Info => Icon::new(IconName::Info)
            .size_3()
            .text_color(color)
            .flex_none()
            .into_any_element(),
        StatusTone::Muted => div()
            .size_2()
            .flex_none()
            .border_1()
            .border_color(color)
            .rounded(px(2.))
            .into_any_element(),
    }
}

/// Returns a tinted background color, flattening alpha over `base` into an opaque color
/// when the OS "Reduce Transparency" accessibility option is active.
pub fn tint_bg(tint: Hsla, alpha: f32, base: Hsla, cx: &App) -> Hsla {
    let translucent = tint.opacity(alpha);
    if crate::accessibility::state(cx).reduce_transparency {
        crate::theme::composite_over(translucent, base)
    } else {
        translucent
    }
}

/// Maps an HTTP status code to its semantic [`StatusTone`].
pub fn status_tone(status: u16) -> StatusTone {
    match status {
        200..=299 => StatusTone::Success,
        300..=399 => StatusTone::Info,
        400..=499 => StatusTone::Warning,
        500..=599 => StatusTone::Danger,
        _ => StatusTone::Muted,
    }
}

pub fn badge_chip_bg(badge: RequestBadge, cx: &App) -> Option<Hsla> {
    match badge {
        RequestBadge::Method(_) => None,
        other => Some(tint_bg(
            badge_color(other, cx),
            0.12,
            cx.theme().background,
            cx,
        )),
    }
}

/// 状态码的语义色；范围外的状态码退回 muted。
pub fn status_color(status: u16, cx: &App) -> Hsla {
    palette(cx)
        .status(status)
        .unwrap_or(cx.theme().muted_foreground)
}

/// Muted semibold section heading shared across request, auth, folder settings, and diagnostics views.
pub(crate) fn section_label(text: SharedString, cx: &App) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// 发送快捷键的显示文字，读取当前生效的快捷键绑定。
/// 是按键符号不是文案，不走 i18n；用户显式解绑时返回 `None`。
pub(crate) fn send_shortcut_label(cx: &gpui_kit::App) -> Option<gpui_kit::SharedString> {
    crate::shortcuts::display_for_id("send_request", cx)
}

/// Renders the script snippets dropdown button shared by the request Scripts tab and folder settings.
pub(crate) fn snippets_dropdown_button<T: 'static>(
    id: &'static str,
    phase: crate::state::request_tab::ScriptPhase,
    on_pick: impl Fn(&mut T, &'static str, &mut Window, &mut Context<T>) + Clone + 'static,
    cx: &Context<T>,
) -> impl IntoElement {
    let me = cx.entity().downgrade();
    Button::new(id)
        .outline()
        .small()
        .icon(IconName::Plus)
        .label(tr!("scripts.snippets"))
        .dropdown_caret(true)
        .accessibility_label(tr!("scripts.snippets_aria"))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            for snippet in crate::script_snippets::snippets_for(phase) {
                let me = me.clone();
                let on_pick = on_pick.clone();
                let code = snippet.code;
                menu = menu.item(PopupMenuItem::new(snippet.label()).on_click(
                    move |_, window, cx| {
                        if let Some(me) = me.upgrade() {
                            me.update(cx, |this, cx| on_pick(this, code, window, cx));
                        }
                    },
                ));
            }
            menu
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::model::Method;
    use gpui_kit::TestAppContext;
    use gpui_kit::component::{Theme, ThemeMode};
    use std::time::Duration;

    #[test]
    fn elapsed_clock_formats() {
        assert_eq!(format_elapsed_clock(Duration::from_millis(3200)), "3.2s");
        assert_eq!(format_elapsed_clock(Duration::from_secs(42)), "42s");
        assert_eq!(format_elapsed_clock(Duration::from_secs(318)), "05:18");
        assert_eq!(format_elapsed_clock(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn live_elapsed_and_tick_interval_match_resolution() {
        assert_eq!(
            format_live_elapsed_for(Duration::from_millis(312), RenderMode::Default),
            "312 ms"
        );
        assert_eq!(
            format_live_elapsed_for(Duration::from_millis(3250), RenderMode::Default),
            "3.25 s"
        );
        assert_eq!(
            format_live_elapsed_for(Duration::from_secs(10), RenderMode::Default),
            "10s"
        );
        assert_eq!(
            format_live_elapsed_for(Duration::from_secs(42), RenderMode::Default),
            "42s"
        );
        assert_eq!(
            format_live_elapsed_for(Duration::from_secs(318), RenderMode::Default),
            "05:18"
        );
        assert_eq!(
            format_live_elapsed_for(Duration::from_secs(3723), RenderMode::Default),
            "1:02:03"
        );

        assert_eq!(
            elapsed_tick_interval_for(Duration::from_millis(0), RenderMode::Default),
            ELAPSED_TICK_FAST
        );
        assert_eq!(
            elapsed_tick_interval_for(Duration::from_millis(9_999), RenderMode::Default),
            ELAPSED_TICK_FAST
        );
        assert_eq!(
            elapsed_tick_interval_for(Duration::from_secs(10), RenderMode::Default),
            ELAPSED_TICK_SLOW
        );
        assert_eq!(
            elapsed_tick_interval_for(Duration::from_secs(120), RenderMode::Default),
            ELAPSED_TICK_SLOW
        );
        assert_eq!(
            elapsed_tick_interval_for(Duration::from_millis(0), RenderMode::Quality),
            ELAPSED_TICK_QUALITY_FAST
        );
        assert_eq!(
            elapsed_tick_interval_for(Duration::from_secs(10), RenderMode::Quality),
            ELAPSED_TICK_QUALITY_SLOW
        );
        assert_eq!(
            format_live_elapsed_for(Duration::from_secs(42), RenderMode::Default),
            "42s"
        );
        assert_eq!(
            format_live_elapsed_for(Duration::from_secs(42), RenderMode::Quality),
            "42.00 s"
        );
    }

    #[test]
    fn spinner_fps_is_capped_in_default_mode_and_uncapped_in_quality_mode() {
        assert_eq!(
            spinner_max_fps(RenderMode::Default),
            Some(SPINNER_DEFAULT_MAX_FPS)
        );
        assert!((24.0..=30.0).contains(&SPINNER_DEFAULT_MAX_FPS));
        assert_eq!(spinner_max_fps(RenderMode::Quality), None);
    }

    #[gpui_kit::test]
    fn animated_spinner_in_quality_mode_uses_scene_animation_without_rerendering(
        cx: &mut TestAppContext,
    ) {
        use std::cell::Cell;

        struct QualitySpinnerHost {
            renders: Rc<Cell<usize>>,
        }

        impl gpui_kit::Render for QualitySpinnerHost {
            fn render(
                &mut self,
                _: &mut gpui_kit::Window,
                cx: &mut gpui_kit::Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                self.renders.set(self.renders.get() + 1);
                div().child(animated_spinner(cx))
            }
        }

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::state::settings::install(
                cx,
                Some(getcat_core::model::AppSettings {
                    render_mode: RenderMode::Quality,
                    ..Default::default()
                }),
            );
        });

        let renders = Rc::new(Cell::new(0));
        let (_, visual_cx) = cx.add_window_view({
            let renders = renders.clone();
            move |_, _| QualitySpinnerHost { renders }
        });
        visual_cx.run_until_parked();
        let before = renders.get();
        assert!(before >= 1);

        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(200));
        let frames = visual_cx.update(|window, cx| window.simulate_next_frame(cx));
        assert_eq!(frames, 0);
        assert_eq!(renders.get(), before);
    }

    #[gpui_kit::test]
    fn animated_spinner_uses_scene_animation_without_rerendering(cx: &mut TestAppContext) {
        use std::cell::Cell;

        struct SpinnerHost {
            renders: Rc<Cell<usize>>,
        }

        impl gpui_kit::Render for SpinnerHost {
            fn render(
                &mut self,
                _: &mut gpui_kit::Window,
                cx: &mut gpui_kit::Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                self.renders.set(self.renders.get() + 1);
                div().child(animated_spinner(cx))
            }
        }

        cx.update(|cx| {
            gpui_kit::init(cx);
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                Theme::change(mode, None, cx);
                let mut sp = animated_spinner(cx);
                assert_eq!(sp.style().text.color, Some(cx.theme().foreground));
            }
        });

        let renders = Rc::new(Cell::new(0));
        let (_, visual_cx) = cx.add_window_view({
            let renders = renders.clone();
            move |_, _| SpinnerHost { renders }
        });
        visual_cx.run_until_parked();
        let before = renders.get();
        assert!(before >= 1);

        // Scene-level `Svg::with_timed_transformation` must not request animation frames or
        // re-render the host view.
        visual_cx
            .executor()
            .advance_clock(Duration::from_millis(200));
        let frames = visual_cx.update(|window, cx| window.simulate_next_frame(cx));
        assert_eq!(frames, 0);
        assert_eq!(renders.get(), before);

        // With reduced motion enabled, no animation frames are scheduled.
        visual_cx.update(|window, cx| {
            cx.set_reduce_motion(true);
            window.refresh();
        });
        visual_cx.run_until_parked();
        let reduced_frames = visual_cx.update(|window, cx| window.simulate_next_frame(cx));
        assert_eq!(reduced_frames, 0);
    }

    #[gpui_kit::test]
    fn drawer_presence_default_lifecycle_and_reversal(cx: &mut TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        struct Host {
            open: bool,
            last: Rc<Cell<DrawerMotion>>,
        }

        impl gpui_kit::Render for Host {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let m = drawer_presence("test-drawer", self.open, window, cx);
                self.last.set(m);
                div()
            }
        }

        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let last = Rc::new(Cell::new(DrawerMotion {
            should_render: false,
            progress: 0.0,
            exiting: false,
        }));
        let (view, cx) = cx.add_window_view({
            let last = last.clone();
            move |_, _| Host { open: false, last }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!last.get().should_render);
        assert!(!last.get().exiting);

        // Open: starts entering.
        view.update(cx, |h, cx| {
            h.open = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let start_enter = last.get();
        assert!(start_enter.should_render);
        assert!(!start_enter.exiting);

        // Advance partway through enter (duration_normal = 180 ms).
        cx.executor().advance_clock(Duration::from_millis(60));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let mid_enter = last.get();
        assert!(mid_enter.progress > 0.0 && mid_enter.progress < 1.0);

        // Settle open.
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let open_settled = last.get();
        assert!(open_settled.should_render);
        assert!((open_settled.progress - 1.0).abs() < 0.001);
        assert!(!open_settled.exiting);

        // Close: enters exiting phase while remaining mounted.
        view.update(cx, |h, cx| {
            h.open = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.executor().advance_clock(Duration::from_millis(40));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let mid_exit = last.get();
        assert!(mid_exit.should_render);
        assert!(mid_exit.exiting);
        assert!(mid_exit.progress > 0.0 && mid_exit.progress < 1.0);

        // Reverse mid-exit: progress stays continuous and resumes entering.
        view.update(cx, |h, cx| {
            h.open = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let reversed = last.get();
        assert!(reversed.should_render);
        assert!(!reversed.exiting);
        assert!((reversed.progress - mid_exit.progress).abs() < 0.05);

        // Close and let exit finish (duration_fast = 120 ms).
        view.update(cx, |h, cx| {
            h.open = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let closed = last.get();
        assert!(!closed.should_render);
        assert!(!closed.exiting);
        assert_eq!(closed.progress, 0.0);
    }

    #[gpui_kit::test]
    fn drawer_presence_quality_spring_and_reduce_motion(cx: &mut TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        struct Host {
            open: bool,
            last: Rc<Cell<DrawerMotion>>,
            reveal: Rc<Cell<f32>>,
        }

        impl gpui_kit::Render for Host {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let m = drawer_presence("test-spring-drawer", self.open, window, cx);
                let r = reveal_progress("test-spring-reveal", self.open, window, cx);
                self.last.set(m);
                self.reveal.set(r);
                div()
            }
        }

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::state::settings::install(
                cx,
                Some(getcat_core::model::AppSettings {
                    render_mode: RenderMode::Quality,
                    ..Default::default()
                }),
            );
        });
        let last = Rc::new(Cell::new(DrawerMotion {
            should_render: false,
            progress: 0.0,
            exiting: false,
        }));
        let reveal = Rc::new(Cell::new(0.0));
        let (view, cx) = cx.add_window_view({
            let last = last.clone();
            let reveal = reveal.clone();
            move |_, _| Host {
                open: false,
                last,
                reveal,
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!last.get().should_render);
        assert_eq!(reveal.get(), 0.0);

        // Open and step the spring forward in frame-sized increments.
        view.update(cx, |h, cx| {
            h.open = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.executor().advance_clock(Duration::from_millis(48));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let mid = last.get();
        assert!(mid.should_render);
        assert!(mid.progress > 0.0 && mid.progress < 1.0);
        assert!(reveal.get() > 0.0 && reveal.get() < 1.0);

        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert!((last.get().progress - 1.0).abs() < 0.005);
        assert!((reveal.get() - 1.0).abs() < 0.005);

        // Close and confirm exit stays mounted until settled, then unmounts.
        view.update(cx, |h, cx| {
            h.open = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.executor().advance_clock(Duration::from_millis(48));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(last.get().should_render);
        assert!(last.get().exiting);

        for _ in 0..12 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert!(!last.get().should_render);
        assert!(!last.get().exiting);
        assert_eq!(last.get().progress, 0.0);
        assert_eq!(reveal.get(), 0.0);

        // Drain callbacks queued by earlier spring frames before checking reduced motion.
        let _ = cx.update(|window, cx| window.simulate_next_frame(cx));

        // Reduced motion snaps immediately and schedules no extra animation frames.
        cx.update(|window, cx| {
            cx.set_reduce_motion(true);
            window.refresh();
        });
        view.update(cx, |h, cx| {
            h.open = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(last.get().should_render);
        assert_eq!(last.get().progress, 1.0);
        assert_eq!(reveal.get(), 1.0);
        assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
    }

    #[test]
    fn history_time_labels() {
        let _lock = crate::i18n::locale_test_lock();
        rust_i18n::set_locale("en");
        let now: i64 = 1_700_000_000_000; // 2023-11-14 UTC
        let (label, full) = format_history_time(now - 30_000, now);
        assert_eq!(label.as_ref(), "just now");
        assert!(full.ends_with("UTC"));
        assert_eq!(format_history_time(now - 5 * 60_000, now).0.as_ref(), "5m");
        assert_eq!(
            format_history_time(now - 3 * 3_600_000, now).0.as_ref(),
            "3h"
        );
        assert_eq!(
            format_history_time(now - 2 * 86_400_000, now).0.as_ref(),
            "2d"
        );
        assert_eq!(
            format_history_time(now - 10 * 86_400_000, now).0.as_ref(),
            "11-04"
        );
        assert_eq!(
            format_history_time(now - 400 * 86_400_000, now).0.as_ref(),
            "2022-10-10"
        );
    }

    fn hex(color: Hsla) -> u32 {
        let rgba = gpui_kit::Rgba::from(color);
        let to8 = |v: f32| (v * 255.0).round() as u32;
        (to8(rgba.r) << 16) | (to8(rgba.g) << 8) | to8(rgba.b)
    }

    /// 方法名在侧栏是 11px 粗体，直接复用语义色只有 2.9–4.2:1；
    /// 这组值在浅色的白 / 面板 / 侧栏 / 选中行四种底色上都 ≥ 4.8:1。
    #[gpui_kit::test]
    fn method_colors_use_the_dedicated_light_palette(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);

            assert_eq!(hex(method_color(Method::Get, cx)), 0x007762);
            assert_eq!(hex(method_color(Method::Post, cx)), 0x925d0c);
            assert_eq!(hex(method_color(Method::Put, cx)), 0x226ea2);
            assert_eq!(hex(method_color(Method::Patch, cx)), 0x6d5ea6);
            assert_eq!(hex(method_color(Method::Delete, cx)), 0xb74131);
            assert_eq!(hex(method_color(Method::Head, cx)), 0x5e6a77);
            assert_eq!(hex(method_color(Method::Options, cx)), 0x5e6a77);
        });
    }

    #[gpui_kit::test]
    fn method_colors_use_the_dedicated_dark_palette(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            assert_eq!(hex(method_color(Method::Get, cx)), 0x4bb39a);
            assert_eq!(hex(method_color(Method::Post, cx)), 0xd7a042);
            assert_eq!(hex(method_color(Method::Put, cx)), 0x6fa8d4);
            assert_eq!(hex(method_color(Method::Patch, cx)), 0xa596d8);
            assert_eq!(hex(method_color(Method::Delete, cx)), 0xe77968);
            assert_eq!(hex(method_color(Method::Head, cx)), 0x8f9aa3);
        });
    }

    /// 状态码 chip 的文字压在同色 16% 底上，比方法色还需要再深一档。
    #[gpui_kit::test]
    fn status_colors_are_readable_on_their_own_tint(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);

            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(status_color(200, cx)), 0x007460);
            assert_eq!(hex(status_color(204, cx)), 0x007460);
            assert_eq!(hex(status_color(302, cx)), 0x67599f);
            assert_eq!(hex(status_color(404, cx)), 0x8a5600);
            assert_eq!(hex(status_color(500, cx)), 0xaf3829);

            Theme::change(ThemeMode::Dark, None, cx);
            assert_eq!(hex(status_color(200, cx)), 0x6ccbb2);
            assert_eq!(hex(status_color(302, cx)), 0xb5a8e0);
            assert_eq!(hex(status_color(404, cx)), 0xe0ad50);
            assert_eq!(hex(status_color(500, cx)), 0xe58474);
        });
    }

    /// 范围外的状态码（如 HTTP/0.9 或异常值）不给语义色。
    #[gpui_kit::test]
    fn status_color_outside_known_ranges_falls_back_to_muted(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(status_color(100, cx), cx.theme().muted_foreground);
            assert_eq!(status_color(600, cx), cx.theme().muted_foreground);
        });
    }

    /// WCAG 2.1 相对亮度。
    fn relative_luminance(color: Hsla) -> f32 {
        let rgba = gpui_kit::Rgba::from(color);
        let channel = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(rgba.r) + 0.7152 * channel(rgba.g) + 0.0722 * channel(rgba.b)
    }

    fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// 选中标签取卡片面，从窗口底（标签栏底色）上浮起来，2026-10 重设计后不再有顶部
    /// 主题色指示条，层次全靠这两层底色的亮度差。方法角标压在卡片面上，可读性要一并
    /// 钉住：调色时任何一支方法色跌破 4.8:1，或两层底色拉不开，这条就会红。
    #[gpui_kit::test]
    fn method_colors_stay_readable_on_the_active_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);

            for scheme in getcat_core::model::ColorScheme::ALL {
                crate::theme::apply_color_scheme(scheme, cx);
                for (label, mode) in [("浅色", ThemeMode::Light), ("深色", ThemeMode::Dark)] {
                    Theme::change(mode, None, cx);
                    let active: Hsla = *cx.theme().tokens.tab_active;
                    for method in Method::ALL {
                        let ratio = contrast_ratio(method_color(method, cx), active);
                        assert!(
                            ratio >= 4.8,
                            "{scheme:?} {label}下 {} 在选中标签底色上只有 {ratio:.2}:1",
                            method.as_str()
                        );
                    }
                    // 选中与未选中要一眼分得出，否则这次调色就白改了
                    let ratio = contrast_ratio(active, *cx.theme().tokens.tab_bar);
                    assert!(
                        ratio >= 1.08,
                        "{scheme:?} {label}下选中标签与标签栏底色只差 {ratio:.3}:1，看不出哪个是当前标签"
                    );
                }
            }
        });
    }

    #[gpui_kit::test]
    fn badge_colors_cover_ws_and_mcp(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(badge_color(RequestBadge::WebSocket, cx)), 0x0b6b8f);
            assert_eq!(hex(badge_color(RequestBadge::Mcp, cx)), 0x7a4fc4);
            assert_eq!(hex(badge_color(RequestBadge::Diagnostics, cx)), 0xa23b6c);
            assert_eq!(hex(badge_color(RequestBadge::Grpc, cx)), 0x0a6c64);
            assert_eq!(hex(badge_color(RequestBadge::SocketIo, cx)), 0x9c4800);
            assert_eq!(hex(badge_color(RequestBadge::Mqtt, cx)), 0x286e22);
            assert_eq!(hex(badge_color(RequestBadge::StunTurn, cx)), 0x5a6308);
            assert_eq!(hex(badge_color(RequestBadge::WebRtc, cx)), 0x364fc7);
            assert_eq!(hex(badge_color(RequestBadge::S3, cx)), 0x9e3f08);
            assert_eq!(hex(badge_color(RequestBadge::WebDav, cx)), 0x165a9c);
            assert_eq!(
                badge_color(RequestBadge::Method(Method::Post), cx),
                method_color(Method::Post, cx)
            );
            assert!(badge_chip_bg(RequestBadge::Method(Method::Get), cx).is_none());
            assert!(badge_chip_bg(RequestBadge::Mcp, cx).is_some());
            assert!(badge_chip_bg(RequestBadge::Diagnostics, cx).is_some());
            assert!(badge_chip_bg(RequestBadge::Grpc, cx).is_some());
            assert!(badge_chip_bg(RequestBadge::SocketIo, cx).is_some());
            assert!(badge_chip_bg(RequestBadge::Mqtt, cx).is_some());
            assert!(badge_chip_bg(RequestBadge::StunTurn, cx).is_some());
            assert!(badge_chip_bg(RequestBadge::WebRtc, cx).is_some());
            assert!(badge_chip_bg(RequestBadge::S3, cx).is_some());
            assert!(badge_chip_bg(RequestBadge::WebDav, cx).is_some());

            Theme::change(ThemeMode::Dark, None, cx);
            assert_eq!(hex(badge_color(RequestBadge::WebSocket, cx)), 0x5fb0d6);
            assert_eq!(hex(badge_color(RequestBadge::Mcp, cx)), 0xc0a2f2);
            assert_eq!(hex(badge_color(RequestBadge::Diagnostics, cx)), 0xeb8ab6);
            assert_eq!(hex(badge_color(RequestBadge::Grpc, cx)), 0x54d2c7);
            assert_eq!(hex(badge_color(RequestBadge::SocketIo, cx)), 0xf0a04b);
            assert_eq!(hex(badge_color(RequestBadge::Mqtt, cx)), 0x7ed06a);
            assert_eq!(hex(badge_color(RequestBadge::StunTurn, cx)), 0xc5cf5a);
            assert_eq!(hex(badge_color(RequestBadge::WebRtc, cx)), 0x8ea6ff);
            assert_eq!(hex(badge_color(RequestBadge::S3, cx)), 0xf29f58);
            assert_eq!(hex(badge_color(RequestBadge::WebDav, cx)), 0x6fb3f2);
        });
    }

    /// WS / MCP / gRPC / Socket.IO / MQTT badges sit on the same surfaces as method names.
    #[gpui_kit::test]
    fn ws_and_mcp_badges_stay_readable(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
            for scheme in getcat_core::model::ColorScheme::ALL {
                crate::theme::apply_color_scheme(scheme, cx);
                for mode in [ThemeMode::Light, ThemeMode::Dark] {
                    Theme::change(mode, None, cx);
                    let surfaces: [Hsla; 3] = [
                        *cx.theme().tokens.tab_active,
                        cx.theme().background,
                        cx.theme().sidebar,
                    ];
                    for badge in [
                        RequestBadge::WebSocket,
                        RequestBadge::Mcp,
                        RequestBadge::Diagnostics,
                        RequestBadge::Grpc,
                        RequestBadge::SocketIo,
                        RequestBadge::Mqtt,
                        RequestBadge::StunTurn,
                        RequestBadge::WebRtc,
                        RequestBadge::S3,
                        RequestBadge::WebDav,
                    ] {
                        for bg in surfaces {
                            let ratio = contrast_ratio(badge_color(badge, cx), bg);
                            assert!(
                                ratio >= 4.8,
                                "{scheme:?} {mode:?} {} only {ratio:.2}:1",
                                badge.label()
                            );
                        }
                    }
                }
            }
        });
    }

    /// PUT 与 PATCH 过去分别取 info 与 primary，在同一支蓝上撞色。
    #[gpui_kit::test]
    fn put_and_patch_no_longer_share_a_hue(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                Theme::change(mode, None, cx);
                assert_ne!(
                    method_color(Method::Put, cx),
                    method_color(Method::Patch, cx)
                );
            }
        });
    }

    #[test]
    fn logo_wiggle_starts_and_ends_at_rest_within_amplitude() {
        assert_eq!(logo_wiggle_offset(0.), 0.);
        assert!(logo_wiggle_offset(1.).abs() < 1e-3);
        for i in 0..=100 {
            let x = logo_wiggle_offset(i as f32 / 100.);
            assert!(x.abs() <= 3., "第 {i}% 处位移 {x} 超出振幅");
        }
        // 先往右、再往左：确实是「晃」而不是单向漂移
        assert!(logo_wiggle_offset(0.1) > 0.);
        assert!(logo_wiggle_offset(0.35) < 0.);
    }

    #[test]
    fn bytes_formatting() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(312), "312 B");
        assert_eq!(format_bytes(49_357), "48.2 KB");
        assert_eq!(format_bytes(1_572_864), "1.5 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn bytes_formatting_carries_at_unit_boundaries() {
        // 1_048_570 B = 1023.99 KB：一位小数会显示成 "1024.0 KB"，必须进位
        assert_eq!(format_bytes(1_048_570), "1.0 MB");
        assert_eq!(format_bytes(1_048_576), "1.0 MB");
        assert_eq!(format_bytes(1_047_000), "1022.5 KB");
        assert_eq!(format_bytes(u64::MAX), "16777216.0 TB");
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration(Duration::from_millis(312)), "312 ms");
        assert_eq!(format_duration(Duration::from_millis(1250)), "1.25 s");
        assert_eq!(format_duration(Duration::from_micros(800)), "1 ms");
    }

    #[test]
    fn duration_formatting_carries_at_one_second() {
        assert_eq!(format_duration(Duration::from_micros(999_600)), "1.00 s");
        assert_eq!(format_duration(Duration::from_micros(999_400)), "999 ms");
    }

    #[gpui_kit::test]
    fn tint_bg_and_status_indicator_respect_accessibility_flags(cx: &mut TestAppContext) {
        use crate::accessibility::{self, SystemAccessibility};

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);

            let base = cx.theme().background;
            let tint = cx.theme().primary;

            // Default: translucent tint preserved.
            accessibility::apply_snapshot(SystemAccessibility::default(), cx);
            assert!((tint_bg(tint, 0.12, base, cx).a - 0.12).abs() < 1e-4);
            let _ = status_indicator(StatusTone::Success, cx.theme().success, cx);

            // Reduce transparency: flattened to opaque.
            accessibility::apply_snapshot(
                SystemAccessibility {
                    reduce_transparency: true,
                    differentiate_without_color: true,
                    ..Default::default()
                },
                cx,
            );
            assert_eq!(tint_bg(tint, 0.12, base, cx).a, 1.0);
            for tone in [
                StatusTone::Success,
                StatusTone::Info,
                StatusTone::Warning,
                StatusTone::Danger,
                StatusTone::Muted,
            ] {
                let _ = status_indicator(tone, cx.theme().primary, cx);
            }

            // Restore defaults.
            accessibility::apply_snapshot(SystemAccessibility::default(), cx);
        });
    }
}
