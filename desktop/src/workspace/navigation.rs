//! Back and Forward through reading positions (A10, A11), the state functions
//! of `useViewNavigationHistory.ts`. Each tab owns one history for the document
//! it shows, so no step leaks into another tab, and a new document starts empty.
//!
//! The reader settles its live anchor a second after it stops moving. A settle
//! that lands at least three rows from the previous resting place (any row after
//! an explicit jump) pushes that place onto Back and clears Forward: a new
//! navigation branches. Rows are pages until facing layouts arrive (M15).
use crate::layout::Anchor;
use std::time::Duration;

pub const MAX_ENTRIES: usize = 50;
pub const SETTLE: Duration = Duration::from_millis(1000);
const FAR_ROWS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Distance {
    Far,
    Any,
}

#[derive(Clone, Debug, PartialEq)]
pub struct History {
    /// The document this history belongs to (`sessionKey`).
    key: Option<u64>,
    back: Vec<Anchor>,
    forward: Vec<Anchor>,
    rest: Option<Anchor>,
    min_distance: Distance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Back,
    Forward,
}

fn clamp(page: usize, total: usize) -> usize {
    page.clamp(1, total.max(1))
}

fn same_row(a: usize, b: usize, total: usize) -> bool {
    clamp(a, total) == clamp(b, total)
}

fn records(from: usize, to: usize, distance: Distance, total: usize) -> bool {
    if same_row(from, to, total) {
        return false;
    }
    distance == Distance::Any || clamp(from, total).abs_diff(clamp(to, total)) >= FAR_ROWS
}

fn push(stack: &mut Vec<Anchor>, anchor: Anchor, total: usize) {
    if let Some(top) = stack.last_mut()
        && same_row(top.page, anchor.page, total)
    {
        *top = anchor;
        return;
    }
    stack.push(anchor);
    if stack.len() > MAX_ENTRIES {
        stack.drain(..stack.len() - MAX_ENTRIES);
    }
}

fn top_other_row(stack: &[Anchor], here: usize, total: usize) -> Option<usize> {
    stack
        .iter()
        .rposition(|entry| !same_row(entry.page, here, total))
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
            .chain(self.rest.iter_mut())
        {
            anchor.page = place(anchor.page);
        }
    }

    /// This history for `key`, or an empty one when it belonged to another document.
    fn resolve(&mut self, key: u64) {
        if self.key != Some(key) {
            *self = Self::new(Some(key));
        }
    }

    /// The live position settled (`settleViewNavigationHistoryState`).
    pub fn settle(&mut self, key: u64, live: Anchor, total: usize, next: Distance) {
        self.resolve(key);
        if let Some(rest) = self.rest.take()
            && records(rest.page, live.page, self.min_distance, total)
        {
            push(&mut self.back, rest, total);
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
    pub fn initial(&mut self, key: u64, live: Anchor) {
        self.resolve(key);
        if self.rest.is_none() {
            self.rest = Some(live);
        }
    }

    /// An explicit jump (bookmark, thumbnail, annotation) records from any distance: the place
    /// left settles now.
    pub fn explicit_jump(&mut self, key: u64, live: Anchor, total: usize) {
        self.settle(key, live, total, Distance::Any);
    }

    /// Keep the place before the first hit until the reader settles again.
    pub fn search_jump(&mut self, key: u64, live: Anchor, total: usize) {
        if self.key != Some(key) || self.min_distance == Distance::Far {
            self.explicit_jump(key, live, total);
        }
    }

    fn peek(&self, step: Step, here: usize, total: usize) -> Option<(bool, usize)> {
        if total < 1 {
            return None;
        }
        let pending = self
            .rest
            .as_ref()
            .is_some_and(|rest| records(rest.page, here, self.min_distance, total));
        match step {
            Step::Back if pending => Some((true, 0)),
            Step::Back => top_other_row(&self.back, here, total).map(|i| (false, i)),
            Step::Forward if pending => None,
            Step::Forward => top_other_row(&self.forward, here, total).map(|i| (false, i)),
        }
    }

    pub fn can(&self, key: Option<u64>, step: Step, here: usize, total: usize) -> bool {
        key.is_some() && self.key == key && self.peek(step, here, total).is_some()
    }

    /// Moves one entry back or forward from `live`; returns where to go, clamped into the document.
    pub fn step(&mut self, key: u64, step: Step, live: Anchor, total: usize) -> Option<Anchor> {
        self.resolve(key);
        let here = clamp(live.page, total);
        let (rest, index) = self.peek(step, here, total)?;
        let target = match (step, rest) {
            (Step::Back, true) => {
                self.forward = vec![live];
                self.rest?
            }
            (Step::Back, false) => {
                let target = self.back[index];
                self.back.truncate(index);
                push(&mut self.forward, live, total);
                target
            }
            (Step::Forward, _) => {
                let target = self.forward[index];
                self.forward.truncate(index);
                push(&mut self.back, live, total);
                target
            }
        };
        self.rest = None;
        self.min_distance = Distance::Far;
        Some(Anchor {
            page: clamp(target.page, total),
            ..target
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(page: usize) -> Anchor {
        Anchor {
            page_y_fraction: 0.25,
            ..Anchor::page_start(page)
        }
    }

    #[test]
    fn stepping_through_search_hits_remembers_one_start_but_other_jumps_keep_each_stop() {
        let mut hits = History::default();
        hits.initial(1, at(1));
        let mut other = hits.clone();
        for page in [1, 2, 4] {
            hits.search_jump(1, at(page), 8);
            other.explicit_jump(1, at(page), 8);
        }
        for history in [&mut hits, &mut other] {
            history.settle(1, at(6), 8, Distance::Far);
        }
        assert_eq!(other.step(1, Step::Back, at(6), 8), Some(at(4)));
        assert_eq!(hits.step(1, Step::Back, at(6), 8), Some(at(1)));
        assert!(!hits.can(Some(1), Step::Back, 1, 8));
        assert_eq!(hits.step(1, Step::Forward, at(1), 8), Some(at(6)));
    }

    #[test]
    fn back_returns_to_the_prior_anchor_forward_replays_and_a_new_jump_branches() {
        let mut history = History::default();
        history.initial(1, at(2));
        // A nearby scroll is not a navigation.
        history.settle(1, at(3), 80, Distance::Far);
        assert!(!history.can(Some(1), Step::Back, 3, 80));
        history.settle(1, at(40), 80, Distance::Far);
        assert!(history.can(Some(1), Step::Back, 40, 80));
        let back = history.step(1, Step::Back, at(40), 80).unwrap();
        assert_eq!(back, at(3));
        assert!(history.can(Some(1), Step::Forward, 3, 80));
        history.initial(1, at(3));
        let forward = history.step(1, Step::Forward, at(3), 80).unwrap();
        assert_eq!(forward.page, 40);
        // Back again, then a new far jump: Forward is gone.
        history.initial(1, at(40));
        history.step(1, Step::Back, at(40), 80).unwrap();
        history.initial(1, at(3));
        history.settle(1, at(70), 80, Distance::Far);
        assert!(!history.can(Some(1), Step::Forward, 70, 80));
        assert_eq!(history.step(1, Step::Back, at(70), 80).unwrap().page, 3);
    }

    #[test]
    fn immediate_page_input_after_back_hides_the_abandoned_forward_entry() {
        let mut history = History::default();
        assert!(history.needs_rest(1));
        history.initial(1, at(1));
        assert!(!history.needs_rest(1));
        assert_eq!(history.step(1, Step::Back, at(9), 12), Some(at(1)));
        assert!(history.needs_rest(1));
        history.initial(1, at(1));
        assert!(history.can(Some(1), Step::Forward, 1, 12));
        // No settle timer has run yet.
        assert!(!history.can(Some(1), Step::Forward, 6, 12));
        assert!(history.step(1, Step::Forward, at(6), 12).is_none());
        assert_eq!(history.step(1, Step::Back, at(6), 12), Some(at(1)));
        assert!(history.needs_rest(2));
    }

    #[test]
    fn another_document_or_tab_never_sees_this_history_and_jumps_record_from_any_distance() {
        let mut history = History::default();
        history.initial(1, at(10));
        history.explicit_jump(1, at(10), 80);
        history.settle(1, at(11), 80, Distance::Far);
        assert!(history.can(Some(1), Step::Back, 11, 80));
        assert!(!history.can(Some(2), Step::Back, 11, 80));
        assert!(history.step(2, Step::Back, at(11), 80).is_none());
        assert!(
            !history.can(Some(1), Step::Back, 11, 80),
            "a new document starts empty"
        );
        // Clamped into a shorter document.
        let mut short = History::default();
        short.initial(3, at(70));
        short.settle(3, at(1), 80, Distance::Far);
        assert_eq!(short.step(3, Step::Back, at(1), 5).unwrap().page, 5);
        let mut long = History::default();
        long.initial(4, at(1));
        for page in (4..400).step_by(4) {
            long.settle(4, at(page), 500, Distance::Far);
        }
        assert_eq!(long.back.len(), MAX_ENTRIES);
    }
}
