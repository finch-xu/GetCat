//! 响应区顶部的时间轴：折叠时是一条分段条 + 一行各阶段耗时，展开后是每阶段一行的瀑布图。
//!
//! 进行中的请求也画：已经完成的阶段按快照画，正在进行的那一段随状态行的计时 tick 一起延长；
//! 失败时用危险色标出停在哪一段。阶段颜色取主题的图表色，深浅主题各自有一套。

use std::time::Duration;

use getcat_core::http::{Phase, PhaseKind, Timeline};
use gpui_kit::base::MotionReveal;
use gpui_kit::component::{
    ActiveTheme, IconName, Sizable, button::Button, button::ButtonVariants, h_flex,
    tooltip::Tooltip, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClickEvent, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement,
    Role, SharedString, StatefulInteractiveElement, Styled, Window, div, px, relative, rems,
};

use crate::i18n::tr;
use crate::ui::{format_duration, format_live_elapsed_for};

pub fn phase_label(kind: PhaseKind) -> SharedString {
    match kind {
        PhaseKind::Prepare => tr!("timeline.prepare"),
        PhaseKind::Dns => tr!("timeline.dns"),
        PhaseKind::Connect => tr!("timeline.connect"),
        PhaseKind::Tls => tr!("timeline.tls"),
        PhaseKind::Wait => tr!("timeline.wait"),
        PhaseKind::Download => tr!("timeline.download"),
    }
}

/// 阶段说明（悬停提示）：每段到底量的是什么。
fn phase_hint(kind: PhaseKind) -> SharedString {
    match kind {
        PhaseKind::Prepare => tr!("timeline.prepare_hint"),
        PhaseKind::Dns => tr!("timeline.dns_hint"),
        PhaseKind::Connect => tr!("timeline.connect_hint"),
        PhaseKind::Tls => tr!("timeline.tls_hint"),
        PhaseKind::Wait => tr!("timeline.wait_hint"),
        PhaseKind::Download => tr!("timeline.download_hint"),
    }
}

pub fn phase_color(kind: PhaseKind, cx: &App) -> Hsla {
    let theme = cx.theme();
    match kind {
        PhaseKind::Prepare => theme.muted_foreground.opacity(0.45),
        PhaseKind::Dns => theme.chart_1,
        PhaseKind::Connect => theme.chart_2,
        PhaseKind::Tls => theme.chart_3,
        PhaseKind::Wait => theme.chart_4,
        PhaseKind::Download => theme.chart_5,
    }
}

/// 画图用的阶段：进行中的请求把仍在进行的那一段延长到 `now`。
struct Drawn {
    phases: Vec<Phase>,
    total: Duration,
}

fn drawn(timeline: &Timeline, now: Option<Duration>) -> Drawn {
    let mut phases = timeline.phases.clone();
    let mut total = timeline.total;
    if !timeline.finished
        && let Some(now) = now.filter(|n| *n > timeline.total)
    {
        for p in phases.iter_mut() {
            // 结束在快照时刻的就是还没结束的那一段
            if p.start + p.duration >= timeline.total {
                p.duration = now.saturating_sub(p.start);
            }
        }
        total = now;
    }
    Drawn { phases, total }
}

/// 各类阶段的合计（跳转时各跳相加），按 `PhaseKind::ALL` 的顺序；准备阶段很短时不列。
fn sums(d: &Drawn) -> Vec<(PhaseKind, Duration)> {
    PhaseKind::ALL
        .iter()
        .filter_map(|kind| {
            let mut found = false;
            let sum: Duration = d
                .phases
                .iter()
                .filter(|p| p.kind == *kind)
                .inspect(|_| found = true)
                .map(|p| p.duration)
                .sum();
            let tiny_prepare = *kind == PhaseKind::Prepare && sum < Duration::from_millis(1);
            (found && !tiny_prepare).then_some((*kind, sum))
        })
        .collect()
}

fn ratio(part: Duration, total: Duration) -> f32 {
    if total.is_zero() {
        return 0.;
    }
    (part.as_secs_f64() / total.as_secs_f64()).clamp(0., 1.) as f32
}

/// 一条轨道上画一个阶段：按起点与时长定位。很短的阶段也给一点最小宽度，免得看不见。
fn segment(p: &Phase, total: Duration, color: Hsla) -> AnyElement {
    let left = ratio(p.start, total);
    let width = ratio(p.duration, total).max(0.006).min(1. - left);
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(relative(left))
        .w(relative(width))
        .rounded(px(2.))
        .bg(color)
        .into_any_element()
}

/// 时间轴区块。`now` 是进行中请求的实时耗时（完成后传 None）。
#[allow(clippy::too_many_arguments)]
pub fn render_timeline(
    tab_id: u64,
    timeline: &Timeline,
    now: Option<Duration>,
    expanded: bool,
    remote_addr: Option<SharedString>,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let progress = crate::ui::reveal_progress(
        ElementId::from(("timeline-reveal", tab_id)),
        expanded,
        window,
        cx,
    );
    let d = drawn(timeline, now);
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;
    let failed = timeline.failed_at;
    // 失败停在的那一段（最后一个同类阶段）用危险色
    let failed_ix = failed.and_then(|kind| d.phases.iter().rposition(|p| p.kind == kind));
    let color_of = |ix: usize, p: &Phase| {
        if Some(ix) == failed_ix {
            danger
        } else {
            phase_color(p.kind, cx)
        }
    };

    let toggle = Button::new("timeline-toggle")
        .ghost()
        .xsmall()
        .icon(if expanded {
            IconName::ChevronUp
        } else {
            IconName::ChevronDown
        })
        .accessibility_label(if expanded {
            tr!("timeline.collapse")
        } else {
            tr!("timeline.expand")
        })
        .tooltip(if expanded {
            tr!("timeline.collapse")
        } else {
            tr!("timeline.expand")
        })
        .on_click(on_toggle);

    let render_mode = crate::state::settings::current(cx).render_mode;
    let fmt_dur = |dur: Duration| {
        if now.is_some() {
            format_live_elapsed_for(dur, render_mode)
        } else {
            format_duration(dur)
        }
    };
    let totals = sums(&d);
    let summary: Vec<String> = totals
        .iter()
        .map(|&(kind, sum)| format!("{} {}", phase_label(kind), fmt_dur(sum)))
        .collect();
    let status = if let Some(kind) = failed {
        Some((tr!("timeline.failed_at", phase = phase_label(kind)), danger))
    } else if timeline.finished && timeline.reused() {
        Some((tr!("timeline.reused"), muted))
    } else if timeline.finished {
        Some((tr!("timeline.new_connection"), muted))
    } else {
        None
    };

    let header = h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .child(
            // 折叠态的总览条：所有阶段画在同一条轨道上
            div()
                .id("timeline-bar")
                .debug_selector(|| "timeline-bar".into())
                .role(Role::Image)
                .aria_label(tr!("timeline.aria", summary = summary.join(", ")))
                .relative()
                .flex_1()
                .h(px(6.))
                .rounded_full()
                .overflow_hidden()
                .bg(cx.theme().muted)
                .children(
                    d.phases
                        .iter()
                        .enumerate()
                        .map(|(ix, p)| segment(p, d.total, color_of(ix, p))),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_xs()
                .text_color(muted)
                .child(fmt_dur(d.total)),
        )
        .child(toggle);

    let mut root = v_flex()
        .id("response-timeline")
        .w_full()
        .gap_1p5()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(header);

    if expanded || progress != 0.0 {
        let multi_hop = timeline.hops.len() > 1;
        let body = v_flex()
            .debug_selector(|| "timeline-waterfall".into())
            .gap_1p5()
            .child(
                v_flex()
                    .gap_1()
                    .children(d.phases.iter().enumerate().map(|(ix, p)| {
                        let label = if multi_hop && p.kind != PhaseKind::Prepare {
                            format!("#{} {}", p.hop + 1, phase_label(p.kind))
                        } else {
                            phase_label(p.kind).to_string()
                        };
                        let hint = phase_hint(p.kind);
                        h_flex()
                            .id(("timeline-row", ix))
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                            .child(
                                div()
                                    .w(rems(7.))
                                    .flex_none()
                                    .truncate()
                                    .text_color(muted)
                                    .child(label),
                            )
                            .child(div().relative().flex_1().h(px(8.)).child(segment(
                                p,
                                d.total,
                                color_of(ix, p),
                            )))
                            .child(
                                div()
                                    .w(rems(4.5))
                                    .flex_none()
                                    .text_right()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(fmt_dur(p.duration)),
                            )
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .when_some(status, |h, (text, color)| {
                        h.child(div().text_color(color).child(text))
                    })
                    .when_some(remote_addr, |h, addr| h.child(addr)),
            );
        root = root.child(MotionReveal::new(
            ("timeline-body", tab_id),
            progress,
            body.into_any_element(),
        ));
    } else {
        let legend = h_flex()
            .flex_wrap()
            .gap_x_3()
            .gap_y_0p5()
            .text_xs()
            .text_color(muted)
            .children(totals.into_iter().map(|(kind, sum)| {
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .size(px(7.))
                            .rounded_full()
                            .bg(if failed == Some(kind) {
                                danger
                            } else {
                                phase_color(kind, cx)
                            }),
                    )
                    .child(format!("{} {}", phase_label(kind), fmt_dur(sum)))
            }))
            .when_some(status, |h, (text, color)| {
                h.child(div().text_color(color).child(text))
            });
        root = root.child(legend);
    }
    root.into_any_element()
}

/// Popover body for the compact response status bar: renders the full phase bar, waterfall rows,
/// connection status, and remote address without consuming vertical height inside the response pane.
pub fn render_timeline_popover_card(
    timeline: &Timeline,
    now: Option<Duration>,
    remote_addr: Option<SharedString>,
    cx: &App,
) -> AnyElement {
    let d = drawn(timeline, now);
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;
    let failed = timeline.failed_at;
    let failed_ix = failed.and_then(|kind| d.phases.iter().rposition(|p| p.kind == kind));
    let color_of = |ix: usize, p: &Phase| {
        if Some(ix) == failed_ix {
            danger
        } else {
            phase_color(p.kind, cx)
        }
    };
    let render_mode = crate::state::settings::current(cx).render_mode;
    let fmt_dur = |dur: Duration| {
        if now.is_some() {
            format_live_elapsed_for(dur, render_mode)
        } else {
            format_duration(dur)
        }
    };
    let totals = sums(&d);
    let summary: Vec<String> = totals
        .iter()
        .map(|&(kind, sum)| format!("{} {}", phase_label(kind), fmt_dur(sum)))
        .collect();
    let status = if let Some(kind) = failed {
        Some((tr!("timeline.failed_at", phase = phase_label(kind)), danger))
    } else if timeline.finished && timeline.reused() {
        Some((tr!("timeline.reused"), muted))
    } else if timeline.finished {
        Some((tr!("timeline.new_connection"), muted))
    } else {
        None
    };
    let multi_hop = timeline.hops.len() > 1;
    v_flex()
        .id("timeline-popover-card")
        .debug_selector(|| "timeline-popover-card".into())
        .w(px(340.))
        .p_3()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .id("timeline-popover-bar")
                        .role(Role::Image)
                        .aria_label(tr!("timeline.aria", summary = summary.join(", ")))
                        .relative()
                        .flex_1()
                        .h(px(6.))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(cx.theme().muted)
                        .children(
                            d.phases
                                .iter()
                                .enumerate()
                                .map(|(ix, p)| segment(p, d.total, color_of(ix, p))),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(muted)
                        .child(fmt_dur(d.total)),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .children(d.phases.iter().enumerate().map(|(ix, p)| {
                    let label = if multi_hop && p.kind != PhaseKind::Prepare {
                        format!("#{} {}", p.hop + 1, phase_label(p.kind))
                    } else {
                        phase_label(p.kind).to_string()
                    };
                    h_flex()
                        .id(("timeline-pop-row", ix))
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .child(
                            div()
                                .w(rems(7.))
                                .flex_none()
                                .truncate()
                                .text_color(muted)
                                .child(label),
                        )
                        .child(div().relative().flex_1().h(px(8.)).child(segment(
                            p,
                            d.total,
                            color_of(ix, p),
                        )))
                        .child(
                            div()
                                .w(rems(4.5))
                                .flex_none()
                                .text_right()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(fmt_dur(p.duration)),
                        )
                })),
        )
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(muted)
                .when_some(status, |h, (text, color)| {
                    h.child(div().text_color(color).child(text))
                })
                .when_some(remote_addr, |h, addr| h.child(addr)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::http::Hop;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn phase(kind: PhaseKind, start: u64, dur: u64) -> Phase {
        Phase {
            kind,
            start: ms(start),
            duration: ms(dur),
            hop: 0,
        }
    }

    #[test]
    fn in_flight_phase_grows_until_now() {
        let t = Timeline {
            phases: vec![
                phase(PhaseKind::Dns, 0, 10),
                phase(PhaseKind::Connect, 10, 5),
            ],
            hops: vec![Hop {
                url: String::new(),
                status: None,
                reused: false,
            }],
            total: ms(15),
            failed_at: None,
            finished: false,
        };
        let d = drawn(&t, Some(ms(40)));
        assert_eq!(d.total, ms(40));
        assert_eq!(d.phases[0].duration, ms(10), "已完成的阶段不动");
        assert_eq!(d.phases[1].duration, ms(30), "进行中的阶段延长到现在");

        let done = Timeline {
            finished: true,
            ..t
        };
        assert_eq!(drawn(&done, Some(ms(40))).total, ms(15));
    }

    #[test]
    fn sums_merge_hops_and_hide_tiny_prepare() {
        let t = Timeline {
            phases: vec![
                Phase {
                    duration: Duration::from_micros(200),
                    ..phase(PhaseKind::Prepare, 0, 0)
                },
                phase(PhaseKind::Wait, 0, 10),
                Phase {
                    hop: 1,
                    ..phase(PhaseKind::Wait, 10, 5)
                },
            ],
            total: ms(15),
            finished: true,
            ..Default::default()
        };
        let s = sums(&drawn(&t, None));
        assert_eq!(s, vec![(PhaseKind::Wait, ms(15))]);
    }
}
