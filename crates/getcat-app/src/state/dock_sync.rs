//! Glue between the workspace's tabs and the GPUI dock area.
//!
//! The dock area owns where every tab sits (panes, order, split sizes). The helpers here read
//! its layout tree, turn it into the persisted [`SavedDockNode`] and back, so the pure-data
//! layout in `getcat-core` never has to know about GPUI.

use std::collections::HashMap;

use getcat_core::model::{SavedDockNode, SplitDirection, TabId, Ulid};
use gpui_kit::component::dock::{
    DockLayout, NodeId, PaneNode, PaneRef, PaneTree, PanelId, PanelInfo, PanelState, panel_handle,
};
use gpui_kit::{App, Entity, px};

use crate::state::request_tab::RequestTab;

/// Pixel width a saved split ratio of 1.0 maps to when a layout is installed. Only the
/// proportions matter: the resizable panels rescale their slots to the real container on the
/// first layout pass.
const RATIO_BASIS_PX: f32 = 1000.;

/// One pane (tab group) of the dock's center region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PaneInfo {
    pub node: NodeId,
    pub panels: Vec<PanelId>,
    pub active_ix: usize,
}

impl PaneInfo {
    /// The panel this pane currently displays.
    pub fn active_panel(&self) -> Option<PanelId> {
        self.panels
            .get(self.active_ix)
            .or_else(|| self.panels.first())
            .copied()
    }
}

/// Every pane of `tree` in pre-order (left / top first).
pub(crate) fn panes(tree: &PaneTree) -> Vec<PaneInfo> {
    let mut out = Vec::new();
    tree.root().walk(&mut |node| {
        if let PaneRef::Tabs { panels, active_ix } = node.kind() {
            out.push(PaneInfo {
                node: node.id(),
                panels: panels.to_vec(),
                active_ix,
            });
        }
    });
    out
}

/// The left-most, top-most pane under `node`: where the primary strip moves when its pane
/// disappears.
pub(crate) fn left_top_pane(node: &PaneNode) -> Option<NodeId> {
    match node.kind() {
        PaneRef::Tabs { .. } => Some(node.id()),
        PaneRef::Split { children, .. } => children.first().and_then(left_top_pane),
    }
}

/// The tab id a panel state written by [`panel_state_for_tab`] carries.
fn tab_of_leaf(state: &PanelState) -> Option<TabId> {
    let PanelInfo::Panel(value) = &state.info else {
        return None;
    };
    Ulid::from_string(value.get("tab")?.as_str()?).ok()
}

/// The first tab of the pane marked primary in `saved`.
pub(crate) fn primary_tab_of(saved: &SavedDockNode) -> Option<TabId> {
    match saved {
        SavedDockNode::Tabs { tabs, primary, .. } => {
            primary.then(|| tabs.first().copied()).flatten()
        }
        SavedDockNode::Split { children, .. } => children.iter().find_map(primary_tab_of),
    }
}

/// What a request tab writes into the dumped dock layout.
pub(crate) fn panel_state_for_tab(panel_name: &str, id: TabId) -> PanelState {
    PanelState {
        panel_name: panel_name.to_string(),
        children: Vec::new(),
        info: PanelInfo::panel(serde_json::json!({ "tab": id.to_string() })),
    }
}

/// Converts a dumped dock layout into the persisted form. The pane holding `primary_tab` is
/// marked primary. Run [`SavedDockNode::reconcile`] on the result before trusting it.
pub(crate) fn saved_from_state(
    state: &PanelState,
    primary_tab: Option<TabId>,
) -> Option<SavedDockNode> {
    match &state.info {
        PanelInfo::Stack { sizes, axis } => {
            let children: Vec<SavedDockNode> = state
                .children
                .iter()
                .filter_map(|child| saved_from_state(child, primary_tab))
                .collect();
            if children.is_empty() {
                return None;
            }
            // `reconcile` normalizes; sizes only need to be proportional. A missing or short
            // size list falls back to equal shares there.
            let ratios = if sizes.len() == state.children.len() && sizes.len() == children.len() {
                sizes.iter().map(|s| f32::from(*s)).collect()
            } else {
                Vec::new()
            };
            Some(SavedDockNode::Split {
                axis: if *axis == 0 {
                    SplitDirection::Horizontal
                } else {
                    SplitDirection::Vertical
                },
                ratios,
                children,
            })
        }
        PanelInfo::Tabs { active_index } => {
            let tabs: Vec<TabId> = state.children.iter().filter_map(tab_of_leaf).collect();
            if tabs.is_empty() {
                return None;
            }
            Some(SavedDockNode::Tabs {
                active: tabs.get(*active_index).copied(),
                primary: primary_tab.is_some_and(|id| tabs.contains(&id)),
                tabs,
            })
        }
        PanelInfo::Panel(_) => tab_of_leaf(state).map(|id| SavedDockNode::Tabs {
            tabs: vec![id],
            active: Some(id),
            primary: primary_tab == Some(id),
        }),
    }
}

/// Describes `saved` as a dock layout holding the live tab panels.
///
/// Tabs missing from `tabs` are skipped (callers reconcile first, so that does not happen in
/// practice); a pane left without panels is dropped by the dock's own normalization.
pub(crate) fn dock_layout_from_saved(
    saved: &SavedDockNode,
    tabs: &HashMap<TabId, Entity<RequestTab>>,
    cx: &App,
) -> DockLayout {
    match saved {
        SavedDockNode::Tabs {
            tabs: ids, active, ..
        } => {
            let mut layout = DockLayout::tabs();
            let mut active_ix = 0;
            let mut count = 0;
            for id in ids {
                let Some(tab) = tabs.get(id) else { continue };
                if Some(*id) == *active {
                    active_ix = count;
                }
                layout = layout.panel_view(panel_handle(tab.clone()), cx);
                count += 1;
            }
            layout.active_index(active_ix)
        }
        SavedDockNode::Split {
            axis,
            ratios,
            children,
        } => {
            let mut layout = match axis {
                SplitDirection::Horizontal => DockLayout::h_split(),
                SplitDirection::Vertical => DockLayout::v_split(),
            };
            for (ix, child) in children.iter().enumerate() {
                let size = ratios
                    .get(ix)
                    .copied()
                    .filter(|r| r.is_finite() && *r > 0.)
                    .map(|r| px(r * RATIO_BASIS_PX));
                layout = layout.child(dock_layout_from_saved(child, tabs, cx), size);
            }
            layout
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::Axis;

    fn id(n: u64) -> TabId {
        Ulid::from_parts(n, 0)
    }

    fn leaf(n: u64) -> PanelState {
        panel_state_for_tab("RequestTab", id(n))
    }

    fn pane(ns: &[u64], active: usize) -> PanelState {
        PanelState {
            panel_name: "TabPanel".into(),
            children: ns.iter().map(|n| leaf(*n)).collect(),
            info: PanelInfo::tabs(active),
        }
    }

    fn stack(axis: Axis, sizes: &[f32], children: Vec<PanelState>) -> PanelState {
        PanelState {
            panel_name: "StackPanel".into(),
            children,
            info: PanelInfo::stack(sizes.iter().map(|s| px(*s)).collect(), axis),
        }
    }

    #[test]
    fn tab_ids_round_trip_through_panel_state() {
        assert_eq!(tab_of_leaf(&leaf(7)), Some(id(7)));
        assert_eq!(tab_of_leaf(&PanelState::new("Other")), None);
    }

    #[test]
    fn a_single_pane_under_the_root_stack_becomes_a_split_with_one_child() {
        let state = stack(Axis::Horizontal, &[400.], vec![pane(&[1, 2], 1)]);
        let saved = saved_from_state(&state, Some(id(1)))
            .and_then(|s| s.reconcile(&[id(1), id(2)]))
            .unwrap();
        assert_eq!(
            saved,
            SavedDockNode::Tabs {
                tabs: vec![id(1), id(2)],
                active: Some(id(2)),
                primary: true,
            }
        );
    }

    #[test]
    fn two_by_two_state_keeps_shape_ratios_and_primary() {
        let state = stack(
            Axis::Horizontal,
            &[600., 200.],
            vec![
                stack(
                    Axis::Vertical,
                    &[100., 100.],
                    vec![pane(&[1], 0), pane(&[3], 0)],
                ),
                stack(
                    Axis::Vertical,
                    &[100., 300.],
                    vec![pane(&[2], 0), pane(&[4], 0)],
                ),
            ],
        );
        let saved = saved_from_state(&state, Some(id(1)))
            .and_then(|s| s.reconcile(&[id(1), id(2), id(3), id(4)]))
            .unwrap();
        assert_eq!(saved.pane_count(), 4);
        let SavedDockNode::Split {
            axis,
            ratios,
            children,
        } = &saved
        else {
            panic!("expected a split");
        };
        assert_eq!(*axis, SplitDirection::Horizontal);
        assert!((ratios[0] - 0.75).abs() < 1e-4);
        let SavedDockNode::Split {
            axis: inner,
            ratios: inner_ratios,
            children: inner_children,
        } = &children[1]
        else {
            panic!("expected a nested split");
        };
        assert_eq!(*inner, SplitDirection::Vertical);
        assert!((inner_ratios[1] - 0.75).abs() < 1e-4);
        assert!(matches!(
            &children[0],
            SavedDockNode::Split { children, .. }
                if matches!(&children[0], SavedDockNode::Tabs { primary: true, .. })
        ));
        assert!(matches!(
            &inner_children[0],
            SavedDockNode::Tabs { primary: false, .. }
        ));
    }

    #[test]
    fn unknown_leaves_and_empty_panes_are_ignored() {
        let state = stack(
            Axis::Horizontal,
            &[100., 100.],
            vec![pane(&[], 0), pane(&[5], 0)],
        );
        let saved = saved_from_state(&state, None)
            .and_then(|s| s.reconcile(&[id(5)]))
            .unwrap();
        assert_eq!(
            saved,
            SavedDockNode::Tabs {
                tabs: vec![id(5)],
                active: Some(id(5)),
                primary: true,
            }
        );
    }
}
