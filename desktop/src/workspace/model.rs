//! One window's tabs and panes, ported from `useEditorPanesManager.ts`: every
//! tab sits in exactly one pane, each pane shows one of its tabs, and one pane
//! is in front. The tab views themselves live with the window; this is the
//! topology a checkpoint records and a transfer changes.
use super::layout::{Direction, MAX_PANES, Node};
use crate::store::fsio;

#[derive(Clone, Debug, PartialEq)]
pub struct Pane {
    pub id: String,
    pub tabs: Vec<String>,
    pub active: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub panes: Vec<Pane>,
    pub layout: Node,
    pub active_pane: String,
    /// Most recently used panes first: where focus goes when a pane closes.
    mru: Vec<String>,
}

/// What taking a tab out of its pane left behind (`takeTabFromPane`).
#[derive(Debug, PartialEq)]
pub enum Removed {
    /// Another tab of the pane is in front, or the tab was not shown.
    Kept,
    /// The pane had no other tab and closed.
    PaneClosed,
    /// The window's last pane is empty: the caller puts a new blank tab there.
    NeedsPlaceholder(String),
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}-{}", fsio::random_hex(8))
}

impl Model {
    pub fn new() -> Self {
        let pane = new_id("pane");
        Self {
            panes: vec![Pane {
                id: pane.clone(),
                tabs: Vec::new(),
                active: None,
            }],
            layout: Node::leaf(&pane),
            active_pane: pane.clone(),
            mru: vec![pane],
        }
    }

    /// A restored graph. Panes the layout does not name and tabs in no pane are dropped, as
    /// `normalizeEditorPanesState` does; `None` when nothing usable is left.
    pub fn restore(
        layout: Option<Node>,
        panes: Vec<Pane>,
        active_pane: Option<&str>,
    ) -> Option<Self> {
        let mut panes: Vec<Pane> = panes
            .into_iter()
            .take(MAX_PANES)
            .map(|mut pane| {
                let mut seen = Vec::new();
                pane.tabs.retain(|tab| {
                    let fresh = !seen.contains(tab);
                    seen.push(tab.clone());
                    fresh
                });
                if pane
                    .active
                    .as_ref()
                    .is_none_or(|tab| !pane.tabs.contains(tab))
                {
                    pane.active = pane.tabs.first().cloned();
                }
                pane
            })
            .collect();
        // A tab named by two panes stays in the first.
        let mut claimed = Vec::<String>::new();
        for pane in &mut panes {
            pane.tabs.retain(|tab| !claimed.contains(tab));
            claimed.extend(pane.tabs.iter().cloned());
            if pane
                .active
                .as_ref()
                .is_none_or(|tab| !pane.tabs.contains(tab))
            {
                pane.active = pane.tabs.first().cloned();
            }
        }
        let ids: Vec<String> = panes.iter().map(|pane| pane.id.clone()).collect();
        let layout = layout
            .filter(Node::valid)
            .and_then(|layout| layout.prune(&ids));
        let layout = match layout {
            Some(layout) => layout,
            None => Node::leaf(ids.first()?),
        };
        let order = layout.panes();
        panes.retain(|pane| order.contains(&pane.id));
        panes.sort_by_key(|pane| order.iter().position(|id| *id == pane.id));
        let active_pane = active_pane
            .filter(|id| order.iter().any(|pane| pane == id))
            .map(str::to_owned)
            .unwrap_or_else(|| order[0].clone());
        Some(Self {
            mru: vec![active_pane.clone()],
            panes,
            layout,
            active_pane,
        })
    }

    pub fn pane(&self, id: &str) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    fn pane_mut(&mut self, id: &str) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|pane| pane.id == id)
    }

    pub fn pane_of(&self, tab: &str) -> Option<&Pane> {
        self.panes
            .iter()
            .find(|pane| pane.tabs.iter().any(|t| t == tab))
    }

    pub fn active_tab(&self) -> Option<&String> {
        self.pane(&self.active_pane)?.active.as_ref()
    }

    /// Every tab: layout order, then pane order (`collectMergeTabOrder`).
    pub fn tabs(&self) -> Vec<String> {
        self.layout
            .panes()
            .iter()
            .filter_map(|id| self.pane(id))
            .flat_map(|pane| pane.tabs.iter().cloned())
            .collect()
    }

    fn touch(&mut self, pane: &str) {
        self.mru.retain(|id| id != pane);
        self.mru.insert(0, pane.to_owned());
    }

    pub fn activate_pane(&mut self, pane: &str) {
        let Some(found) = self.pane_mut(pane) else {
            return;
        };
        if found.active.is_none() {
            found.active = found.tabs.first().cloned();
        }
        self.active_pane = pane.to_owned();
        self.touch(pane);
    }

    pub fn activate(&mut self, tab: &str) {
        let Some(pane) = self.pane_of(tab).map(|pane| pane.id.clone()) else {
            return;
        };
        if let Some(found) = self.pane_mut(&pane) {
            found.active = Some(tab.to_owned());
        }
        self.activate_pane(&pane);
    }

    /// Adds `tab` at the end of `pane`, or of the pane in front (`createTab`).
    pub fn insert(&mut self, tab: String, pane: Option<&str>, activate: bool) {
        let pane = pane
            .filter(|id| self.pane(id).is_some())
            .unwrap_or(&self.active_pane)
            .to_owned();
        let found = self.pane_mut(&pane).expect("the pane in front exists");
        found.tabs.push(tab.clone());
        if activate || found.active.is_none() {
            found.active = Some(tab);
        }
        if activate {
            self.activate_pane(&pane);
        }
    }

    /// A completion belongs to the source pane. Only show it if the reader stayed on the source.
    pub fn insert_scan_output(&mut self, source: &str, requested_here: bool) -> String {
        let pane = self.pane_of(source).map(|pane| pane.id.clone());
        let show = requested_here && self.active_tab().is_some_and(|tab| tab == source);
        let output = new_id("tab");
        self.insert(output.clone(), pane.as_deref(), show);
        output
    }

    /// Takes `tab` out of its pane. The nearest tab to its right, else to its left, replaces it when it
    /// was shown. An emptied pane closes unless it is the last one.
    pub fn remove(&mut self, tab: &str) -> Option<Removed> {
        let pane = self.pane_of(tab)?.id.clone();
        let found = self.pane_mut(&pane)?;
        let index = found.tabs.iter().position(|t| t == tab)?;
        found.tabs.remove(index);
        if found.active.as_deref() == Some(tab) {
            found.active = found
                .tabs
                .get(index)
                .or_else(|| index.checked_sub(1).and_then(|i| found.tabs.get(i)))
                .cloned();
        }
        if !found.tabs.is_empty() {
            return Some(Removed::Kept);
        }
        if self.close_pane(&pane) {
            return Some(Removed::PaneClosed);
        }
        Some(Removed::NeedsPlaceholder(pane))
    }

    /// Closes an empty pane; never the last (`closePane`).
    fn close_pane(&mut self, pane: &str) -> bool {
        if self.panes.len() <= 1 {
            return false;
        }
        self.panes.retain(|p| p.id != pane);
        self.mru.retain(|id| id != pane);
        if let Some(layout) = self.layout.clone().remove(pane) {
            self.layout = layout;
        }
        if self.active_pane == pane {
            let next = self
                .mru
                .iter()
                .find(|id| self.pane(id).is_some())
                .cloned()
                .unwrap_or_else(|| self.panes[0].id.clone());
            self.activate_pane(&next);
        }
        true
    }

    /// Reorders a tab inside its pane (`moveTabWithinPane`).
    pub fn move_within(&mut self, tab: &str, delta: isize) -> bool {
        let Some(pane) = self.pane_of(tab).map(|pane| pane.id.clone()) else {
            return false;
        };
        let found = self.pane_mut(&pane).unwrap();
        let from = found.tabs.iter().position(|t| t == tab).unwrap();
        let to = from as isize + delta;
        if to < 0 || to as usize >= found.tabs.len() {
            return false;
        }
        let moved = found.tabs.remove(from);
        found.tabs.insert(to as usize, moved);
        true
    }

    /// Moves `tab` into `pane` before `index` (at the end without one) and brings it to the front
    /// there (`moveTabToPane`). The pane it left closes when it empties, unless it is the last.
    pub fn move_to(&mut self, tab: &str, pane: &str, index: Option<usize>) -> bool {
        let Some(source) = self.pane_of(tab).map(|pane| pane.id.clone()) else {
            return false;
        };
        if self.pane(pane).is_none() {
            return false;
        }
        if source == pane {
            let found = self.pane_mut(pane).unwrap();
            let from = found.tabs.iter().position(|t| t == tab).unwrap();
            let moved = found.tabs.remove(from);
            // `index` counts the tabs before the move.
            let to = index
                .map_or(found.tabs.len(), |i| if i > from { i - 1 } else { i })
                .min(found.tabs.len());
            found.tabs.insert(to, moved);
        } else {
            let left = self.pane_mut(&source).unwrap();
            let from = left.tabs.iter().position(|t| t == tab).unwrap();
            left.tabs.remove(from);
            if left.active.as_deref() == Some(tab) {
                left.active = left
                    .tabs
                    .get(from)
                    .or_else(|| from.checked_sub(1).and_then(|i| left.tabs.get(i)))
                    .cloned();
            }
            let emptied = left.tabs.is_empty();
            let found = self.pane_mut(pane).unwrap();
            let to = index.map_or(found.tabs.len(), |i| i.min(found.tabs.len()));
            found.tabs.insert(to, tab.to_owned());
            if emptied {
                self.close_pane(&source);
            }
        }
        self.activate(tab);
        true
    }

    pub fn can_split_pane(&self, target: &str) -> bool {
        self.panes.len() < MAX_PANES && self.layout.can_split(target)
    }

    pub fn can_split(&self) -> bool {
        self.can_split_pane(&self.active_pane)
    }

    /// A new empty pane on the `direction` side of `target` (`splitPane`); the caller fills it.
    pub fn split_pane(&mut self, target: &str, direction: Direction) -> Option<String> {
        if !self.can_split_pane(target) || self.pane(target).is_none() {
            return None;
        }
        let pane = new_id("pane");
        self.layout = self
            .layout
            .clone()
            .split(target, &pane, direction, &new_id("split"));
        self.panes.push(Pane {
            id: pane.clone(),
            tabs: Vec::new(),
            active: None,
        });
        let order = self.layout.panes();
        self.panes
            .sort_by_key(|p| order.iter().position(|id| *id == p.id));
        self.touch(&pane);
        Some(pane)
    }

    /// The tab `delta` places from the one in front, wrapping (`cycleTab`).
    pub fn cycle(&self, delta: isize) -> Option<String> {
        let tabs = self.tabs();
        let current = self.active_tab()?;
        if tabs.len() <= 1 {
            return None;
        }
        let index = tabs.iter().position(|t| t == current)? as isize;
        let len = tabs.len() as isize;
        tabs.get((index + delta).rem_euclid(len) as usize).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(model: &Model) -> Vec<Vec<String>> {
        model.panes.iter().map(|pane| pane.tabs.clone()).collect()
    }

    #[test]
    fn closing_a_shown_tab_shows_its_right_neighbour_then_its_left_and_an_empty_pane_closes() {
        let mut model = Model::new();
        for tab in ["a", "b", "c"] {
            model.insert(tab.into(), None, true);
        }
        model.activate("b");
        assert_eq!(model.remove("b"), Some(Removed::Kept));
        assert_eq!(model.active_tab().map(String::as_str), Some("c"));
        model.remove("c");
        assert_eq!(model.active_tab().map(String::as_str), Some("a"));
        let active = model.active_pane.clone();
        let right = model.split_pane(&active, Direction::Right).unwrap();
        model.insert("d".into(), Some(&right), true);
        assert_eq!(model.active_pane, right);
        assert_eq!(model.tabs(), ["a", "d"]);
        assert_eq!(model.cycle(1).as_deref(), Some("a"));
        assert_eq!(model.remove("d"), Some(Removed::PaneClosed));
        assert_eq!(model.panes.len(), 1);
        assert_eq!(model.active_tab().map(String::as_str), Some("a"));
        let only = model.panes[0].id.clone();
        assert_eq!(model.remove("a"), Some(Removed::NeedsPlaceholder(only)));
        assert_eq!(model.remove("missing"), None);
    }

    #[test]
    fn a_closed_pane_gives_way_to_the_one_used_before_and_no_tab_is_in_two_panes() {
        let mut model = Model::new();
        model.insert("a".into(), None, true);
        let first = model.active_pane.clone();
        let second = model.split_pane(&first, Direction::Right).unwrap();
        model.insert("b".into(), Some(&second), true);
        let third = model.split_pane(&second, Direction::Right).unwrap();
        model.insert("c".into(), Some(&third), true);
        model.activate("b");
        model.activate("c");
        assert_eq!(model.remove("c"), Some(Removed::PaneClosed));
        assert_eq!(model.active_pane, second);

        let mut panes = model.panes.clone();
        panes[1].tabs.push("a".into());
        let restored = Model::restore(Some(model.layout.clone()), panes, Some(&second)).unwrap();
        assert_eq!(ids(&restored), [["a"], ["b"]]);
    }

    #[test]
    fn a_tab_moves_between_panes_and_its_emptied_pane_closes() {
        let mut model = Model::new();
        for tab in ["a", "b", "c"] {
            model.insert(tab.into(), None, true);
        }
        let first = model.panes[0].id.clone();
        let right = model.split_pane(&first, Direction::Right).unwrap();
        model.insert("d".into(), Some(&right), true);
        // Into another pane before its first tab; the shown tab of the source moves on.
        assert!(model.move_to("c", &right, Some(0)));
        assert_eq!(ids(&model), [vec!["a", "b"], vec!["c", "d"]]);
        assert_eq!(model.active_tab().map(String::as_str), Some("c"));
        assert_eq!(model.pane(&first).unwrap().active.as_deref(), Some("b"));
        // Within a pane, to the end.
        assert!(model.move_to("a", &first, None));
        assert_eq!(ids(&model), [vec!["b", "a"], vec!["c", "d"]]);
        // Onto a new pane above the right one; the left pane keeps its last tab.
        let up = model.split_pane(&right, Direction::Up).unwrap();
        assert!(model.move_to("a", &up, None));
        assert!(model.move_to("b", &up, None));
        assert_eq!(model.panes.len(), 2, "the emptied left pane closed");
        assert_eq!(ids(&model), [vec!["a", "b"], vec!["c", "d"]]);
        assert_eq!(model.layout.panes(), [up.clone(), right]);
        assert!(!model.move_to("missing", &up, None));
    }

    #[test]
    fn a_cleanup_only_replaces_the_view_of_its_own_active_source() {
        let mut model = Model::new();
        model.insert("scan".into(), None, true);
        let orphan = model.insert_scan_output("scan", false);
        assert_eq!(model.active_tab().map(String::as_str), Some("scan"));
        assert_eq!(model.cycle(1), Some(orphan));
        let foreground = model.insert_scan_output("scan", true);
        assert_eq!(model.active_tab(), Some(&foreground));

        model.insert("reader".into(), None, true);
        let background = model.insert_scan_output("scan", true);
        assert_eq!(model.active_tab().map(String::as_str), Some("reader"));
        assert_eq!(model.cycle(1), Some(background));

        model.activate("scan");
        let active = model.active_pane.clone();
        let right = model.split_pane(&active, Direction::Right).unwrap();
        model.insert("other".into(), Some(&right), true);
        let result = model.insert_scan_output("scan", true);
        assert_eq!(model.active_tab().map(String::as_str), Some("other"));
        let source = model.pane_of("scan").unwrap();
        assert_eq!(source.active.as_deref(), Some("scan"));
        assert_eq!(source.tabs.last(), Some(&result));
    }

    #[test]
    fn reordering_stays_inside_the_pane_and_restored_graphs_drop_what_they_cannot_place() {
        let mut model = Model::new();
        for tab in ["a", "b"] {
            model.insert(tab.into(), None, false);
        }
        assert!(model.move_within("a", 1));
        assert!(!model.move_within("a", 1));
        assert_eq!(ids(&model), [["b", "a"]]);
        let left = model.panes[0].id.clone();
        let restored = Model::restore(
            Some(Node::leaf(&left)),
            vec![
                Pane {
                    id: left.clone(),
                    tabs: vec!["a".into(), "a".into(), "b".into()],
                    active: Some("zz".into()),
                },
                Pane {
                    id: "orphan".into(),
                    tabs: vec!["c".into()],
                    active: None,
                },
            ],
            Some("orphan"),
        )
        .unwrap();
        assert_eq!(ids(&restored), [["a", "b"]]);
        assert_eq!(restored.active_tab().map(String::as_str), Some("a"));
        assert_eq!(restored.active_pane, left);
        assert!(Model::restore(None, Vec::new(), None).is_none());
    }

    #[test]
    fn split_pane_refuses_splits_beyond_max_depth_so_layouts_stay_valid() {
        let mut model = Model::new();
        let root = model.active_pane.clone();
        let mut deepest = root.clone();
        let mut shallow = None;
        for step in 0..super::super::layout::MAX_DEPTH {
            let next = model
                .split_pane(&deepest, Direction::Right)
                .expect("split within MAX_DEPTH succeeds");
            if step == 0 {
                shallow = Some(deepest.clone());
            }
            deepest = next;
        }
        assert!(model.layout.valid());
        assert!(model.panes.len() < MAX_PANES);
        assert!(!model.can_split_pane(&deepest));
        assert!(model.split_pane(&deepest, Direction::Right).is_none());
        assert!(model.layout.valid());

        // A shallower sibling pane in the same layout can still split.
        let shallow = shallow.unwrap();
        assert!(model.can_split_pane(&shallow));
        assert!(model.split_pane(&shallow, Direction::Down).is_some());
        assert!(model.layout.valid());
    }
}
