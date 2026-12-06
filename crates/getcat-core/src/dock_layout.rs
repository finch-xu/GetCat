//! Persisted split layout of the workspace (the "dock" tree).
//!
//! Pure data with no UI dependency: the app converts it to and from the GPUI dock area.
//! Every restore goes through [`SavedDockNode::reconcile`], so a stale or hand-edited
//! `workspace.json` can never produce a tree that references missing tabs, shows a tab twice or
//! has no primary pane.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::model::{SplitDirection, TabId};

/// One node of the saved layout: a split of several children, or a tab group (a pane).
///
/// For [`SplitDirection::Horizontal`] the children sit side by side; for
/// [`SplitDirection::Vertical`] they are stacked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedDockNode {
    Split {
        axis: SplitDirection,
        /// Share of each child along the axis; normalized to sum to 1 on restore.
        #[serde(default)]
        ratios: Vec<f32>,
        children: Vec<SavedDockNode>,
    },
    Tabs {
        tabs: Vec<TabId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active: Option<TabId>,
        /// The pane whose tabs are shown in the full-width primary strip at the top.
        #[serde(default, skip_serializing_if = "is_false")]
        primary: bool,
    },
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl SavedDockNode {
    /// A single pane holding `tabs`, marked as the primary pane.
    pub fn single(tabs: Vec<TabId>, active: Option<TabId>) -> Self {
        SavedDockNode::Tabs {
            tabs,
            active,
            primary: true,
        }
    }

    /// Appends every tab in pre-order (left/top pane first).
    pub fn collect_tabs(&self, out: &mut Vec<TabId>) {
        match self {
            SavedDockNode::Tabs { tabs, .. } => out.extend(tabs.iter().copied()),
            SavedDockNode::Split { children, .. } => {
                for child in children {
                    child.collect_tabs(out);
                }
            }
        }
    }

    /// Number of panes (tab groups) in the tree.
    pub fn pane_count(&self) -> usize {
        match self {
            SavedDockNode::Tabs { .. } => 1,
            SavedDockNode::Split { children, .. } => {
                children.iter().map(SavedDockNode::pane_count).sum()
            }
        }
    }

    /// Repairs a loaded layout against the tabs that really exist (`valid`, in flat order).
    ///
    /// - Unknown and duplicate tab ids are dropped; empty panes and splits disappear.
    /// - Single-child splits collapse, same-axis nested splits flatten, ratios are normalized.
    /// - Exactly one pane stays primary (the first marked one, else the top-left one).
    /// - Tabs missing from the tree are appended to the primary pane.
    /// - Every pane's `active` tab belongs to that pane.
    ///
    /// Returns `None` only when there are no valid tabs at all.
    pub fn reconcile(self, valid: &[TabId]) -> Option<SavedDockNode> {
        let valid_set: HashSet<TabId> = valid.iter().copied().collect();
        let mut seen = HashSet::new();
        let mut root = prune(self, &valid_set, &mut seen);

        if root.is_none() && !valid.is_empty() {
            // Everything was pruned away: a fresh single pane already holds every valid tab.
            seen.extend(valid.iter().copied());
            root = Some(SavedDockNode::single(
                valid.to_vec(),
                valid.first().copied(),
            ));
        }
        let mut root = root?;

        // One primary pane: keep the first marked one, otherwise promote the top-left pane.
        let mut primary_seen = false;
        clear_extra_primary(&mut root, &mut primary_seen);
        if !primary_seen {
            mark_first_pane_primary(&mut root);
        }

        // Tabs that exist but were missing from the saved tree join the primary pane.
        let orphans: Vec<TabId> = valid
            .iter()
            .copied()
            .filter(|id| !seen.contains(id))
            .collect();
        if !orphans.is_empty() {
            append_to_primary(&mut root, &orphans);
        }
        Some(root)
    }
}

fn prune(
    node: SavedDockNode,
    valid: &HashSet<TabId>,
    seen: &mut HashSet<TabId>,
) -> Option<SavedDockNode> {
    match node {
        SavedDockNode::Tabs {
            tabs,
            active,
            primary,
        } => {
            let tabs: Vec<TabId> = tabs
                .into_iter()
                .filter(|id| valid.contains(id) && seen.insert(*id))
                .collect();
            if tabs.is_empty() {
                return None;
            }
            let active = active
                .filter(|id| tabs.contains(id))
                .or_else(|| tabs.first().copied());
            Some(SavedDockNode::Tabs {
                tabs,
                active,
                primary,
            })
        }
        SavedDockNode::Split {
            axis,
            ratios,
            children,
        } => {
            let had_ratios = ratios.len() == children.len();
            let mut kept = Vec::new();
            let mut kept_ratios = Vec::new();
            for (ix, child) in children.into_iter().enumerate() {
                if let Some(child) = prune(child, valid, seen) {
                    kept_ratios.push(if had_ratios { ratios[ix].max(0.) } else { 1. });
                    kept.push(child);
                }
            }
            // Flatten same-axis nesting: the inner children take over the parent's share.
            let mut flat = Vec::new();
            let mut flat_ratios = Vec::new();
            let total = kept_ratios.iter().sum::<f32>();
            for (child, ratio) in kept.into_iter().zip(normalize(kept_ratios, total)) {
                match child {
                    SavedDockNode::Split {
                        axis: inner_axis,
                        ratios: inner_ratios,
                        children: inner_children,
                    } if inner_axis == axis => {
                        for (inner, inner_ratio) in inner_children.into_iter().zip(inner_ratios) {
                            flat.push(inner);
                            flat_ratios.push(ratio * inner_ratio);
                        }
                    }
                    other => {
                        flat.push(other);
                        flat_ratios.push(ratio);
                    }
                }
            }
            match flat.len() {
                0 => None,
                1 => flat.pop(),
                _ => {
                    let total = flat_ratios.iter().sum::<f32>();
                    Some(SavedDockNode::Split {
                        axis,
                        ratios: normalize(flat_ratios, total),
                        children: flat,
                    })
                }
            }
        }
    }
}

/// Scales `values` to sum to 1; falls back to equal shares for a degenerate total.
fn normalize(values: Vec<f32>, total: f32) -> Vec<f32> {
    let n = values.len();
    if n == 0 {
        return values;
    }
    if total <= f32::EPSILON || !total.is_finite() {
        return vec![1. / n as f32; n];
    }
    values.into_iter().map(|v| v / total).collect()
}

fn clear_extra_primary(node: &mut SavedDockNode, seen: &mut bool) {
    match node {
        SavedDockNode::Tabs { primary, .. } => {
            if *primary {
                if *seen {
                    *primary = false;
                } else {
                    *seen = true;
                }
            }
        }
        SavedDockNode::Split { children, .. } => {
            for child in children {
                clear_extra_primary(child, seen);
            }
        }
    }
}

fn mark_first_pane_primary(node: &mut SavedDockNode) {
    match node {
        SavedDockNode::Tabs { primary, .. } => *primary = true,
        SavedDockNode::Split { children, .. } => {
            if let Some(first) = children.first_mut() {
                mark_first_pane_primary(first);
            }
        }
    }
}

fn append_to_primary(node: &mut SavedDockNode, orphans: &[TabId]) -> bool {
    match node {
        SavedDockNode::Tabs { tabs, primary, .. } => {
            if *primary {
                tabs.extend(orphans.iter().copied());
                true
            } else {
                false
            }
        }
        SavedDockNode::Split { children, .. } => children
            .iter_mut()
            .any(|child| append_to_primary(child, orphans)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Ulid;

    fn id(n: u64) -> TabId {
        Ulid::from_parts(n, 0)
    }

    fn pane(tabs: &[u64], primary: bool) -> SavedDockNode {
        SavedDockNode::Tabs {
            tabs: tabs.iter().map(|n| id(*n)).collect(),
            active: tabs.first().map(|n| id(*n)),
            primary,
        }
    }

    fn split(axis: SplitDirection, children: Vec<SavedDockNode>) -> SavedDockNode {
        let n = children.len();
        SavedDockNode::Split {
            axis,
            ratios: vec![1. / n as f32; n],
            children,
        }
    }

    fn ids(ns: &[u64]) -> Vec<TabId> {
        ns.iter().map(|n| id(*n)).collect()
    }

    #[test]
    fn single_pane_round_trips() {
        let layout = pane(&[1, 2, 3], true);
        let fixed = layout.clone().reconcile(&ids(&[1, 2, 3])).unwrap();
        assert_eq!(fixed, layout);
    }

    #[test]
    fn side_by_side_keeps_both_panes() {
        let layout = split(
            SplitDirection::Horizontal,
            vec![pane(&[1, 2], true), pane(&[3], false)],
        );
        let fixed = layout.clone().reconcile(&ids(&[1, 2, 3])).unwrap();
        assert_eq!(fixed, layout);
        assert_eq!(fixed.pane_count(), 2);
    }

    #[test]
    fn two_by_two_grid_survives() {
        let layout = split(
            SplitDirection::Horizontal,
            vec![
                split(
                    SplitDirection::Vertical,
                    vec![pane(&[1], true), pane(&[3], false)],
                ),
                split(
                    SplitDirection::Vertical,
                    vec![pane(&[2], false), pane(&[4], false)],
                ),
            ],
        );
        let fixed = layout.clone().reconcile(&ids(&[1, 2, 3, 4])).unwrap();
        assert_eq!(fixed, layout);
        assert_eq!(fixed.pane_count(), 4);
        let mut flat = Vec::new();
        fixed.collect_tabs(&mut flat);
        assert_eq!(flat, ids(&[1, 3, 2, 4]));
    }

    #[test]
    fn missing_tabs_are_dropped_and_emptied_panes_collapse() {
        let layout = split(
            SplitDirection::Horizontal,
            vec![pane(&[1], true), pane(&[9], false), pane(&[2], false)],
        );
        let fixed = layout.reconcile(&ids(&[1, 2])).unwrap();
        assert_eq!(fixed.pane_count(), 2);
        let SavedDockNode::Split { ratios, .. } = &fixed else {
            panic!("expected a split");
        };
        assert_eq!(ratios.len(), 2);
        assert!((ratios.iter().sum::<f32>() - 1.).abs() < 1e-4);
    }

    #[test]
    fn duplicate_tabs_keep_only_the_first_occurrence() {
        let layout = split(
            SplitDirection::Horizontal,
            vec![pane(&[1, 2], true), pane(&[2, 3], false)],
        );
        let fixed = layout.reconcile(&ids(&[1, 2, 3])).unwrap();
        let mut flat = Vec::new();
        fixed.collect_tabs(&mut flat);
        assert_eq!(flat, ids(&[1, 2, 3]));
    }

    #[test]
    fn orphan_tabs_join_the_primary_pane() {
        let layout = split(
            SplitDirection::Horizontal,
            vec![pane(&[1], false), pane(&[2], true)],
        );
        let fixed = layout.reconcile(&ids(&[1, 2, 3])).unwrap();
        let SavedDockNode::Split { children, .. } = fixed else {
            panic!("expected a split");
        };
        let SavedDockNode::Tabs { tabs, primary, .. } = &children[1] else {
            panic!("expected a pane");
        };
        assert!(*primary);
        assert_eq!(*tabs, ids(&[2, 3]));
    }

    #[test]
    fn exactly_one_primary_pane_remains() {
        let two_primaries = split(
            SplitDirection::Horizontal,
            vec![pane(&[1], true), pane(&[2], true)],
        );
        let fixed = two_primaries.reconcile(&ids(&[1, 2])).unwrap();
        assert_eq!(count_primary(&fixed), 1);

        let none = split(
            SplitDirection::Horizontal,
            vec![pane(&[1], false), pane(&[2], false)],
        );
        let fixed = none.reconcile(&ids(&[1, 2])).unwrap();
        assert_eq!(count_primary(&fixed), 1);
        let SavedDockNode::Split { children, .. } = fixed else {
            panic!("expected a split");
        };
        assert!(matches!(
            &children[0],
            SavedDockNode::Tabs { primary: true, .. }
        ));
    }

    fn count_primary(node: &SavedDockNode) -> usize {
        match node {
            SavedDockNode::Tabs { primary, .. } => usize::from(*primary),
            SavedDockNode::Split { children, .. } => children.iter().map(count_primary).sum(),
        }
    }

    #[test]
    fn same_axis_nesting_flattens() {
        let layout = split(
            SplitDirection::Horizontal,
            vec![
                split(
                    SplitDirection::Horizontal,
                    vec![pane(&[1], true), pane(&[2], false)],
                ),
                pane(&[3], false),
            ],
        );
        let fixed = layout.reconcile(&ids(&[1, 2, 3])).unwrap();
        let SavedDockNode::Split {
            children, ratios, ..
        } = &fixed
        else {
            panic!("expected a split");
        };
        assert_eq!(children.len(), 3);
        assert!((ratios[0] - 0.25).abs() < 1e-4);
        assert!((ratios[2] - 0.5).abs() < 1e-4);
    }

    #[test]
    fn active_tab_must_belong_to_its_pane() {
        let layout = SavedDockNode::Tabs {
            tabs: ids(&[1, 2]),
            active: Some(id(7)),
            primary: true,
        };
        let SavedDockNode::Tabs { active, .. } = layout.reconcile(&ids(&[1, 2])).unwrap() else {
            panic!("expected a pane");
        };
        assert_eq!(active, Some(id(1)));
    }

    #[test]
    fn empty_tree_is_rebuilt_from_valid_tabs() {
        let layout = SavedDockNode::Tabs {
            tabs: ids(&[9]),
            active: None,
            primary: false,
        };
        let fixed = layout.reconcile(&ids(&[1, 2])).unwrap();
        assert_eq!(fixed, pane(&[1, 2], true));
    }

    #[test]
    fn no_valid_tabs_means_no_layout() {
        assert!(pane(&[1], true).reconcile(&[]).is_none());
    }

    #[test]
    fn degenerate_ratios_fall_back_to_equal_shares() {
        let layout = SavedDockNode::Split {
            axis: SplitDirection::Horizontal,
            ratios: vec![0., 0.],
            children: vec![pane(&[1], true), pane(&[2], false)],
        };
        let SavedDockNode::Split { ratios, .. } = layout.reconcile(&ids(&[1, 2])).unwrap() else {
            panic!("expected a split");
        };
        assert_eq!(ratios, vec![0.5, 0.5]);
    }

    #[test]
    fn serde_round_trip_and_defaults() {
        let layout = split(
            SplitDirection::Horizontal,
            vec![pane(&[1], true), pane(&[2], false)],
        );
        let json = serde_json::to_string(&layout).unwrap();
        let back: SavedDockNode = serde_json::from_str(&json).unwrap();
        assert_eq!(back, layout);
        // `primary` is only written when set.
        assert_eq!(json.matches("\"primary\"").count(), 1);
    }
}
