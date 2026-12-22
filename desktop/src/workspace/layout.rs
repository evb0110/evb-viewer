//! A window's pane layout: a binary tree of splits over pane leaves, the
//! `TEditorLayoutNode` of `packages/contracts/editorPanes.ts` with the
//! operations of `editor-panes/layoutTree.ts`. It serializes to the same JSON
//! the old app's workspace checkpoints hold.
use serde::{Deserialize, Serialize};

/// The narrowest share a split gives either side (`LEGACY_MIN_SPLIT_RATIO`).
pub const MIN_RATIO: f64 = 0.15;
/// Stable's minimum usable editor pane size (`EDITOR_PANE_MIN_SIZE_PX`, R15.5).
pub const EDITOR_PANE_MIN_SIZE_PX: f64 = 320.0;
/// Stable's keyboard step for resizing editor panes (`PANE_SPLIT_KEYBOARD_STEP_RATIO`, R15.5).
pub const KEYBOARD_STEP_RATIO: f64 = 0.02;
/// The width of the divider between two panes.
pub const SASH: f32 = 4.;
/// Checkpoints hold at most this many panes (`workspaceCheckpoint.ts`).
pub const MAX_PANES: usize = 32;
/// The deepest split a checkpoint decodes.
pub const MAX_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Orientation {
    /// Side by side: `first` on the left.
    Horizontal,
    /// Stacked: `first` on top.
    Vertical,
}

/// Where a split puts its new pane beside the one it splits (`TPaneDirection`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Right,
    Down,
    Left,
    Up,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Node {
    Leaf {
        #[serde(rename = "paneId")]
        pane_id: String,
    },
    Split {
        id: String,
        orientation: Orientation,
        ratio: f64,
        first: Box<Node>,
        second: Box<Node>,
    },
}

impl Node {
    pub fn leaf(pane_id: &str) -> Self {
        Self::Leaf {
            pane_id: pane_id.into(),
        }
    }

    /// Pane ids in reading order (`collectLayoutPaneOrder`).
    pub fn panes(&self) -> Vec<String> {
        match self {
            Self::Leaf { pane_id } => vec![pane_id.clone()],
            Self::Split { first, second, .. } => {
                let mut panes = first.panes();
                panes.extend(second.panes());
                panes
            }
        }
    }

    fn depth(&self) -> usize {
        match self {
            Self::Leaf { .. } => 0,
            Self::Split { first, second, .. } => 1 + first.depth().max(second.depth()),
        }
    }

    /// Depth of `pane` from the root (0 for a single-pane layout).
    pub fn pane_depth(&self, pane: &str) -> Option<usize> {
        match self {
            Self::Leaf { pane_id } => (pane_id == pane).then_some(0),
            Self::Split { first, second, .. } => first
                .pane_depth(pane)
                .or_else(|| second.pane_depth(pane))
                .map(|depth| depth + 1),
        }
    }

    /// Whether splitting `pane` keeps the tree within `MAX_DEPTH`.
    pub fn can_split(&self, pane: &str) -> bool {
        self.pane_depth(pane).is_some_and(|depth| depth < MAX_DEPTH)
    }

    /// Whether a checkpoint may carry this tree: finite ratios, distinct panes, bounded depth.
    pub fn valid(&self) -> bool {
        fn ratios(node: &Node) -> bool {
            match node {
                Node::Leaf { .. } => true,
                Node::Split {
                    ratio,
                    first,
                    second,
                    ..
                } => ratio.is_finite() && ratios(first) && ratios(second),
            }
        }
        let panes = self.panes();
        let mut unique = panes.clone();
        unique.sort();
        unique.dedup();
        unique.len() == panes.len() && self.depth() <= MAX_DEPTH && ratios(self)
    }

    /// The tree without `pane_id`; `None` when nothing is left (`removeLeafNode`).
    pub fn remove(self, pane_id: &str) -> Option<Self> {
        match self {
            Self::Leaf { pane_id: id } if id == pane_id => None,
            leaf @ Self::Leaf { .. } => Some(leaf),
            Self::Split {
                id,
                orientation,
                ratio,
                first,
                second,
            } => match (first.remove(pane_id), second.remove(pane_id)) {
                (None, None) => None,
                (Some(node), None) | (None, Some(node)) => Some(node),
                (Some(first), Some(second)) => Some(Self::Split {
                    id,
                    orientation,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
            },
        }
    }

    /// Keeps only `valid` panes (`pruneLayoutToExistingPanes`).
    pub fn prune(self, valid: &[String]) -> Option<Self> {
        let mut node = Some(self);
        for pane in node.as_ref().map(Node::panes).unwrap_or_default() {
            if !valid.contains(&pane) {
                node = node.and_then(|node| node.remove(&pane));
            }
        }
        node
    }

    /// Splits `source`, putting `new_pane` on the `direction` side of it (`splitPane`).
    pub fn split(self, source: &str, new_pane: &str, direction: Direction, split_id: &str) -> Self {
        match self {
            Self::Leaf { pane_id } if pane_id == source => {
                let (orientation, before) = match direction {
                    Direction::Right => (Orientation::Horizontal, false),
                    Direction::Down => (Orientation::Vertical, false),
                    Direction::Left => (Orientation::Horizontal, true),
                    Direction::Up => (Orientation::Vertical, true),
                };
                let (first, second) = if before {
                    (new_pane, source)
                } else {
                    (source, new_pane)
                };
                Self::Split {
                    id: split_id.into(),
                    orientation,
                    ratio: 0.5,
                    first: Box::new(Self::leaf(first)),
                    second: Box::new(Self::leaf(second)),
                }
            }
            leaf @ Self::Leaf { .. } => leaf,
            Self::Split {
                id,
                orientation,
                ratio,
                first,
                second,
            } => Self::Split {
                id,
                orientation,
                ratio,
                first: Box::new(first.split(source, new_pane, direction, split_id)),
                second: Box::new(second.split(source, new_pane, direction, split_id)),
            },
        }
    }

    /// Sets one split's ratio, kept inside the minimum share (`setSplitRatio`).
    pub fn set_ratio(&mut self, split_id: &str, ratio: f64) {
        if let Self::Split {
            id,
            ratio: current,
            first,
            second,
            ..
        } = self
        {
            if id == split_id {
                *current = ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO);
            } else {
                first.set_ratio(split_id, ratio);
                second.set_ratio(split_id, ratio);
            }
        }
    }

    #[cfg(test)]
    pub fn ratio(&self, split_id: &str) -> Option<f64> {
        match self {
            Self::Leaf { .. } => None,
            Self::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if id == split_id {
                    Some(*ratio)
                } else {
                    first.ratio(split_id).or_else(|| second.ratio(split_id))
                }
            }
        }
    }

    /// Resets `split_id` to equal halves (`0.5`). Returns `true` when the ratio changed.
    pub fn reset_ratio(&mut self, split_id: &str) -> bool {
        if let Self::Split {
            id,
            ratio: current,
            first,
            second,
            ..
        } = self
        {
            if id == split_id {
                let changed = (*current - 0.5).abs() > f64::EPSILON;
                *current = 0.5;
                changed
            } else {
                first.reset_ratio(split_id) || second.reset_ratio(split_id)
            }
        } else {
            false
        }
    }

    /// Whether `pane` touches the layout's top, left and right edges: the top
    /// panes' strips make the title row, which keeps the window controls at its
    /// two ends.
    pub fn edges(&self, pane: &str) -> (bool, bool, bool) {
        match self {
            Self::Leaf { pane_id } => {
                let here = pane_id == pane;
                (here, here, here)
            }
            Self::Split {
                orientation,
                first,
                second,
                ..
            } => {
                let in_first = first.panes().iter().any(|p| p == pane);
                let (top, left, right) = if in_first {
                    first.edges(pane)
                } else {
                    second.edges(pane)
                };
                match orientation {
                    Orientation::Horizontal => (top, left && in_first, right && !in_first),
                    Orientation::Vertical => (top && in_first, left, right),
                }
            }
        }
    }

    /// The share the first side shows: a restored ratio is clamped as a drag would.
    #[cfg(test)]
    pub fn shown_ratio(ratio: f64) -> f32 {
        Self::clamp_ratio_for_size(ratio, 0.0) as f32
    }

    /// Stable's `resolveEditorPaneSplitBounds(availableSize)`: keeps at least
    /// `EDITOR_PANE_MIN_SIZE_PX` (320 px) on each side when possible, and locks
    /// the split to equal halves (`0.5..=0.5`) when `available_size < 640 px`.
    pub fn split_ratio_bounds(available_size: f64) -> (f64, f64) {
        if !available_size.is_finite() || available_size <= 0.0 {
            return (MIN_RATIO, 1.0 - MIN_RATIO);
        }
        if available_size < EDITOR_PANE_MIN_SIZE_PX * 2.0 {
            return (0.5, 0.5);
        }
        let min_ratio = (EDITOR_PANE_MIN_SIZE_PX / available_size).clamp(MIN_RATIO, 0.5);
        (min_ratio, 1.0 - min_ratio)
    }

    /// Clamps a split ratio to `split_ratio_bounds(available_size)` without
    /// mutating the stored preference until the user resizes.
    pub fn clamp_ratio_for_size(ratio: f64, available_size: f64) -> f64 {
        let (min_ratio, max_ratio) = Self::split_ratio_bounds(available_size);
        if ratio.is_finite() {
            ratio.clamp(min_ratio, max_ratio)
        } else {
            0.5
        }
    }

    /// Keyboard resize handler matching Stable's `EditorPanesGrid.vue`:
    /// declines Alt/Ctrl/Cmd-modified strokes, steps by `KEYBOARD_STEP_RATIO`
    /// (0.02, unmodified or Shift), maps `Home`/`End` to the resolved min/max
    /// bounds, and clamps to `split_ratio_bounds(available_size)`.
    pub fn step_ratio_for_key(
        ratio: f64,
        available_size: f64,
        horizontal: bool,
        key: &str,
        alt_ctrl_or_meta: bool,
    ) -> Option<f64> {
        if alt_ctrl_or_meta {
            return None;
        }
        let (min_ratio, max_ratio) = Self::split_ratio_bounds(available_size);
        let current = Self::clamp_ratio_for_size(ratio, available_size);
        let next = match (horizontal, key) {
            (true, "left") | (false, "up") => current - KEYBOARD_STEP_RATIO,
            (true, "right") | (false, "down") => current + KEYBOARD_STEP_RATIO,
            (_, "home") => min_ratio,
            (_, "end") => max_ratio,
            _ => return None,
        };
        Some(next.clamp(min_ratio, max_ratio))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn split_bounds_and_keyboard_steps_match_stable_r15_5() {
        let approx = |a: f64, b: f64| (a - b).abs() < 1e-4;
        // 600 px (< 640 px): locked to equal halves 0.50 / 0.50.
        assert!(approx(
            Node::step_ratio_for_key(0.5, 600.0, true, "home", false).unwrap(),
            0.50
        ));
        assert!(approx(
            Node::step_ratio_for_key(0.5, 600.0, true, "end", false).unwrap(),
            0.50
        ));
        assert!(approx(
            Node::step_ratio_for_key(0.5, 600.0, true, "right", false).unwrap(),
            0.50
        ));
        // 800 px: min = 320/800 = 0.40, max = 0.60; step = 0.02 (Shift does not change step).
        assert!(approx(
            Node::step_ratio_for_key(0.5, 800.0, true, "home", false).unwrap(),
            0.40
        ));
        assert!(approx(
            Node::step_ratio_for_key(0.5, 800.0, true, "end", false).unwrap(),
            0.60
        ));
        assert!(approx(
            Node::step_ratio_for_key(0.5, 800.0, true, "right", false).unwrap(),
            0.52
        ));
        assert!(approx(
            Node::step_ratio_for_key(0.5, 800.0, false, "up", false).unwrap(),
            0.48
        ));
        // 1,200 px: min = 320/1200 = 0.2667, max = 0.7333.
        assert!(approx(
            Node::step_ratio_for_key(0.5, 1200.0, true, "home", false).unwrap(),
            320.0 / 1200.0
        ));
        assert!(approx(
            Node::step_ratio_for_key(0.5, 1200.0, true, "end", false).unwrap(),
            1.0 - 320.0 / 1200.0
        ));
        // Alt/Ctrl/Cmd modifiers are declined without changing ratio.
        assert_eq!(
            Node::step_ratio_for_key(0.5, 800.0, true, "right", true),
            None
        );
    }

    #[test]
    fn splits_keep_reading_order_and_closing_a_pane_collapses_its_split() {
        let tree = Node::leaf("a")
            .split("a", "b", Direction::Right, "s1")
            .split("b", "c", Direction::Down, "s2");
        assert_eq!(tree.panes(), ["a", "b", "c"]);
        assert_eq!(
            serde_json::to_value(&tree).unwrap(),
            json!({"type":"split","id":"s1","orientation":"horizontal","ratio":0.5,
                "first":{"type":"leaf","paneId":"a"},
                "second":{"type":"split","id":"s2","orientation":"vertical","ratio":0.5,
                    "first":{"type":"leaf","paneId":"b"},"second":{"type":"leaf","paneId":"c"}}})
        );
        let collapsed = tree.clone().remove("b").unwrap();
        assert_eq!(collapsed.panes(), ["a", "c"]);
        assert!(matches!(&collapsed, Node::Split { id, .. } if id == "s1"));
        assert_eq!(tree.clone().prune(&["c".into()]).unwrap(), Node::leaf("c"));
        assert!(Node::leaf("a").remove("a").is_none());
        let mut tree = tree;
        tree.set_ratio("s2", 0.01);
        let Node::Split { second, .. } = &tree else {
            unreachable!()
        };
        assert!(matches!(**second, Node::Split { ratio, .. } if ratio == MIN_RATIO));
    }

    #[test]
    fn the_title_row_is_the_top_panes_with_the_window_controls_at_its_ends() {
        // a | (b over c)
        let tree = Node::leaf("a")
            .split("a", "b", Direction::Right, "s1")
            .split("b", "c", Direction::Down, "s2");
        assert_eq!(tree.edges("a"), (true, true, false));
        assert_eq!(tree.edges("b"), (true, false, true));
        assert_eq!(tree.edges("c"), (false, false, true));
        assert_eq!(Node::leaf("a").edges("a"), (true, true, true));
        // (a over b) | c
        let tree = Node::leaf("a")
            .split("a", "c", Direction::Right, "s1")
            .split("a", "b", Direction::Down, "s2");
        assert_eq!(tree.edges("b"), (false, true, false));
        assert_eq!(tree.edges("c"), (true, false, true));
    }

    #[test]
    fn a_split_to_the_left_or_above_puts_the_new_pane_first() {
        let left = Node::leaf("a").split("a", "b", Direction::Left, "s");
        assert_eq!(left.panes(), ["b", "a"]);
        assert!(matches!(
            left,
            Node::Split {
                orientation: Orientation::Horizontal,
                ..
            }
        ));
        let up = Node::leaf("a").split("a", "b", Direction::Up, "s");
        assert_eq!(up.panes(), ["b", "a"]);
        assert!(matches!(
            up,
            Node::Split {
                orientation: Orientation::Vertical,
                ..
            }
        ));
    }

    #[test]
    fn a_checkpoint_tree_with_a_repeated_pane_or_a_bad_ratio_is_refused() {
        let repeated: Node = serde_json::from_value(json!({"type":"split","id":"s","orientation":"vertical",
            "ratio":0.3,"first":{"type":"leaf","paneId":"a"},"second":{"type":"leaf","paneId":"a"}}))
        .unwrap();
        assert!(!repeated.valid());
        let mut deep = Node::leaf("p0");
        for i in 1..=17 {
            deep = deep.split(
                &format!("p{}", i - 1),
                &format!("p{i}"),
                Direction::Down,
                &format!("s{i}"),
            );
        }
        assert!(!deep.valid());
        assert_eq!(Node::shown_ratio(f64::NAN), 0.5);
        assert_eq!(Node::shown_ratio(0.9), 0.85);
    }

    #[test]
    fn can_split_enforces_max_depth_per_pane() {
        let mut tree = Node::leaf("p0");
        for i in 1..=MAX_DEPTH {
            let parent = format!("p{}", i - 1);
            assert!(tree.can_split(&parent));
            tree = tree.split(
                &parent,
                &format!("p{i}"),
                Direction::Right,
                &format!("s{i}"),
            );
        }
        assert!(tree.valid());
        assert_eq!(tree.pane_depth("p0"), Some(1));
        assert_eq!(tree.pane_depth(&format!("p{MAX_DEPTH}")), Some(MAX_DEPTH));
        assert!(!tree.can_split(&format!("p{MAX_DEPTH}")));
        assert!(tree.can_split("p1"));
    }
}
