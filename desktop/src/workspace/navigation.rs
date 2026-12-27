//! Back and Forward through reading positions (A10, A11), the state functions
//! of `useViewNavigationHistory.ts`. Each tab owns one history for the document
//! it shows, so no step leaks into another tab, and a new document starts empty.
//!
//! The reader settles its live anchor a second after it stops moving. A settle
//! that lands at least three rows from the previous resting place (any new point after
//! an explicit jump) pushes that place onto Back and clears Forward: a new
//! navigation branches. A two-page view counts its spreads.
use crate::layout::{Anchor, ViewMode};
use std::time::Duration;

pub const MAX_ENTRIES: usize = 200;
pub const SETTLE: Duration = Duration::from_millis(1000);
const FAR_ROWS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Distance {
    Far,
    Any,
}

/// A jump can mark one leaf while its reading edge lies on the other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub page: usize,
    pub anchor: Anchor,
    pub keep: [bool; 2],
}

impl From<Anchor> for Target {
    fn from(anchor: Anchor) -> Self {
        Self {
            page: anchor.page,
            anchor,
            keep: [false; 2],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct History {
    /// The document this history belongs to (`sessionKey`).
    key: Option<u64>,
    back: Vec<(Target, Distance)>,
    forward: Vec<(Target, Distance)>,
    rest: Option<Target>,
    min_distance: Distance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Back,
    Forward,
}

/// How a view of `total` pages lays them out in rows.
#[derive(Clone, Copy, Debug)]
pub struct Rows {
    pub mode: ViewMode,
    pub total: usize,
}

impl Rows {
    fn clamp(self, page: usize) -> usize {
        page.clamp(1, self.total.max(1))
    }

    /// `getRowIndex`.
    fn index(self, page: usize) -> usize {
        let page = self.clamp(page);
        match self.mode {
            ViewMode::Single => page - 1,
            ViewMode::Facing => (page - 1) / 2,
            ViewMode::FacingFirstSingle => page / 2,
        }
    }

    pub(crate) fn same(self, a: usize, b: usize) -> bool {
        self.index(a) == self.index(b)
    }

    fn leaf(self, target: Target) -> usize {
        self.clamp(if self.same(target.page, target.anchor.page) {
            target.page
        } else {
            target.anchor.page
        })
    }

    fn records(self, from: Target, to: Target, distance: Distance) -> bool {
        match distance {
            Distance::Far => {
                self.index(from.anchor.page)
                    .abs_diff(self.index(to.anchor.page))
                    >= FAR_ROWS
            }
            Distance::Any => {
                self.leaf(from) != self.leaf(to)
                    || from.anchor.page != to.anchor.page
                    || (from.anchor.page_x_fraction - to.anchor.page_x_fraction).abs() > 1e-9
                    || (from.anchor.page_y_fraction - to.anchor.page_y_fraction).abs() > 1e-9
                    || from.anchor.pointer_y != to.anchor.pointer_y
                    || from.anchor.affinity != to.anchor.affinity
            }
        }
    }
}

fn push(stack: &mut Vec<(Target, Distance)>, anchor: Target, distance: Distance, rows: Rows) {
    if distance == Distance::Far
        && let Some((last, Distance::Far)) = stack.last_mut()
        && rows.same(last.anchor.page, anchor.anchor.page)
    {
        *last = anchor;
        return;
    }
    stack.push((anchor, distance));
    if stack.len() > MAX_ENTRIES {
        stack.remove(0);
    }
}

fn prior(stack: &[(Target, Distance)], here: Target, rows: Rows) -> Option<usize> {
    stack.iter().rposition(|&(entry, distance)| match distance {
        // When the indicator has advanced, the preceding row is still
        // under the reading edge. Back skips that sliver as well.
        Distance::Any if rows.same(here.page, here.anchor.page) => {
            rows.records(entry, here, distance)
        }
        _ => !rows.same(entry.anchor.page, here.anchor.page),
    })
}

impl Default for History {
    fn default() -> Self {
        Self::new(None)
    }
}

impl History {
    pub fn new(key: Option<u64>) -> Self {
        Self {
            key,
            back: Vec::new(),
            forward: Vec::new(),
            rest: None,
            min_distance: Distance::Far,
        }
    }

    /// The pages moved (M18): every entry follows its page through `place`, one-based to one-based.
    pub fn follow(&mut self, place: &dyn Fn(usize) -> usize) {
        for anchor in self
            .back
            .iter_mut()
            .chain(self.forward.iter_mut())
            .map(|(anchor, _)| anchor)
            .chain(self.rest.iter_mut())
        {
            anchor.page = place(anchor.page);
            anchor.anchor.page = place(anchor.anchor.page);
        }
    }

    /// This history for `key`, or an empty one when it belonged to another document.
    fn resolve(&mut self, key: u64) {
        if self.key != Some(key) {
            *self = Self::new(Some(key));
        }
    }

    /// The live position settled (`settleViewNavigationHistoryState`).
    pub fn settle(&mut self, key: u64, live: Target, rows: Rows, next: Distance) {
        self.resolve(key);
        if let Some(rest) = self.rest.take()
            && rows.records(rest, live, self.min_distance)
        {
            push(&mut self.back, rest, self.min_distance, rows);
            self.forward.clear();
        }
        self.rest = Some(live);
        self.min_distance = next;
    }

    /// A step clears the baseline. The first frame at its destination must
    /// supply it before another input can branch the history.
    pub fn needs_rest(&self, key: u64) -> bool {
        self.key != Some(key) || self.rest.is_none()
    }

    /// The first resting place after an open, restore or step.
    pub fn initial(&mut self, key: u64, live: Target) {
        self.resolve(key);
        if self.rest.is_none() {
            self.rest = Some(live);
        }
    }

    /// An explicit jump (bookmark, thumbnail, annotation) records the exact position: the place
    /// left settles now.
    pub fn explicit_jump(&mut self, key: u64, live: Target, rows: Rows) {
        self.settle(key, live, rows, Distance::Any);
    }

    /// Keep the place before the first hit until the reader settles again.
    pub fn search_jump(&mut self, key: u64, live: Target, rows: Rows) {
        if self.key != Some(key) || self.min_distance == Distance::Far {
            self.explicit_jump(key, live, rows);
        }
    }

    fn peek(&self, step: Step, here: Target, rows: Rows) -> Option<(bool, usize)> {
        if rows.total < 1 {
            return None;
        }
        let pending = self
            .rest
            .as_ref()
            .is_some_and(|rest| rows.records(*rest, here, self.min_distance));
        match step {
            Step::Back if pending => Some((true, 0)),
            Step::Back => prior(&self.back, here, rows).map(|i| (false, i)),
            Step::Forward if pending => None,
            Step::Forward => prior(&self.forward, here, rows).map(|i| (false, i)),
        }
    }

    pub fn can(&self, key: Option<u64>, step: Step, here: Target, rows: Rows) -> bool {
        self.target(key, step, here, rows).is_some()
    }

    /// The page a step from `here` leads to.
    pub fn target(&self, key: Option<u64>, step: Step, here: Target, rows: Rows) -> Option<usize> {
        if key.is_none() || self.key != key {
            return None;
        }
        let (rest, index) = self.peek(step, here, rows)?;
        let anchor = match step {
            Step::Back if rest => self.rest.as_ref()?,
            Step::Back => &self.back[index].0,
            Step::Forward => &self.forward[index].0,
        };
        Some(rows.leaf(*anchor))
    }

    /// Moves one entry back or forward from `live`; returns where to go, clamped into the document.
    pub fn step(&mut self, key: u64, step: Step, live: Target, rows: Rows) -> Option<Target> {
        self.resolve(key);
        let (rest, index) = self.peek(step, live, rows)?;
        let target = match (step, rest) {
            (Step::Back, true) => {
                self.forward = vec![(live, self.min_distance)];
                self.rest?
            }
            (Step::Back, false) => {
                let (target, distance) = self.back[index];
                self.back.truncate(index);
                push(&mut self.forward, live, distance, rows);
                target
            }
            (Step::Forward, _) => {
                let (target, distance) = self.forward[index];
                self.forward.truncate(index);
                push(&mut self.back, live, distance, rows);
                target
            }
        };
        self.rest = None;
        self.min_distance = Distance::Far;
        let mut target = target;
        target.anchor.page = rows.clamp(target.anchor.page);
        target.page = rows.leaf(target);
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn single(total: usize) -> Rows {
        Rows {
            mode: ViewMode::Single,
            total,
        }
    }

    #[test]
    fn a_two_page_view_counts_spreads() {
        for (mode, same, near, far) in [
            (ViewMode::Facing, (3, 4), (3, 8), (3, 9)),
            (ViewMode::FacingFirstSingle, (2, 3), (2, 7), (2, 8)),
        ] {
            let rows = Rows { mode, total: 40 };
            let jump = |(from, to): (usize, usize)| {
                let mut history = History::default();
                history.initial(1, at(from));
                history.explicit_jump(1, at(from), rows);
                history.can(Some(1), Step::Back, at(to), rows)
            };
            let scroll = |(from, to): (usize, usize)| {
                let mut history = History::default();
                history.initial(1, at(from));
                history.settle(1, at(to), rows, Distance::Far);
                history.can(Some(1), Step::Back, at(to), rows)
            };
            assert!(jump(same), "{mode:?}: the other page of the same spread");
            assert!(jump(near) && !scroll(near), "{mode:?}");
            assert!(scroll(far), "{mode:?}");
        }
    }

    fn at(page: usize) -> Target {
        Anchor {
            page_y_fraction: 0.25,
            ..Anchor::page_start(page)
        }
        .into()
    }

    #[test]
    fn stepping_through_search_hits_remembers_one_start_but_other_jumps_keep_each_stop() {
        let mut hits = History::default();
        hits.initial(1, at(1));
        let mut other = hits.clone();
        for page in [1, 2, 4] {
            hits.search_jump(1, at(page), single(8));
            other.explicit_jump(1, at(page), single(8));
        }
        for history in [&mut hits, &mut other] {
            history.settle(1, at(6), single(8), Distance::Far);
        }
        assert_eq!(other.step(1, Step::Back, at(6), single(8)), Some(at(4)));
        assert_eq!(hits.step(1, Step::Back, at(6), single(8)), Some(at(1)));
        assert!(!hits.can(Some(1), Step::Back, at(1), single(8)));
        assert_eq!(hits.step(1, Step::Forward, at(1), single(8)), Some(at(6)));
    }

    #[test]
    fn back_returns_to_the_prior_anchor_forward_replays_and_a_new_jump_branches() {
        let mut history = History::default();
        history.initial(1, at(2));
        // A nearby scroll is not a navigation.
        history.settle(1, at(3), single(80), Distance::Far);
        assert!(!history.can(Some(1), Step::Back, at(3), single(80)));
        history.settle(1, at(40), single(80), Distance::Far);
        assert!(history.can(Some(1), Step::Back, at(40), single(80)));
        let back = history.step(1, Step::Back, at(40), single(80)).unwrap();
        assert_eq!(back, at(3));
        assert!(history.can(Some(1), Step::Forward, at(3), single(80)));
        history.initial(1, at(3));
        let forward = history.step(1, Step::Forward, at(3), single(80)).unwrap();
        assert_eq!(forward.page, 40);
        // Back again, then a new far jump: Forward is gone.
        history.initial(1, at(40));
        history.step(1, Step::Back, at(40), single(80)).unwrap();
        history.initial(1, at(3));
        history.settle(1, at(70), single(80), Distance::Far);
        assert!(!history.can(Some(1), Step::Forward, at(70), single(80)));
        assert_eq!(
            history
                .step(1, Step::Back, at(70), single(80))
                .unwrap()
                .page,
            3
        );
    }

    #[test]
    fn immediate_page_input_after_back_hides_the_abandoned_forward_entry() {
        let mut history = History::default();
        assert!(history.needs_rest(1));
        history.initial(1, at(1));
        assert!(!history.needs_rest(1));
        assert_eq!(history.step(1, Step::Back, at(9), single(12)), Some(at(1)));
        assert!(history.needs_rest(1));
        history.initial(1, at(1));
        assert!(history.can(Some(1), Step::Forward, at(1), single(12)));
        // No settle timer has run yet.
        assert!(!history.can(Some(1), Step::Forward, at(6), single(12)));
        assert!(history.step(1, Step::Forward, at(6), single(12)).is_none());
        assert_eq!(history.step(1, Step::Back, at(6), single(12)), Some(at(1)));
        assert!(history.needs_rest(2));
    }

    #[test]
    fn another_document_or_tab_never_sees_this_history_and_jumps_record_from_any_distance() {
        let mut history = History::default();
        history.initial(1, at(10));
        history.explicit_jump(1, at(10), single(80));
        history.settle(1, at(11), single(80), Distance::Far);
        assert!(history.can(Some(1), Step::Back, at(11), single(80)));
        assert!(!history.can(Some(2), Step::Back, at(11), single(80)));
        assert_eq!(
            history.target(Some(2), Step::Back, at(11), single(80)),
            None
        );
        assert!(history.step(2, Step::Back, at(11), single(80)).is_none());
        assert!(
            !history.can(Some(1), Step::Back, at(11), single(80)),
            "a new document starts empty"
        );
        // Clamped into a shorter document.
        let mut short = History::default();
        short.initial(3, at(70));
        short.settle(3, at(1), single(80), Distance::Far);
        assert_eq!(short.target(Some(3), Step::Back, at(1), single(5)), Some(5));
        assert_eq!(short.step(3, Step::Back, at(1), single(5)).unwrap().page, 5);
        let mut long = History::default();
        long.initial(4, at(1));
        for page in (4..1000).step_by(4) {
            long.settle(4, at(page), single(1100), Distance::Far);
        }
        assert_eq!(long.back.len(), MAX_ENTRIES);
    }
}
