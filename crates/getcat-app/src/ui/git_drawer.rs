//! Top-bar Segmented Git Capsule (Variant A) with Quick Git Popover, left-rail Git button
//! with status badges, and left-anchored slide-over Git Source Control drawer (Layout 1)
//! featuring a virtualized `uniform_list` + `PathBuilder` Bezier commit graph, semantic API
//! diff / raw JSON diff inspector, branch management, and visual conflict resolution.

use std::rc::Rc;

use getcat_core::diff::DiffTag;
use getcat_core::model::{Ulid, now_ms};
use getcat_core::workspace::git::{
    ConflictSide, GitBranchInfo, GitChangeKind, GitChangedEntry, GitGraphCommitRow,
    GitInProgressOp, GitRefBadgeKind, GraphRowSlice, SegmentY,
};
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, ThemeStyled as _,
    alert::Alert,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Escape, Input},
    popover::{Popover, PopoverState},
    scroll::{ScrollableElement as _, Scrollbar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::assets::ICON_LOCK;
use crate::i18n::tr;
use crate::state::workspace::{GitBusyOp, Workspace, git_busy_label, localized_git_op_name};
use crate::state::workspaces;
use crate::ui::body_view::{code_gutter_width, code_row_height};
use crate::ui::{DrawerMotion, animated_spinner, format_history_time, tint_bg};

pub const GIT_DRAWER_PRIMARY_WIDTH: f32 = 404.;
pub const GIT_DRAWER_DIFF_WIDTH: f32 = 390.;
const GRAPH_ROW_HEIGHT: f32 = 52.;
const GRAPH_LANE_SPACING: f32 = 16.;
const GRAPH_LEFT_PAD: f32 = 12.;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitDrawerTab {
    #[default]
    Changes,
    Graph,
    Branches,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitDiffViewMode {
    #[default]
    Semantic,
    RawJson,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectedGitItem {
    Change(String),
    Commit(String),
}

fn change_kind_badge(kind: GitChangeKind, cx: &App) -> (&'static str, Hsla) {
    match kind {
        GitChangeKind::Added | GitChangeKind::Untracked => ("A", cx.theme().success),
        GitChangeKind::Modified => ("M", cx.theme().info),
        GitChangeKind::Deleted => ("D", cx.theme().danger),
        GitChangeKind::Renamed => ("R", cx.theme().warning),
        GitChangeKind::Conflicted => ("!", cx.theme().danger),
    }
}

fn lane_color(slot: u8, cx: &App) -> Hsla {
    let t = cx.theme();
    match slot % 6 {
        0 => t.primary,
        1 => t.info,
        2 => t.success,
        3 => t.warning,
        4 => t.chart_2,
        _ => t.chart_4,
    }
}

fn lane_x(lane: usize) -> f32 {
    GRAPH_LEFT_PAD + lane as f32 * GRAPH_LANE_SPACING
}

fn segment_y(y: SegmentY, h: f32) -> f32 {
    match y {
        SegmentY::Top => 0.,
        SegmentY::Mid => h * 0.5,
        SegmentY::Bottom => h,
    }
}

/// Paints one row's self-contained commit graph slice (straight lines, smooth cubic Bezier
/// branch/merge curves, optional dashed unpushed segments, and a crisp commit circle).
/// When `filtered` is true, connector lines are omitted so non-adjacent search matches never show
/// dangling edges.
fn render_graph_slice(
    slice: GraphRowSlice,
    max_lanes: usize,
    unpushed: bool,
    filtered: bool,
    cx: &App,
) -> AnyElement {
    let effective_lanes = if filtered { 1 } else { max_lanes };
    let width =
        GRAPH_LEFT_PAD * 2. + (effective_lanes.saturating_sub(1) as f32) * GRAPH_LANE_SPACING;
    let node_col = lane_color(slice.node_color_slot, cx);
    let card_bg = cx.theme().background;
    let seg_colors: Vec<Hsla> = if filtered {
        Vec::new()
    } else {
        slice
            .segments
            .iter()
            .map(|s| lane_color(s.color_slot, cx))
            .collect()
    };
    let node_x = lane_x(if filtered { 0 } else { slice.node_lane });
    let node_size = 9.0_f32;

    div()
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(GRAPH_ROW_HEIGHT))
        .when(!filtered, |d| {
            d.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _cx| {
                        let ox = f32::from(bounds.origin.x);
                        let oy = f32::from(bounds.origin.y);
                        let h = f32::from(bounds.size.height);

                        for (seg, color) in slice.segments.iter().zip(seg_colors.iter()) {
                            let x0 = ox + lane_x(seg.from_lane);
                            let y0 = oy + segment_y(seg.from_y, h);
                            let x1 = ox + lane_x(seg.to_lane);
                            let y1 = oy + segment_y(seg.to_y, h);

                            let mut builder = PathBuilder::stroke(px(2.));
                            if seg.dashed {
                                builder = builder.dash_array(&[px(4.), px(3.)]);
                            }
                            builder.move_to(point(px(x0), px(y0)));
                            if (x0 - x1).abs() < 0.5 {
                                builder.line_to(point(px(x1), px(y1)));
                            } else {
                                let mid_y = (y0 + y1) * 0.5;
                                builder.cubic_bezier_to(
                                    point(px(x1), px(y1)),
                                    point(px(x0), px(mid_y)),
                                    point(px(x1), px(mid_y)),
                                );
                            }
                            if let Ok(path) = builder.build() {
                                window.paint_path(path, *color);
                            }
                        }
                    },
                )
                .size_full(),
            )
        })
        .child(
            div()
                .absolute()
                .left(px(node_x - node_size * 0.5))
                .top(px(GRAPH_ROW_HEIGHT * 0.5 - node_size * 0.5))
                .size(px(node_size))
                .rounded_full()
                .border_2()
                .border_color(node_col)
                .bg(if unpushed { card_bg } else { node_col }),
        )
        .into_any_element()
}

fn dismiss_popover(popover: &WeakEntity<PopoverState>, window: &mut Window, cx: &mut App) {
    if let Some(p) = popover.upgrade() {
        p.update(cx, |s, cx| s.dismiss(window, cx));
    }
}

impl Workspace {
    /// Compact Segmented Git Capsule rendered right of the TitleBar workspace switcher (Variant A).
    pub(crate) fn render_titlebar_git_capsule(&self, cx: &mut Context<Self>) -> AnyElement {
        let h = workspaces::handle(cx);
        let fallback_branch = h
            .and_then(|h| h.git_branch.clone())
            .unwrap_or_else(|| "HEAD".to_string());
        let git = &self.overview_git;
        let status = git.status.as_ref();
        let branch: SharedString = status
            .map(|s| s.branch.clone().into())
            .unwrap_or_else(|| fallback_branch.into());
        let ahead = status.map_or(0, |s| s.ahead);
        let behind = status.map_or(0, |s| s.behind);
        let has_remote = status.is_none_or(|s| s.has_remote);
        let has_upstream = status.is_some_and(|s| s.has_upstream);
        let is_detached = status.is_some_and(|s| s.is_detached);
        let is_unborn = status.is_some_and(|s| s.is_unborn);
        let read_only = workspaces::is_read_only(cx);
        let change_count = status.map_or(0, |s| s.entries.len());
        let conflict_count = status
            .map(|s| {
                s.entries
                    .iter()
                    .filter(|e| e.kind == GitChangeKind::Conflicted)
                    .count()
            })
            .unwrap_or(0);
        let has_conflicts = conflict_count > 0 || git.in_progress_op.is_active();
        let is_syncing = matches!(
            git.busy,
            Some(GitBusyOp::Refreshing | GitBusyOp::Pulling | GitBusyOp::Pushing)
        );
        let branch_tooltip: SharedString = if is_detached {
            tr!("git_workspace_ui.detached_head_tooltip")
        } else {
            tr!(
                "git_workspace_ui.topbar_branch_aria",
                branch = branch.clone()
            )
        };

        let ws_weak = cx.entity().downgrade();
        let ws_open_pop = ws_weak.clone();

        let branch_trigger = Popover::new("titlebar-git-popover")
            .anchor(Anchor::TopLeft)
            .offset(px(6.))
            .on_open_change(move |open, _, cx| {
                if *open && let Some(ws) = ws_open_pop.upgrade() {
                    ws.update(cx, |this, cx| this.refresh_overview_git_status(cx));
                }
            })
            .trigger(
                Button::new("titlebar-git-branch")
                    .debug_selector(|| "titlebar-git-branch".into())
                    .ghost()
                    .xsmall()
                    .rounded_none()
                    .dropdown_caret(true)
                    .accessibility_label(branch_tooltip.clone())
                    .tooltip(branch_tooltip)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .child(
                                Icon::new(gpui_kit::assets::IconName::GitBranch)
                                    .size_3()
                                    .flex_none()
                                    .text_color(if is_detached {
                                        cx.theme().warning
                                    } else {
                                        cx.theme().primary
                                    }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .max_w(px(116.))
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(branch.clone()),
                            ),
                    ),
            )
            .content({
                let ws_for_pop = ws_weak.clone();
                move |_, window, cx| {
                    let popover = cx.entity().downgrade();
                    render_quick_git_popover(ws_for_pop.clone(), popover, window, cx)
                }
            });

        let changes_segment = if has_conflicts {
            let label = tr!(
                "git_workspace_ui.topbar_conflicts_badge",
                count = conflict_count.max(1)
            );
            Button::new("titlebar-git-changes")
                .debug_selector(|| "titlebar-git-changes".into())
                .ghost()
                .xsmall()
                .rounded_none()
                .bg(tint_bg(cx.theme().danger, 0.14, cx.theme().background, cx))
                .accessibility_label(label.clone())
                .tooltip(label.clone())
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size_3()
                                .text_color(cx.theme().danger),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().danger)
                                .child(label),
                        ),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                }))
        } else if change_count > 0 {
            let tip = tr!("git_workspace_ui.topbar_changes_aria", count = change_count);
            Button::new("titlebar-git-changes")
                .debug_selector(|| "titlebar-git-changes".into())
                .ghost()
                .xsmall()
                .rounded_none()
                .accessibility_label(tip.clone())
                .tooltip(tip)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .size_1p5()
                                .flex_none()
                                .rounded_full()
                                .bg(cx.theme().primary),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().primary)
                                .child(change_count.to_string()),
                        ),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                }))
        } else {
            let tip = tr!("git_workspace_ui.topbar_clean_aria");
            Button::new("titlebar-git-changes")
                .debug_selector(|| "titlebar-git-changes".into())
                .ghost()
                .xsmall()
                .rounded_none()
                .icon(
                    Icon::new(IconName::Check)
                        .size_3()
                        .text_color(cx.theme().success),
                )
                .accessibility_label(tip.clone())
                .tooltip(tip)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                }))
        };

        let sync_disabled = is_syncing || read_only || has_conflicts || !has_remote || is_detached;
        let sync_tooltip: SharedString = if let Some(busy_op) = git.busy {
            git_busy_label(busy_op)
        } else if has_conflicts {
            tr!("git_workspace_ui.disabled_in_progress")
        } else if !has_remote {
            tr!("git_workspace_ui.disabled_no_remote")
        } else if is_detached {
            tr!("git_workspace_ui.disabled_detached_head")
        } else if behind > 0 && ahead > 0 {
            tr!(
                "git_workspace_ui.topbar_sync_both",
                behind = behind,
                ahead = ahead
            )
        } else if behind > 0 {
            tr!("git_workspace_ui.topbar_sync_pull", count = behind)
        } else if !has_upstream && !is_unborn && ahead > 0 {
            tr!(
                "git_workspace_ui.topbar_sync_publish",
                branch = branch.clone()
            )
        } else if ahead > 0 {
            tr!("git_workspace_ui.topbar_sync_push", count = ahead)
        } else {
            tr!("git_workspace_ui.topbar_sync_fetch")
        };

        let sync_segment = Button::new("titlebar-git-sync")
            .debug_selector(|| "titlebar-git-sync".into())
            .ghost()
            .xsmall()
            .rounded_none()
            .disabled(sync_disabled)
            .accessibility_label(sync_tooltip.clone())
            .tooltip(sync_tooltip)
            .child(if is_syncing {
                animated_spinner(cx).into_any_element()
            } else if behind > 0 || ahead > 0 {
                h_flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .when(behind > 0, |row| {
                        row.child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().warning)
                                .child(format!("↓{behind}")),
                        )
                    })
                    .when(ahead > 0, |row| {
                        row.child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().success)
                                .child(format!("↑{ahead}")),
                        )
                    })
                    .into_any_element()
            } else {
                Icon::new(IconName::RefreshCw)
                    .size_3()
                    .text_color(cx.theme().muted_foreground)
                    .into_any_element()
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if behind > 0 && ahead > 0 {
                    this.git_sync_overview(true, window, cx);
                } else if behind > 0 {
                    this.git_pull_with_options(true, window, cx);
                } else if ahead > 0 {
                    this.git_push_in(true, window, cx);
                } else {
                    this.git_fetch_and_refresh_in(true, window, cx);
                }
            }));

        h_flex()
            .id("titlebar-git-capsule")
            .debug_selector(|| "titlebar-git-capsule".into())
            .role(Role::Group)
            .aria_label(tr!("git_workspace_ui.topbar_aria"))
            .flex_none()
            .items_center()
            .h(px(24.))
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(if has_conflicts {
                cx.theme().danger
            } else {
                cx.theme().border
            })
            .bg(cx.theme().background)
            .overflow_hidden()
            .child(branch_trigger)
            .child(div().w(px(1.)).h_full().bg(cx.theme().border))
            .child(changes_segment)
            .child(div().w(px(1.)).h_full().bg(cx.theme().border))
            .child(sync_segment)
            .into_any_element()
    }

    /// Left-rail Git Source Control icon button rendered directly above MCP Server.
    pub(crate) fn render_rail_git_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let git = &self.overview_git;
        let status = git.status.as_ref();
        let branch = status
            .map(|s| s.branch.clone())
            .or_else(|| workspaces::handle(cx).and_then(|h| h.git_branch.clone()))
            .unwrap_or_else(|| "HEAD".to_string());
        let change_count = status.map_or(0, |s| s.entries.len());
        let conflict_count = status
            .map(|s| {
                s.entries
                    .iter()
                    .filter(|e| e.kind == GitChangeKind::Conflicted)
                    .count()
            })
            .unwrap_or(0);
        let has_conflicts = conflict_count > 0 || git.in_progress_op.is_active();
        let has_sync_delta = status.is_some_and(|s| s.ahead > 0 || s.behind > 0);

        let tooltip: SharedString = if has_conflicts {
            tr!(
                "git_workspace_ui.rail_tooltip_conflicts",
                branch = branch,
                count = conflict_count.max(1)
            )
        } else if change_count > 0 {
            tr!(
                "git_workspace_ui.rail_tooltip_dirty",
                branch = branch,
                count = change_count
            )
        } else {
            tr!("git_workspace_ui.rail_tooltip_clean", branch = branch)
        };

        let btn = Button::new("rail-git")
            .debug_selector(|| "rail-git".into())
            .ghost()
            .selected(self.is_git_drawer_open())
            .icon(Icon::new(gpui_kit::assets::IconName::GitBranch).size_4())
            .accessibility_label(tooltip.clone())
            .tooltip(tooltip)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_git_drawer(window, cx);
            }));

        let badge: Option<(SharedString, Hsla, Hsla)> = if has_conflicts {
            Some(("!".into(), cx.theme().danger, cx.theme().danger_foreground))
        } else if change_count > 0 {
            let label = if change_count > 99 {
                "99+".into()
            } else {
                change_count.to_string().into()
            };
            Some((label, cx.theme().primary, cx.theme().primary_foreground))
        } else {
            None
        };

        let has_badge = badge.is_some();

        div()
            .relative()
            .child(btn)
            .when_some(badge, |d, (label, bg, fg)| {
                d.child(
                    div()
                        .id("rail-git-badge")
                        .debug_selector(|| "rail-git-badge".into())
                        .absolute()
                        .top_0()
                        .right_0()
                        .min_w_4()
                        .h_4()
                        .px_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full_style(cx)
                        .bg(bg)
                        .text_color(fg)
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label),
                )
            })
            .when(!has_badge && has_sync_delta, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_1()
                        .right_1()
                        .size_1p5()
                        .rounded_full_style(cx)
                        .bg(cx.theme().warning),
                )
            })
            .into_any_element()
    }

    /// Left-anchored slide-over Git Source Control drawer (Layout 1: 404px primary pane +
    /// optional expandable 390px semantic/JSON diff & commit detail inspector pane).
    pub(crate) fn render_git_drawer(
        &self,
        motion: DrawerMotion,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let git = &self.overview_git;
        let diff_open = git.diff_pane_open;
        let total_width = if diff_open {
            GIT_DRAWER_PRIMARY_WIDTH + GIT_DRAWER_DIFF_WIDTH
        } else {
            GIT_DRAWER_PRIMARY_WIDTH
        };

        let surface = h_flex()
            .id("git-drawer")
            .debug_selector(|| "git-drawer".into())
            .role(Role::Dialog)
            .aria_label(tr!("git_workspace_ui.drawer_title"))
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(total_width))
            .max_w_full()
            .when(!motion.exiting, |d| d.occlude())
            .bg(cx.theme().background)
            .border_l_1()
            .border_r_1()
            .border_color(cx.theme().border)
            .shadow_xl()
            .key_context("Sheet")
            .when(!motion.exiting, |d| d.track_focus(&self.git_drawer_focus))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.close_git_drawer(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_git_drawer(window, cx);
            }))
            .child(self.render_git_drawer_primary(cx))
            .when(diff_open, |row| {
                row.child(self.render_git_drawer_inspector(cx))
            });

        let surface = surface
            .left(px(-100.) * (1.0 - motion.progress))
            .opacity(motion.progress);

        div()
            .id("git-drawer-layer")
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("git-drawer-overlay")
                    .absolute()
                    .inset_0()
                    .bg(if crate::accessibility::state(cx).reduce_transparency {
                        cx.theme().overlay
                    } else {
                        cx.theme().overlay.opacity(motion.progress)
                    })
                    .when(!motion.exiting, |d| {
                        d.occlude().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| this.close_git_drawer(window, cx)),
                        )
                    }),
            )
            .child(surface)
    }

    fn render_git_drawer_primary(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let radius = cx.theme().radius;
        let git = &self.overview_git;
        let is_busy = git.busy.is_some();
        let read_only = workspaces::is_read_only(cx);
        let status = git.status.as_ref();
        let branch: SharedString = status
            .map(|s| s.branch.clone().into())
            .or_else(|| workspaces::handle(cx).and_then(|h| h.git_branch.clone().map(Into::into)))
            .unwrap_or_else(|| "HEAD".into());
        let scope_tag: SharedString = git
            .inspection
            .as_ref()
            .and_then(|i| i.rel_scope.as_ref().map(|r| format!("./{r}").into()))
            .unwrap_or_else(|| "./".into());
        let ahead = status.map_or(0, |s| s.ahead);
        let behind = status.map_or(0, |s| s.behind);
        let is_detached = status.is_some_and(|s| s.is_detached);
        let change_count = status.map_or(0, |s| s.entries.len());
        let branch_count = git.branches.len();
        let in_progress_op = git.in_progress_op;
        let pull_disabled_reason = git.pull_disabled_reason();
        let push_disabled_reason = git.push_disabled_reason();
        let needs_publish = git.needs_publish();

        let conflicts: Vec<GitChangedEntry> = status
            .map(|s| {
                s.entries
                    .iter()
                    .filter(|e| e.kind == GitChangeKind::Conflicted)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let show_conflict_banner = !conflicts.is_empty() || in_progress_op.is_active();
        let conflict_heading: SharedString = if conflicts.is_empty() && in_progress_op.is_active() {
            tr!(
                "git_workspace_ui.conflict_banner_resolved_title",
                op = localized_git_op_name(in_progress_op)
            )
        } else if in_progress_op.is_active() {
            tr!(
                "git_workspace_ui.conflict_banner_op_title",
                op = localized_git_op_name(in_progress_op),
                count = conflicts.len()
            )
        } else {
            tr!(
                "git_workspace_ui.conflict_banner_title",
                count = conflicts.len()
            )
        };
        let continue_btn_label: SharedString = match in_progress_op {
            GitInProgressOp::Merge => tr!("git_workspace_ui.conflict_complete_merge"),
            GitInProgressOp::Rebase => tr!("git_workspace_ui.conflict_continue_rebase"),
            other => tr!(
                "git_workspace_ui.conflict_continue_op",
                op = localized_git_op_name(other)
            ),
        };
        let abort_btn_label: SharedString = if in_progress_op.is_active() {
            tr!(
                "git_workspace_ui.conflict_abort_op",
                op = localized_git_op_name(in_progress_op)
            )
        } else {
            tr!("git_workspace_ui.conflict_abort_rebase")
        };

        let pull_tooltip: SharedString = pull_disabled_reason
            .clone()
            .unwrap_or_else(|| tr!("collab_tools_ui.git.pull"));
        let push_label: SharedString = if needs_publish {
            if ahead > 0 {
                format!("{} {ahead}", tr!("git_workspace_ui.publish_branch")).into()
            } else {
                tr!("git_workspace_ui.publish_branch")
            }
        } else if ahead > 0 {
            format!("{} {ahead}", tr!("collab_tools_ui.git.push")).into()
        } else {
            tr!("collab_tools_ui.git.push")
        };
        let push_tooltip: SharedString = push_disabled_reason.clone().unwrap_or_else(|| {
            if needs_publish {
                tr!(
                    "git_workspace_ui.publish_branch_tooltip",
                    branch = branch.clone()
                )
            } else {
                tr!("collab_tools_ui.git.push")
            }
        });

        let body: AnyElement = match git.drawer_tab {
            GitDrawerTab::Changes => self.render_git_changes_tab(cx),
            GitDrawerTab::Graph => self.render_git_graph_tab(cx),
            GitDrawerTab::Branches => self.render_git_branches_tab(cx),
        };

        let tab_btn = |id: &'static str, tab: GitDrawerTab, label: SharedString| {
            let active = git.drawer_tab == tab;
            Button::new(id)
                .ghost()
                .xsmall()
                .selected(active)
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_git_drawer_tab(tab, cx);
                }))
        };

        v_flex()
            .w(px(GIT_DRAWER_PRIMARY_WIDTH))
            .min_w(px(300.))
            .flex_shrink(1.0)
            .h_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .items_center()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(gpui_kit::assets::IconName::GitBranch)
                                    .size_4()
                                    .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(tr!("git_workspace_ui.drawer_title")),
                            )
                            .child(Tag::secondary().xsmall().child(scope_tag)),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("git-drawer-toggle-diff")
                                    .outline()
                                    .xsmall()
                                    .label(if git.diff_pane_open {
                                        tr!("git_workspace_ui.drawer_toggle_diff_hide")
                                    } else {
                                        tr!("git_workspace_ui.drawer_toggle_diff_show")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_git_diff_pane(cx);
                                    })),
                            )
                            .child(
                                Button::new("git-drawer-close")
                                    .small()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .accessibility_label(tr!("common.close"))
                                    .tooltip(tr!("common.close"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_git_drawer(window, cx);
                                    })),
                            ),
                    ),
            )
            // Branch + Sync Action Toolbar
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .gap_1p5()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .bg(cx.theme().group_box)
                    .child(
                        Button::new("git-drawer-branch-pill")
                            .outline()
                            .xsmall()
                            .accessibility_label(tr!(
                                "git_workspace_ui.topbar_branch_aria",
                                branch = branch.clone()
                            ))
                            .tooltip(if is_detached {
                                tr!("git_workspace_ui.detached_head_tooltip")
                            } else {
                                branch.clone()
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .min_w_0()
                                    .max_w(px(136.))
                                    .child(
                                        Icon::new(gpui_kit::assets::IconName::GitBranch)
                                            .size_3()
                                            .flex_none()
                                            .text_color(if is_detached {
                                                cx.theme().warning
                                            } else {
                                                cx.theme().foreground
                                            }),
                                    )
                                    .child(div().min_w_0().truncate().child(branch.clone())),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_git_drawer_tab(GitDrawerTab::Branches, cx);
                            })),
                    )
                    .when(is_detached, |row| {
                        row.child(
                            Tag::warning()
                                .xsmall()
                                .child(tr!("git_workspace_ui.detached_head_badge")),
                        )
                    })
                    .child(div().flex_1().min_w_0())
                    .child(
                        Button::new("git-drawer-pull")
                            .outline()
                            .xsmall()
                            .disabled(is_busy || read_only || !git.can_pull())
                            .icon(Icon::new(IconName::ArrowDown).size_3())
                            .label(if behind > 0 {
                                format!("{} {behind}", tr!("collab_tools_ui.git.pull")).into()
                            } else {
                                tr!("collab_tools_ui.git.pull")
                            })
                            .accessibility_label(pull_tooltip.clone())
                            .tooltip(pull_tooltip)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.git_pull_overview(window, cx);
                            })),
                    )
                    .child(
                        Button::new("git-drawer-push")
                            .outline()
                            .xsmall()
                            .disabled(is_busy || read_only || !git.can_push())
                            .icon(Icon::new(IconName::ArrowUp).size_3())
                            .label(push_label)
                            .accessibility_label(push_tooltip.clone())
                            .tooltip(push_tooltip)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.git_push_overview(cx);
                            })),
                    )
                    .child(
                        Button::new("git-drawer-refresh")
                            .ghost()
                            .xsmall()
                            .disabled(is_busy)
                            .icon(Icon::new(IconName::RefreshCw).size_3())
                            .accessibility_label(tr!("collab_tools_ui.git.refresh"))
                            .tooltip(tr!("collab_tools_ui.git.refresh"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.git_fetch_and_refresh(cx);
                            })),
                    ),
            )
            // Conflict Resolution Banner
            .when(show_conflict_banner, |col| {
                col.child(
                    v_flex()
                        .mx_3()
                        .mt_2()
                        .p_2p5()
                        .gap_1p5()
                        .rounded(radius)
                        .border_1()
                        .border_color(cx.theme().danger.opacity(0.5))
                        .bg(tint_bg(cx.theme().danger, 0.10, cx.theme().background, cx))
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            Icon::new(IconName::TriangleAlert)
                                                .size_3p5()
                                                .flex_none()
                                                .text_color(cx.theme().danger),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(cx.theme().danger)
                                                .child(conflict_heading),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_none()
                                        .gap_1()
                                        .when(
                                            conflicts.is_empty() && in_progress_op.is_active(),
                                            |r| {
                                                r.child(
                                                    Button::new("git-rebase-continue")
                                                        .primary()
                                                        .xsmall()
                                                        .disabled(is_busy)
                                                        .label(continue_btn_label)
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.git_continue_in_progress_action(
                                                                    window, cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            },
                                        )
                                        .child(
                                            Button::new("git-rebase-abort")
                                                .outline()
                                                .xsmall()
                                                .disabled(is_busy)
                                                .label(abort_btn_label)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.git_abort_in_progress_action(window, cx);
                                                })),
                                        ),
                                ),
                        )
                        .children(conflicts.into_iter().enumerate().map(|(ix, entry)| {
                            let rel_ours = entry.rel_path.clone();
                            let rel_theirs = entry.rel_path.clone();
                            let label_ours = entry.display_label.clone();
                            let label_theirs = entry.display_label.clone();
                            h_flex()
                                .id(("git-conflict-row", ix))
                                .px_2()
                                .py_1()
                                .gap_1p5()
                                .items_center()
                                .justify_between()
                                .rounded(radius)
                                .border_1()
                                .border_color(border)
                                .bg(cx.theme().background)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .child(entry.display_label),
                                )
                                .child(
                                    h_flex()
                                        .flex_none()
                                        .gap_1()
                                        .child(
                                            Button::new(("git-cnf-ours", ix))
                                                .outline()
                                                .xsmall()
                                                .disabled(is_busy)
                                                .label(tr!("git_workspace_ui.conflict_keep_ours"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.git_resolve_conflict_action(
                                                            rel_ours.clone(),
                                                            label_ours.clone(),
                                                            ConflictSide::Ours,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new(("git-cnf-theirs", ix))
                                                .outline()
                                                .xsmall()
                                                .disabled(is_busy)
                                                .label(tr!("git_workspace_ui.conflict_take_theirs"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.git_resolve_conflict_action(
                                                            rel_theirs.clone(),
                                                            label_theirs.clone(),
                                                            ConflictSide::Theirs,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        ),
                                )
                        })),
                )
            })
            // Feedback Notice
            .when_some(git.feedback.clone(), |col, feedback| {
                let (is_ok, msg) = match feedback {
                    Ok(m) => (true, m),
                    Err(m) => (false, m),
                };
                let tone = if is_ok {
                    cx.theme().success
                } else {
                    cx.theme().danger
                };
                col.child(
                    h_flex()
                        .flex_none()
                        .mx_3()
                        .mt_2()
                        .p_2()
                        .gap_1p5()
                        .items_start()
                        .justify_between()
                        .rounded(radius)
                        .border_1()
                        .border_color(tone.opacity(0.45))
                        .bg(tint_bg(tone, 0.10, cx.theme().background, cx))
                        .child(
                            div()
                                .id("git-drawer-feedback-scroll")
                                .flex_1()
                                .min_w_0()
                                .max_h(px(110.))
                                .overflow_y_scrollbar()
                                .text_xs()
                                .child(msg),
                        )
                        .child(
                            Button::new("git-drawer-feedback-dismiss")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label(tr!("collab_tools_ui.git.dismiss"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_overview_git_feedback(cx);
                                })),
                        ),
                )
            })
            // Segmented Tabs
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_1p5()
                    .gap_1()
                    .border_b_1()
                    .border_color(border)
                    .child(tab_btn(
                        "git-tab-changes",
                        GitDrawerTab::Changes,
                        tr!("git_workspace_ui.tab_changes", count = change_count),
                    ))
                    .child(tab_btn(
                        "git-tab-graph",
                        GitDrawerTab::Graph,
                        tr!("git_workspace_ui.tab_graph"),
                    ))
                    .child(tab_btn(
                        "git-tab-branches",
                        GitDrawerTab::Branches,
                        tr!("git_workspace_ui.tab_branches", count = branch_count),
                    )),
            )
            // Active Tab Body
            .child(div().flex_1().min_h_0().overflow_hidden().child(body))
            .when_some(git.busy, |col, busy_op| {
                col.child(
                    h_flex()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .border_t_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(muted)
                        .child(animated_spinner(cx))
                        .child(git_busy_label(busy_op)),
                )
            })
            .into_any_element()
    }

    fn render_git_changes_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let radius = cx.theme().radius;
        let git = &self.overview_git;
        let is_busy = git.busy.is_some();
        let read_only = workspaces::is_read_only(cx);
        let entries = git
            .status
            .as_ref()
            .map(|s| s.entries.as_slice())
            .unwrap_or(&[]);
        let has_conflicts = git.has_active_conflicts();
        let can_commit_and_push = git.can_commit_and_push();
        let commit_push_tooltip: SharedString = git
            .commit_and_push_disabled_reason()
            .unwrap_or_else(|| tr!("git_workspace_ui.commit_and_push_btn"));
        let commit_empty = git.commit_input.read(cx).value().trim().is_empty();
        let show_raw = git.show_raw_paths;

        let list_view: AnyElement = if entries.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p_4()
                .gap_1()
                .child(
                    Icon::new(IconName::Check)
                        .size_5()
                        .text_color(cx.theme().success),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("collab_tools_ui.git.clean")),
                )
                .into_any_element()
        } else {
            v_flex()
                .id("git-drawer-changes-list")
                .role(Role::List)
                .aria_label(tr!("git_workspace_ui.drawer_title"))
                .size_full()
                .overflow_y_scrollbar()
                .px_3()
                .py_2()
                .gap_1()
                .children(entries.iter().enumerate().map(|(ix, entry)| {
                    let (code, color) = change_kind_badge(entry.kind, cx);
                    let selected = matches!(
                        &git.selected_item,
                        Some(SelectedGitItem::Change(p)) if p == &entry.rel_path
                    );
                    let rel_select = entry.rel_path.clone();
                    let kind_select = entry.kind;
                    let rel_discard = entry.rel_path.clone();
                    let label_discard = entry.display_label.clone();
                    let openable_req_id: Option<Ulid> = (entry.entity_kind == "request"
                        && entry.kind != GitChangeKind::Deleted)
                        .then(|| {
                            entry
                                .rel_path
                                .strip_prefix("requests/")
                                .and_then(|f| f.strip_suffix(".json"))
                                .and_then(|stem| Ulid::from_string(stem).ok())
                        })
                        .flatten();

                    h_flex()
                        .id(("git-drawer-change", ix))
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(radius)
                        .border_1()
                        .border_color(if selected {
                            cx.theme().primary
                        } else {
                            border.opacity(0.75)
                        })
                        .bg(if selected {
                            tint_bg(cx.theme().primary, 0.08, cx.theme().background, cx)
                        } else {
                            cx.theme().background
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_git_change(rel_select.clone(), kind_select, cx);
                        }))
                        .child(
                            div()
                                .w_5()
                                .h_5()
                                .flex_none()
                                .rounded(px(4.))
                                .bg(tint_bg(color, 0.14, cx.theme().background, cx))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(color)
                                .child(code),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(entry.display_label.clone()),
                                )
                                .when(show_raw, |col| {
                                    col.child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .truncate()
                                            .child(entry.rel_path.clone()),
                                    )
                                }),
                        )
                        .when_some(openable_req_id, |row, req_id| {
                            row.child(
                                Button::new(("git-chg-open", ix))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::ExternalLink).size_3())
                                    .accessibility_label(tr!("git_workspace_ui.open_in_tab_action"))
                                    .tooltip(tr!("git_workspace_ui.open_in_tab_action"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_git_request_in_tab(req_id, window, cx);
                                    })),
                            )
                        })
                        .when(
                            !read_only && entry.kind != GitChangeKind::Conflicted,
                            |row| {
                                row.child(
                                    Button::new(("git-chg-discard", ix))
                                        .ghost()
                                        .xsmall()
                                        .disabled(is_busy)
                                        .icon(Icon::new(IconName::Undo2).size_3())
                                        .accessibility_label(tr!("git_workspace_ui.discard_action"))
                                        .tooltip(tr!("git_workspace_ui.discard_action"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.confirm_git_discard_entry(
                                                rel_discard.clone(),
                                                label_discard.clone(),
                                                kind_select,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            },
                        )
                }))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_1p5()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .bg(cx.theme().group_box)
                    .child(div().text_xs().text_color(muted).child(tr!(
                        "collab_tools_ui.git.changes_count",
                        count = entries.len()
                    )))
                    .child(
                        Checkbox::new("git-show-raw-paths")
                            .checked(show_raw)
                            .label(tr!("git_workspace_ui.show_raw_paths"))
                            .on_click(cx.listener(|this, checked, _, cx| {
                                this.overview_git.show_raw_paths = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().overflow_hidden().child(list_view))
            // Bottom sticky Commit Composer
            .child(
                v_flex()
                    .flex_none()
                    .p_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(border)
                    .bg(cx.theme().group_box)
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .rounded(radius)
                            .bg(tint_bg(cx.theme().success, 0.10, cx.theme().background, cx))
                            .child(
                                Icon::empty()
                                    .path(ICON_LOCK)
                                    .size_3()
                                    .text_color(cx.theme().success),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(cx.theme().success)
                                    .child(tr!("git_workspace_ui.privacy_isolation_note")),
                            ),
                    )
                    .child(
                        Input::new(&git.commit_input)
                            .small()
                            .disabled(is_busy || read_only)
                            .aria_label(tr!("collab_tools_ui.git.commit_placeholder")),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Button::new("git-drawer-auto-msg")
                                    .ghost()
                                    .xsmall()
                                    .disabled(entries.is_empty() || is_busy || read_only)
                                    .label(tr!("git_workspace_ui.auto_generate_msg"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.git_auto_fill_commit_message(window, cx);
                                    })),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("git-drawer-commit")
                                    .primary()
                                    .xsmall()
                                    .disabled(
                                        is_busy
                                            || read_only
                                            || commit_empty
                                            || entries.is_empty()
                                            || has_conflicts,
                                    )
                                    .label(tr!(
                                        "git_workspace_ui.commit_btn",
                                        count = entries.len()
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.git_commit_with_options(false, false, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("git-drawer-commit-push")
                                    .outline()
                                    .xsmall()
                                    .disabled(
                                        is_busy
                                            || read_only
                                            || commit_empty
                                            || entries.is_empty()
                                            || has_conflicts
                                            || !can_commit_and_push,
                                    )
                                    .icon(Icon::new(IconName::ArrowUp).size_3())
                                    .label(tr!("git_workspace_ui.commit_and_push_btn"))
                                    .accessibility_label(commit_push_tooltip.clone())
                                    .tooltip(commit_push_tooltip)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.git_commit_with_options(false, true, window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_git_graph_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let git = &self.overview_git;
        let query = git
            .graph_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let has_subdir = git
            .inspection
            .as_ref()
            .is_some_and(|i| i.rel_scope.is_some());
        let scope_only = git.graph_scope_only;

        let is_filtered = !query.is_empty();
        let filtered: Rc<Vec<GitGraphCommitRow>> = Rc::new(
            git.commits
                .iter()
                .filter(|c| {
                    query.is_empty()
                        || c.subject.to_lowercase().contains(&query)
                        || c.short_sha.to_lowercase().contains(&query)
                        || c.author.to_lowercase().contains(&query)
                })
                .cloned()
                .collect(),
        );
        let max_lanes = if is_filtered {
            1
        } else {
            filtered
                .iter()
                .map(|c| c.slice.lane_count)
                .max()
                .unwrap_or(1)
        };
        let selected_sha = match &git.selected_item {
            Some(SelectedGitItem::Commit(sha)) => Some(sha.clone()),
            _ => None,
        };
        let now = now_ms();
        let ws_entity = cx.entity().downgrade();

        let body: AnyElement = if filtered.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("git_workspace_ui.graph_empty")),
                )
                .into_any_element()
        } else {
            let rows = filtered.clone();
            let list = uniform_list("git-graph-list", rows.len(), move |range, _, cx| {
                let muted = cx.theme().muted_foreground;
                let mono = cx.theme().mono_font_family.clone();
                let primary = cx.theme().primary;
                let bg = cx.theme().background;
                let hover_bg = cx.theme().list_hover;
                range
                    .map(|ix| {
                        let commit = &rows[ix];
                        let is_selected = selected_sha.as_deref() == Some(commit.sha.as_str());
                        let (rel_time, _) = format_history_time(commit.timestamp_ms, now);
                        let sha_click = commit.sha.clone();
                        let ws_click = ws_entity.clone();

                        h_flex()
                            .id(("git-graph-row", ix))
                            .w_full()
                            .h(px(GRAPH_ROW_HEIGHT))
                            .pr_2p5()
                            .items_center()
                            .border_l_2()
                            .border_color(if is_selected {
                                primary
                            } else {
                                cx.theme().transparent
                            })
                            .bg(if is_selected {
                                tint_bg(primary, 0.10, bg, cx)
                            } else {
                                bg
                            })
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                if let Some(ws) = ws_click.upgrade() {
                                    ws.update(cx, |this, cx| {
                                        this.select_git_commit(sha_click.clone(), cx);
                                    });
                                }
                            })
                            .child(render_graph_slice(
                                commit.slice.clone(),
                                max_lanes,
                                commit.unpushed,
                                is_filtered,
                                cx,
                            ))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .min_w_0()
                                            .children(commit.refs.iter().take(2).map(|r| {
                                                match r.kind {
                                                    GitRefBadgeKind::Head => Tag::primary()
                                                        .xsmall()
                                                        .child(r.label.clone()),
                                                    GitRefBadgeKind::RemoteBranch => Tag::success()
                                                        .xsmall()
                                                        .child(r.label.clone()),
                                                    GitRefBadgeKind::LocalBranch => {
                                                        Tag::info().xsmall().child(r.label.clone())
                                                    }
                                                    GitRefBadgeKind::Tag => Tag::warning()
                                                        .xsmall()
                                                        .child(r.label.clone()),
                                                }
                                            }))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .truncate()
                                                    .child(commit.subject.clone()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .gap_1p5()
                                            .items_center()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .font_family(mono.clone())
                                                    .child(commit.short_sha.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink(1.0)
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(commit.author.clone()),
                                            )
                                            .child(div().flex_none().child(format!("· {rel_time}")))
                                            .when(commit.unpushed, |row| {
                                                row.child(div().flex_none().child(
                                                    Tag::warning().xsmall().child(tr!(
                                                        "git_workspace_ui.graph_unpushed"
                                                    )),
                                                ))
                                            }),
                                    ),
                            )
                    })
                    .collect()
            })
            .size_full()
            .track_scroll(&git.graph_scroll);

            div()
                .relative()
                .size_full()
                .child(list)
                .child(Scrollbar::vertical(&git.graph_scroll))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .gap_1p5()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&git.graph_filter_input)
                                .small()
                                .aria_label(tr!("git_workspace_ui.graph_search_placeholder")),
                        ),
                    )
                    .when(has_subdir, |row| {
                        row.child({
                            let b = Button::new("git-graph-scope-toggle")
                                .xsmall()
                                .label(if scope_only {
                                    tr!("git_workspace_ui.graph_scope_workspace")
                                } else {
                                    tr!("git_workspace_ui.graph_scope_repo")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overview_git.graph_scope_only =
                                        !this.overview_git.graph_scope_only;
                                    this.refresh_overview_git_status(cx);
                                }));
                            if scope_only { b.primary() } else { b.outline() }
                        })
                    }),
            )
            .child(div().flex_1().min_h_0().overflow_hidden().child(body))
            .into_any_element()
    }

    fn render_git_branches_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let radius = cx.theme().radius;
        let git = &self.overview_git;
        let is_busy = git.busy.is_some();
        let read_only = workspaces::is_read_only(cx);

        let repo_root_text = git
            .inspection
            .as_ref()
            .and_then(|i| i.repo_root.as_ref())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "—".to_string());
        let scope_text: SharedString = git
            .inspection
            .as_ref()
            .and_then(|i| i.rel_scope.as_ref().map(|r| format!("./{r}/").into()))
            .unwrap_or_else(|| tr!("git_workspace_ui.preflight_scope_root"));

        let new_branch_empty = git.new_branch_input.read(cx).value().trim().is_empty();
        let remote_origin_empty = git.remote_origin_input.read(cx).value().trim().is_empty();
        let local_branches: Vec<&GitBranchInfo> =
            git.branches.iter().filter(|b| !b.is_remote).collect();
        let remote_branches: Vec<&GitBranchInfo> =
            git.branches.iter().filter(|b| b.is_remote).collect();

        v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .p_3()
            .gap_3()
            // New branch creator
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&git.new_branch_input)
                                .small()
                                .disabled(is_busy || read_only)
                                .aria_label(tr!("git_workspace_ui.popover_new_branch_placeholder")),
                        ),
                    )
                    .child(
                        Button::new("git-branches-create")
                            .primary()
                            .small()
                            .disabled(is_busy || read_only || new_branch_empty)
                            .icon(Icon::new(IconName::Plus).size_3())
                            .label(tr!("git_workspace_ui.popover_create_branch"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.git_create_branch_from_input(None, window, cx);
                            })),
                    ),
            )
            // Local branches list
            .child(
                v_flex()
                    .p_2p5()
                    .gap_1p5()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().group_box)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(tr!("git_workspace_ui.branches_local_title")),
                    )
                    .children(local_branches.into_iter().enumerate().map(|(ix, b)| {
                        let name = b.name.clone();
                        h_flex()
                            .id(("git-branch-item", ix))
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .rounded(radius)
                            .border_1()
                            .border_color(if b.is_current {
                                cx.theme().primary
                            } else {
                                border
                            })
                            .bg(cx.theme().background)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .font_weight(if b.is_current {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(b.name.clone()),
                            )
                            .child(if b.is_current {
                                Tag::primary()
                                    .xsmall()
                                    .child(tr!("git_workspace_ui.branches_current_badge"))
                                    .into_any_element()
                            } else {
                                Button::new(("git-branch-switch", ix))
                                    .outline()
                                    .xsmall()
                                    .disabled(is_busy || read_only)
                                    .label(tr!("git_workspace_ui.branches_checkout"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.git_checkout_branch_action(name.clone(), window, cx);
                                    }))
                                    .into_any_element()
                            })
                    })),
            )
            // Remote-only branches list (can be checked out and tracked locally)
            .when(!remote_branches.is_empty(), |col| {
                col.child(
                    v_flex()
                        .p_2p5()
                        .gap_1p5()
                        .rounded(radius)
                        .border_1()
                        .border_color(border)
                        .bg(cx.theme().group_box)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(tr!("git_workspace_ui.branches_remote_title")),
                        )
                        .children(remote_branches.into_iter().enumerate().map(|(ix, b)| {
                            let name = b.name.clone();
                            h_flex()
                                .id(("git-remote-branch-item", ix))
                                .px_2()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .rounded(radius)
                                .border_1()
                                .border_color(border)
                                .bg(cx.theme().background)
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            Tag::secondary().xsmall().child(tr!(
                                                "git_workspace_ui.branches_remote_badge"
                                            )),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .child(b.name.clone()),
                                        ),
                                )
                                .child(
                                    Button::new(("git-remote-branch-switch", ix))
                                        .outline()
                                        .xsmall()
                                        .disabled(is_busy || read_only)
                                        .label(tr!("git_workspace_ui.branches_checkout"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.git_checkout_branch_action(
                                                name.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                        })),
                )
            })
            // Repo info & origin URL editor
            .child(
                v_flex()
                    .p_2p5()
                    .gap_2()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().group_box)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(tr!("git_workspace_ui.branches_repo_info_title")),
                    )
                    .child(
                        v_flex()
                            .gap_0p5()
                            .text_xs()
                            .child(
                                div()
                                    .text_color(muted)
                                    .child(tr!("git_workspace_ui.preflight_repo_root")),
                            )
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .truncate()
                                    .child(repo_root_text),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_0p5()
                            .text_xs()
                            .child(
                                div()
                                    .text_color(muted)
                                    .child(tr!("git_workspace_ui.preflight_scope")),
                            )
                            .child(div().truncate().child(scope_text)),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("git_workspace_ui.branches_origin_label")),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&git.remote_origin_input)
                                                .small()
                                                .disabled(is_busy || read_only)
                                                .aria_label(tr!(
                                                    "git_workspace_ui.branches_origin_placeholder"
                                                )),
                                        ),
                                    )
                                    .child(
                                        Button::new("git-branches-save-origin")
                                            .outline()
                                            .small()
                                            .disabled(is_busy || read_only || remote_origin_empty)
                                            .label(tr!("git_workspace_ui.branches_save_origin"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.git_save_remote_origin_action(cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().success)
                            .child(tr!("git_workspace_ui.branches_catalog_status")),
                    ),
            )
            .into_any_element()
    }

    /// Right-hand expandable inspector pane inside the Git drawer: shows either semantic/raw diff
    /// for the selected uncommitted change or full commit details + modified API entities.
    fn render_git_drawer_inspector(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let radius = cx.theme().radius;
        let git = &self.overview_git;

        let content: AnyElement = match &git.selected_item {
            Some(SelectedGitItem::Commit(_)) => {
                if let Some(detail) = git.commit_detail.as_ref() {
                    let sha_full = detail.sha.clone();
                    let short_sha = detail.short_sha.clone();
                    let short_sha_copy = short_sha.clone();
                    let sha_branch = sha_full.clone();
                    let (rel_time, _) = format_history_time(detail.timestamp_ms, now_ms());

                    v_flex()
                        .size_full()
                        .min_h_0()
                        .child(
                            h_flex()
                                .flex_none()
                                .px_3()
                                .py_2()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .border_b_1()
                                .border_color(border)
                                .bg(cx.theme().background)
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(Tag::primary().xsmall().child(short_sha.clone()))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(tr!("git_workspace_ui.commit_detail_title")),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new("git-commit-copy-sha")
                                                .outline()
                                                .xsmall()
                                                .icon(Icon::new(IconName::Copy).size_3())
                                                .label(tr!(
                                                    "git_workspace_ui.commit_detail_copy_sha"
                                                ))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(sha_full.clone()),
                                                    );
                                                    this.overview_git.feedback = Some(Ok(tr!(
                                                        "git_workspace_ui.feedback_sha_copied",
                                                        sha = short_sha_copy.clone()
                                                    )));
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("git-commit-branch-from")
                                                .outline()
                                                .xsmall()
                                                .disabled(
                                                    git.busy.is_some()
                                                        || workspaces::is_read_only(cx),
                                                )
                                                .label(tr!(
                                                    "git_workspace_ui.commit_detail_branch_from"
                                                ))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        let base = format!("from-{short_sha}");
                                                        let mut suggested = base.clone();
                                                        let mut suffix = 2u32;
                                                        while this.overview_git.branches.iter().any(
                                                            |b| !b.is_remote && b.name == suggested,
                                                        ) {
                                                            suggested = format!("{base}-{suffix}");
                                                            suffix += 1;
                                                        }
                                                        this.git_create_branch_from_name(
                                                            suggested,
                                                            Some(sha_branch.clone()),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scrollbar()
                                .p_3()
                                .gap_3()
                                .child(
                                    v_flex()
                                        .p_2p5()
                                        .gap_1()
                                        .rounded(radius)
                                        .border_1()
                                        .border_color(border)
                                        .bg(cx.theme().background)
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(detail.subject.clone()),
                                        )
                                        .when(!detail.body.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(detail.body.clone()),
                                            )
                                        })
                                        .child(div().text_xs().text_color(muted).child(tr!(
                                            "git_workspace_ui.commit_detail_author_line",
                                            author = detail.author.clone(),
                                            time = rel_time
                                        ))),
                                )
                                .child(
                                    v_flex()
                                        .p_2p5()
                                        .gap_1p5()
                                        .rounded(radius)
                                        .border_1()
                                        .border_color(border)
                                        .bg(cx.theme().background)
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(muted)
                                                .child(tr!(
                                                    "git_workspace_ui.commit_detail_entities_title",
                                                    count = detail.entries.len()
                                                )),
                                        )
                                        .children(detail.entries.iter().enumerate().map(
                                            |(ix, ent)| {
                                                let (code, color) = change_kind_badge(ent.kind, cx);
                                                h_flex()
                                                    .id(("git-cd-ent", ix))
                                                    .gap_1p5()
                                                    .items_center()
                                                    .text_xs()
                                                    .child(
                                                        div()
                                                            .w_4()
                                                            .flex_none()
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(color)
                                                            .child(code),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .child(ent.display_label.clone()),
                                                    )
                                            },
                                        )),
                                ),
                        )
                        .into_any_element()
                } else if let Some(err) = git.commit_detail_error.clone() {
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child(
                            Alert::error(
                                "git-commit-detail-error",
                                tr!("git_workspace_ui.commit_detail_load_error", error = err),
                            )
                            .xsmall(),
                        )
                        .into_any_element()
                } else {
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("collab_tools_ui.git.loading")),
                        )
                        .into_any_element()
                }
            }
            Some(SelectedGitItem::Change(_)) => {
                if let Some(diff) = git.entity_diff.as_ref() {
                    let mode = git.diff_view_mode;
                    let body: AnyElement = match mode {
                        GitDiffViewMode::Semantic => v_flex()
                            .size_full()
                            .overflow_y_scrollbar()
                            .p_3()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .truncate()
                                    .child(diff.rel_path.clone()),
                            )
                            .child(
                                v_flex()
                                    .rounded(radius)
                                    .border_1()
                                    .border_color(border)
                                    .bg(cx.theme().background)
                                    .child(
                                        h_flex()
                                            .px_2p5()
                                            .py_1p5()
                                            .justify_between()
                                            .border_b_1()
                                            .border_color(border)
                                            .bg(cx.theme().group_box)
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(muted)
                                            .child(tr!(
                                                "git_workspace_ui.diff_semantic_header",
                                                count = diff.semantic.len()
                                            ))
                                            .child(tr!(
                                                "git_workspace_ui.diff_raw_summary",
                                                added = diff.inserted_lines,
                                                removed = diff.deleted_lines
                                            )),
                                    )
                                    .when(diff.semantic.is_empty(), |card| {
                                        card.child(
                                            div()
                                                .p_3()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(tr!("git_workspace_ui.diff_semantic_none")),
                                        )
                                    })
                                    .children(diff.semantic.iter().enumerate().map(|(ix, ch)| {
                                        v_flex()
                                            .id(("git-sem-row", ix))
                                            .px_2p5()
                                            .py_2()
                                            .gap_1()
                                            .border_b_1()
                                            .border_color(border.opacity(0.6))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(muted)
                                                    .child(ch.field.clone()),
                                            )
                                            .when_some(ch.old_value.clone(), |col, ov| {
                                                col.child(
                                                    div()
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded(px(4.))
                                                        .bg(tint_bg(
                                                            cx.theme().danger,
                                                            0.12,
                                                            cx.theme().background,
                                                            cx,
                                                        ))
                                                        .text_xs()
                                                        .font_family(
                                                            cx.theme().mono_font_family.clone(),
                                                        )
                                                        .text_color(cx.theme().danger)
                                                        .child(format!("− {ov}")),
                                                )
                                            })
                                            .when_some(ch.new_value.clone(), |col, nv| {
                                                col.child(
                                                    div()
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded(px(4.))
                                                        .bg(tint_bg(
                                                            cx.theme().success,
                                                            0.12,
                                                            cx.theme().background,
                                                            cx,
                                                        ))
                                                        .text_xs()
                                                        .font_family(
                                                            cx.theme().mono_font_family.clone(),
                                                        )
                                                        .text_color(cx.theme().success)
                                                        .child(format!("+ {nv}")),
                                                )
                                            })
                                    })),
                            )
                            .into_any_element(),
                        GitDiffViewMode::RawJson => {
                            let diff_rc = diff.clone();
                            let line_count = diff_rc.diff_lines.len();
                            let row_h = code_row_height(cx);
                            let gutter = code_gutter_width(line_count, cx).max(px(34.));
                            let list = uniform_list(
                                "git-raw-diff-lines",
                                line_count,
                                move |range, _, cx| {
                                    let mono = cx.theme().mono_font_family.clone();
                                    let size = cx.theme().mono_font_size;
                                    let muted = cx.theme().muted_foreground;
                                    let del_bg = cx.theme().danger.opacity(0.12);
                                    let ins_bg = cx.theme().success.opacity(0.12);
                                    range
                                        .map(|ix| {
                                            let line = &diff_rc.diff_lines[ix];
                                            let (sign, bg) = match line.tag {
                                                DiffTag::Equal => (" ", None),
                                                DiffTag::Delete => ("−", Some(del_bg)),
                                                DiffTag::Insert => ("+", Some(ins_bg)),
                                            };
                                            h_flex()
                                                .h(row_h)
                                                .w_full()
                                                .font_family(mono.clone())
                                                .text_size(size)
                                                .when_some(bg, |h, bg| h.bg(bg))
                                                .child(
                                                    div()
                                                        .w(gutter)
                                                        .flex_none()
                                                        .text_right()
                                                        .pr_1()
                                                        .text_color(muted)
                                                        .child(
                                                            line.old_line
                                                                .map(|n| n.to_string())
                                                                .unwrap_or_default(),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .w(gutter)
                                                        .flex_none()
                                                        .text_right()
                                                        .pr_1()
                                                        .text_color(muted)
                                                        .child(
                                                            line.new_line
                                                                .map(|n| n.to_string())
                                                                .unwrap_or_default(),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .w(px(14.))
                                                        .flex_none()
                                                        .text_color(muted)
                                                        .child(sign),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .child(line.text.clone()),
                                                )
                                        })
                                        .collect()
                                },
                            )
                            .size_full()
                            .track_scroll(&git.raw_diff_scroll);

                            v_flex()
                                .size_full()
                                .min_h_0()
                                .p_2p5()
                                .gap_1p5()
                                .child(div().text_xs().text_color(muted).child(tr!(
                                    "git_workspace_ui.diff_raw_summary",
                                    added = diff.inserted_lines,
                                    removed = diff.deleted_lines
                                )))
                                .child(
                                    div()
                                        .relative()
                                        .flex_1()
                                        .min_h_0()
                                        .rounded(radius)
                                        .border_1()
                                        .border_color(border)
                                        .bg(cx.theme().background)
                                        .child(list)
                                        .child(Scrollbar::vertical(&git.raw_diff_scroll)),
                                )
                                .into_any_element()
                        }
                    };

                    v_flex()
                        .size_full()
                        .min_h_0()
                        .child(
                            h_flex()
                                .flex_none()
                                .px_3()
                                .py_2()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .border_b_1()
                                .border_color(border)
                                .bg(cx.theme().background)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(diff.display_label.clone()),
                                )
                                .child(
                                    h_flex()
                                        .flex_none()
                                        .gap_1()
                                        .child({
                                            let b = Button::new("git-diff-mode-semantic")
                                                .xsmall()
                                                .label(tr!("git_workspace_ui.diff_semantic_tab"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.overview_git.diff_view_mode =
                                                        GitDiffViewMode::Semantic;
                                                    cx.notify();
                                                }));
                                            if mode == GitDiffViewMode::Semantic {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            }
                                        })
                                        .child({
                                            let b = Button::new("git-diff-mode-raw")
                                                .xsmall()
                                                .label(tr!("git_workspace_ui.diff_raw_tab"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.overview_git.diff_view_mode =
                                                        GitDiffViewMode::RawJson;
                                                    cx.notify();
                                                }));
                                            if mode == GitDiffViewMode::RawJson {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            }
                                        }),
                                ),
                        )
                        .child(div().flex_1().min_h_0().overflow_hidden().child(body))
                        .into_any_element()
                } else if let Some(err) = git.entity_diff_error.clone() {
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child(
                            Alert::error(
                                "git-entity-diff-error",
                                tr!("git_workspace_ui.diff_load_error", error = err),
                            )
                            .xsmall(),
                        )
                        .into_any_element()
                } else {
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("collab_tools_ui.git.loading")),
                        )
                        .into_any_element()
                }
            }
            None => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("git_workspace_ui.diff_empty_hint")),
                )
                .into_any_element(),
        };

        v_flex()
            .id("git-drawer-inspector")
            .flex_1()
            .min_w(px(260.))
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(border)
            .bg(cx.theme().group_box)
            .child(content)
            .into_any_element()
    }
}

/// Renders the floating Quick Git Popover anchored under the TitleBar branch segment.
fn render_quick_git_popover(
    ws_weak: WeakEntity<Workspace>,
    popover: WeakEntity<PopoverState>,
    _window: &mut Window,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    let Some(ws) = ws_weak.upgrade() else {
        return div().into_any_element();
    };
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let radius = cx.theme().radius;
    let read_only = workspaces::is_read_only(cx);

    let (
        branch,
        scope_label,
        ahead,
        behind,
        is_detached,
        needs_publish,
        can_pull,
        can_push,
        pull_tooltip,
        push_tooltip,
        change_count,
        has_conflicts,
        is_busy,
        feedback,
        branches,
        branch_search_input,
        new_branch_input,
        quick_commit_input,
    ) = {
        let r = ws.read(cx);
        let g = &r.overview_git;
        *g.active_quick_popover.borrow_mut() = Some(popover.clone());
        let status = g.status.as_ref();
        let branch = status
            .map(|s| s.branch.clone())
            .or_else(|| workspaces::handle(cx).and_then(|h| h.git_branch.clone()))
            .unwrap_or_else(|| "HEAD".to_string());
        let scope_label = g
            .inspection
            .as_ref()
            .and_then(|i| i.rel_scope.as_ref().map(|rel| format!("./{rel}")))
            .unwrap_or_else(|| "./".to_string());
        let needs_publish = g.needs_publish();
        let pull_tip = g
            .pull_disabled_reason()
            .unwrap_or_else(|| tr!("collab_tools_ui.git.pull"));
        let push_tip = g.push_disabled_reason().unwrap_or_else(|| {
            if needs_publish {
                tr!(
                    "git_workspace_ui.publish_branch_tooltip",
                    branch = branch.clone()
                )
            } else {
                tr!("collab_tools_ui.git.push")
            }
        });
        (
            branch,
            scope_label,
            status.map_or(0, |s| s.ahead),
            status.map_or(0, |s| s.behind),
            status.is_some_and(|s| s.is_detached),
            needs_publish,
            g.can_pull(),
            g.can_push(),
            pull_tip,
            push_tip,
            status.map_or(0, |s| s.entries.len()),
            g.has_active_conflicts(),
            g.busy.is_some(),
            g.feedback.clone(),
            g.branches.clone(),
            g.branch_search_input.clone(),
            g.new_branch_input.clone(),
            g.quick_commit_input.clone(),
        )
    };

    let filter = branch_search_input.read(cx).value().trim().to_lowercase();
    let new_branch_empty = new_branch_input.read(cx).value().trim().is_empty();
    let quick_msg_empty = quick_commit_input.read(cx).value().trim().is_empty();
    let filtered_branches: Vec<_> = branches
        .into_iter()
        .filter(|b| filter.is_empty() || b.name.to_lowercase().contains(&filter))
        .collect();
    let hidden_branch_count = filtered_branches.len().saturating_sub(8);
    let visible_branches: Vec<_> = filtered_branches.into_iter().take(8).collect();

    let push_btn_label: SharedString = if needs_publish {
        if ahead > 0 {
            format!("{} ({ahead})", tr!("git_workspace_ui.publish_branch")).into()
        } else {
            tr!("git_workspace_ui.publish_branch")
        }
    } else if ahead > 0 {
        format!("{} ({ahead})", tr!("collab_tools_ui.git.push")).into()
    } else {
        tr!("collab_tools_ui.git.push")
    };

    let ws_refresh = ws_weak.clone();
    let ws_pull = ws_weak.clone();
    let ws_push = ws_weak.clone();
    let ws_graph = ws_weak.clone();
    let pop_graph = popover.clone();
    let ws_create = ws_weak.clone();
    let ws_commit = ws_weak.clone();
    let ws_drawer = ws_weak.clone();
    let pop_drawer = popover.clone();
    let ws_more_branches = ws_weak.clone();
    let pop_more_branches = popover.clone();
    let ws_dismiss_fb = ws_weak.clone();

    v_flex()
        .id("quick-git-popover-body")
        .w(px(332.))
        .gap_2p5()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .pb_2()
                .border_b_1()
                .border_color(border)
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    Icon::new(gpui_kit::assets::IconName::GitBranch)
                                        .size_3p5()
                                        .flex_none()
                                        .text_color(if is_detached {
                                            cx.theme().warning
                                        } else {
                                            cx.theme().primary
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .truncate()
                                        .child(branch),
                                )
                                .when(is_detached, |row| {
                                    row.child(
                                        Tag::warning()
                                            .xsmall()
                                            .child(tr!("git_workspace_ui.detached_head_badge")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .font_family(cx.theme().mono_font_family.clone())
                                .truncate()
                                .child(tr!("git_workspace_ui.popover_scope", scope = scope_label)),
                        ),
                )
                .child(
                    Button::new("git-pop-refresh")
                        .ghost()
                        .xsmall()
                        .disabled(is_busy)
                        .icon(Icon::new(IconName::RefreshCw).size_3())
                        .accessibility_label(tr!("collab_tools_ui.git.refresh"))
                        .tooltip(tr!("collab_tools_ui.git.refresh"))
                        .on_click(move |_, window, cx| {
                            if let Some(ws) = ws_refresh.upgrade() {
                                ws.update(cx, |this, cx| {
                                    this.git_fetch_and_refresh_in(true, window, cx)
                                });
                            }
                        }),
                ),
        )
        // Feedback Banner inside Quick Popover
        .when_some(feedback, |col, fb| {
            let (is_ok, msg) = match fb {
                Ok(m) => (true, m),
                Err(m) => (false, m),
            };
            let tone = if is_ok {
                cx.theme().success
            } else {
                cx.theme().danger
            };
            col.child(
                h_flex()
                    .p_2()
                    .gap_1p5()
                    .items_start()
                    .justify_between()
                    .rounded(radius)
                    .border_1()
                    .border_color(tone.opacity(0.45))
                    .bg(tint_bg(tone, 0.10, cx.theme().popover, cx))
                    .child(
                        div()
                            .id("git-pop-feedback-scroll")
                            .flex_1()
                            .min_w_0()
                            .max_h(px(76.))
                            .overflow_y_scrollbar()
                            .text_xs()
                            .child(msg),
                    )
                    .child(
                        Button::new("git-pop-feedback-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("collab_tools_ui.git.dismiss"))
                            .on_click(move |_, _, cx| {
                                if let Some(ws) = ws_dismiss_fb.upgrade() {
                                    ws.update(cx, |this, cx| this.clear_overview_git_feedback(cx));
                                }
                            }),
                    ),
            )
        })
        // Quick Sync Actions Row
        .child(
            h_flex()
                .gap_1p5()
                .child(
                    Button::new("git-pop-pull")
                        .outline()
                        .xsmall()
                        .flex_1()
                        .disabled(is_busy || read_only || !can_pull)
                        .icon(Icon::new(IconName::ArrowDown).size_3())
                        .label(if behind > 0 {
                            format!("{} ({behind})", tr!("collab_tools_ui.git.pull")).into()
                        } else {
                            tr!("collab_tools_ui.git.pull")
                        })
                        .accessibility_label(pull_tooltip.clone())
                        .tooltip(pull_tooltip)
                        .on_click(move |_, window, cx| {
                            if let Some(ws) = ws_pull.upgrade() {
                                ws.update(cx, |this, cx| {
                                    this.git_pull_with_options(true, window, cx)
                                });
                            }
                        }),
                )
                .child(
                    Button::new("git-pop-push")
                        .outline()
                        .xsmall()
                        .flex_1()
                        .disabled(is_busy || read_only || !can_push)
                        .icon(Icon::new(IconName::ArrowUp).size_3())
                        .label(push_btn_label)
                        .accessibility_label(push_tooltip.clone())
                        .tooltip(push_tooltip)
                        .on_click(move |_, window, cx| {
                            if let Some(ws) = ws_push.upgrade() {
                                ws.update(cx, |this, cx| this.git_push_in(true, window, cx));
                            }
                        }),
                )
                .child(
                    Button::new("git-pop-graph")
                        .ghost()
                        .xsmall()
                        .label(tr!("git_workspace_ui.popover_open_graph"))
                        .on_click(move |_, window, cx| {
                            dismiss_popover(&pop_graph, window, cx);
                            if let Some(ws) = ws_graph.upgrade() {
                                ws.update(cx, |this, cx| {
                                    this.open_git_drawer(Some(GitDrawerTab::Graph), window, cx);
                                });
                            }
                        }),
                ),
        )
        // Branch Switcher & Creator
        .child(
            v_flex()
                .gap_1p5()
                .pt_2()
                .border_t_1()
                .border_color(border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(tr!("git_workspace_ui.popover_branches_title")),
                )
                .child(
                    Input::new(&branch_search_input)
                        .small()
                        .aria_label(tr!("git_workspace_ui.popover_branch_search")),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .children(visible_branches.into_iter().enumerate().map(|(ix, b)| {
                            let name = b.name.clone();
                            let ws_co = ws_weak.clone();
                            let pop_co = popover.clone();
                            h_flex()
                                .id(("git-pop-branch", ix))
                                .px_2()
                                .py_1()
                                .gap_1p5()
                                .items_center()
                                .justify_between()
                                .rounded(radius)
                                .bg(if b.is_current {
                                    tint_bg(cx.theme().primary, 0.10, cx.theme().popover, cx)
                                } else {
                                    cx.theme().transparent
                                })
                                .hover(|s| s.bg(cx.theme().list_hover))
                                .cursor_pointer()
                                .on_click(move |_, window, cx| {
                                    if b.is_current || read_only {
                                        return;
                                    }
                                    dismiss_popover(&pop_co, window, cx);
                                    if let Some(ws) = ws_co.upgrade() {
                                        ws.update(cx, |this, cx| {
                                            this.git_checkout_branch_with_options(
                                                name.clone(),
                                                true,
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .font_weight(if b.is_current {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .child(b.name),
                                )
                                .when(b.is_current, |row| {
                                    row.child(
                                        Tag::primary()
                                            .xsmall()
                                            .child(tr!("git_workspace_ui.branches_current_badge")),
                                    )
                                })
                                .when(b.is_remote, |row| {
                                    row.child(
                                        Tag::secondary()
                                            .xsmall()
                                            .child(tr!("git_workspace_ui.branches_remote_badge")),
                                    )
                                })
                        }))
                        .when(hidden_branch_count > 0, |list| {
                            list.child(
                                Button::new("git-pop-more-branches")
                                    .ghost()
                                    .xsmall()
                                    .label(tr!(
                                        "git_workspace_ui.popover_more_branches",
                                        count = hidden_branch_count
                                    ))
                                    .on_click(move |_, window, cx| {
                                        dismiss_popover(&pop_more_branches, window, cx);
                                        if let Some(ws) = ws_more_branches.upgrade() {
                                            ws.update(cx, |this, cx| {
                                                this.open_git_drawer(
                                                    Some(GitDrawerTab::Branches),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&new_branch_input)
                                    .small()
                                    .disabled(is_busy || read_only)
                                    .aria_label(tr!(
                                        "git_workspace_ui.popover_new_branch_placeholder"
                                    )),
                            ),
                        )
                        .child(
                            Button::new("git-pop-create-branch")
                                .outline()
                                .small()
                                .disabled(is_busy || read_only || new_branch_empty)
                                .icon(Icon::new(IconName::Plus).size_3())
                                .label(tr!("git_workspace_ui.popover_create_branch"))
                                .on_click(move |_, window, cx| {
                                    if let Some(ws) = ws_create.upgrade() {
                                        ws.update(cx, |this, cx| {
                                            this.git_create_branch_from_input_opts(
                                                None, true, window, cx,
                                            );
                                        });
                                    }
                                }),
                        ),
                ),
        )
        // Quick Commit Section
        .child(
            v_flex()
                .gap_1p5()
                .pt_2()
                .border_t_1()
                .border_color(border)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .text_xs()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(tr!("git_workspace_ui.popover_quick_commit_title")),
                        )
                        .child(
                            div()
                                .text_color(if change_count > 0 {
                                    cx.theme().primary
                                } else {
                                    cx.theme().success
                                })
                                .child(if change_count > 0 {
                                    tr!("collab_tools_ui.git.changes_count", count = change_count)
                                } else {
                                    tr!("collab_tools_ui.git.clean")
                                }),
                        ),
                )
                .when(has_conflicts, |col| {
                    col.child(
                        Alert::warning(
                            "git-pop-conflict",
                            tr!("collab_tools_ui.git.conflicts_warning"),
                        )
                        .xsmall(),
                    )
                })
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&quick_commit_input)
                                    .small()
                                    .disabled(
                                        is_busy || read_only || change_count == 0 || has_conflicts,
                                    )
                                    .aria_label(tr!(
                                        "git_workspace_ui.popover_quick_commit_placeholder"
                                    )),
                            ),
                        )
                        .child(
                            Button::new("git-pop-commit")
                                .primary()
                                .small()
                                .disabled(
                                    is_busy
                                        || read_only
                                        || change_count == 0
                                        || has_conflicts
                                        || quick_msg_empty,
                                )
                                .label(tr!("collab_tools_ui.git.commit"))
                                .on_click(move |_, window, cx| {
                                    if let Some(ws) = ws_commit.upgrade() {
                                        ws.update(cx, |this, cx| {
                                            this.git_commit_with_options(true, false, window, cx);
                                        });
                                    }
                                }),
                        ),
                ),
        )
        // Footer Link to Full Drawer
        .child(
            h_flex()
                .pt_2()
                .border_t_1()
                .border_color(border)
                .justify_end()
                .child(
                    Button::new("git-pop-open-drawer")
                        .ghost()
                        .xsmall()
                        .label(tr!("git_workspace_ui.popover_open_drawer"))
                        .on_click(move |_, window, cx| {
                            dismiss_popover(&pop_drawer, window, cx);
                            if let Some(ws) = ws_drawer.upgrade() {
                                ws.update(cx, |this, cx| {
                                    this.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                                });
                            }
                        }),
                ),
        )
        .into_any_element()
}
