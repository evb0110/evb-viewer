//! Back and Forward through reading positions (A10, A11), the state functions
//! of `useViewNavigationHistory.ts`. Each tab owns one history for the document
//! it shows, so no step leaks into another tab, and a new document starts empty.
//!
//! The reader settles its live anchor a second after it stops moving. A settle
//! that lands at least three rows from the previous resting place (any new point after
//! an explicit jump) pushes that place onto Back and clears Forward: a new
//! navigation branches. A two-page view counts its spreads.
use crate::{layout::ViewMode, store::witness};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const MAX_ENTRIES: usize = 200;
pub const SETTLE: Duration = Duration::from_millis(1000);
const FAR_ROWS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Distance {
    Far,
    Any,
}

/// History stores a physical document point, independent of page and view turns.
/// The selected leaf can differ from the sheet under the reading edge.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub page: usize,
    pub sheet: usize,
    pub point: Option<[f64; 2]>,
    /// Only edges originally inside the page can be cut away by a crop.
    pub inside: [bool; 2],
}

/// The version of the file and the revision in the store whose pages the places name.
pub type Pages = (String, u64);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    /// The document this history belongs to (`sessionKey`), for this process only.
    #[serde(skip)]
    key: Option<u64>,
    /// Only in a checkpoint, and until the next start has compared it (`adopt`).
    pages: Option<Pages>,
    back: Vec<(Position, Distance)>,
    forward: Vec<(Position, Distance)>,
    rest: Option<Position>,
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
        self.mode.row_index(page, self.total)
    }

    pub(crate) fn same(self, a: usize, b: usize) -> bool {
        self.index(a) == self.index(b)
    }

    fn leaf(self, target: Position) -> usize {
        self.clamp(if self.same(target.page, target.sheet) {
            target.page
        } else {
            target.sheet
        })
    }

    fn records(self, from: Position, to: Position, distance: Distance) -> bool {
        match distance {
            Distance::Far => self.index(from.sheet).abs_diff(self.index(to.sheet)) >= FAR_ROWS,
            Distance::Any => {
                from.sheet != to.sheet
                    || match (from.point, to.point) {
                        (Some(a), Some(b)) => {
                            a.into_iter().zip(b).any(|(x, y)| (x - y).abs() > 1e-7)
                        }
                        _ => from.point != to.point,
                    }
            }
        }
    }
}

fn push(stack: &mut Vec<(Position, Distance)>, anchor: Position, distance: Distance, rows: Rows) {
    if distance == Distance::Far
        && let Some((last, Distance::Far)) = stack.last_mut()
        && rows.same(last.sheet, anchor.sheet)
    {
        *last = anchor;
        return;
    }
    stack.push((anchor, distance));
    if stack.len() > MAX_ENTRIES {
        stack.remove(0);
    }
}

fn prior(stack: &[(Position, Distance)], here: Position, rows: Rows) -> Option<usize> {
    stack.iter().rposition(|&(entry, distance)| match distance {
        // The indicator can advance while the reading edge stays on the same sheet.
        Distance::Any => rows.records(entry, here, distance),
        Distance::Far => !rows.same(entry.sheet, here.sheet),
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
            pages: None,
            back: Vec::new(),
            forward: Vec::new(),
            rest: None,
            min_distance: Distance::Far,
        }
    }

    /// What a checkpoint keeps of it. One that waits for its document since the last start stays as it is.
    pub fn stored(&self, pages: Option<Pages>) -> Option<Self> {
        let pages = self.key.map_or_else(|| self.pages.clone(), |_| pages);
        let nothing = self.back.is_empty() && self.forward.is_empty();
        (pages.is_some() && !(nothing && self.min_distance == Distance::Far)).then(|| Self {
            key: None,
            pages,
            ..self.clone()
        })
    }

    /// As a checkpoint gave it back.
    pub fn restored(mut self) -> Option<Self> {
        for stack in [&mut self.back, &mut self.forward] {
            stack.drain(..stack.len().saturating_sub(MAX_ENTRIES));
        }
        let stacks = self.back.iter().chain(&self.forward);
        let mut places = stacks.map(|(place, _)| place).chain(&self.rest);
        places
            .all(|place| place.page > 0 && place.sheet > 0)
            .then_some(self)
    }

    /// A restored history joins the document `key`, or goes when that one's pages are not those it names.
    pub fn adopt(&mut self, key: u64, now: Option<Pages>) {
        let Some((version, revision)) = self.pages.take() else {
            return;
        };
        if now.is_some_and(|now| now.1 == revision && witness::same(Some(&now.0), Some(&version))) {
            self.key = Some(key);
        } else {
            *self = Self::default();
        }
    }

    /// A replacement leaf has no connection to the deleted sheet's PDF point. A page whole again has
    /// the points of both halves.
    pub fn follow(&mut self, map: &crate::history::pages::PageMap) {
        for anchor in self
            .back
            .iter_mut()
            .chain(self.forward.iter_mut())
            .map(|(anchor, _)| anchor)
            .chain(self.rest.iter_mut())
        {
            anchor.page = map.locate((anchor.page - 1) as u32) as usize + 1;
            let sheet = (anchor.sheet - 1) as u32;
            anchor.sheet = map.shown_on(sheet).unwrap_or_else(|| {
                anchor.point = None;
                map.locate(sheet)
            }) as usize
                + 1;
        }
    }

    /// This history for `key`, or an empty one when it belonged to another document.
    fn resolve(&mut self, key: u64) {
        if self.key != Some(key) {
            *self = Self::new(Some(key));
        }
    }

    /// The live position settled (`settleViewNavigationHistoryState`).
    pub fn settle(&mut self, key: u64, live: Position, rows: Rows, next: Distance) {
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
    pub fn initial(&mut self, key: u64, live: Position) {
        self.resolve(key);
        if self.rest.is_none() {
            self.rest = Some(live);
        }
    }

    /// An explicit jump (bookmark, thumbnail, annotation) records the exact position: the place
    /// left settles now.
    pub fn explicit_jump(&mut self, key: u64, live: Position, rows: Rows) {
        self.settle(key, live, rows, Distance::Any);
    }

    /// Keep the place before the first hit until the reader settles again.
    pub fn search_jump(&mut self, key: u64, live: Position, rows: Rows) {
        if self.key != Some(key) || self.min_distance == Distance::Far {
            self.explicit_jump(key, live, rows);
        }
    }

    fn peek(&self, step: Step, here: Position, rows: Rows) -> Option<(bool, usize)> {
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

    pub fn can(&self, key: Option<u64>, step: Step, here: Position, rows: Rows) -> bool {
        self.target(key, step, here, rows).is_some()
    }

    /// The page a step from `here` leads to.
    pub fn target(
        &self,
        key: Option<u64>,
        step: Step,
        here: Position,
        rows: Rows,
    ) -> Option<usize> {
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
    pub fn step(&mut self, key: u64, step: Step, live: Position, rows: Rows) -> Option<Position> {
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
        target.sheet = rows.clamp(target.sheet);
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
    fn a_place_on_a_second_half_stays_where_it_is_on_the_whole_page() {
        let mut history = History::default();
        let place = |page| Position {
            page,
            sheet: page,
            point: Some([300., 200.]),
            inside: [true; 2],
        };
        history.back = vec![(place(4), Distance::Any), (place(5), Distance::Any)];
        let split = crate::history::pages::PageMap::split(5, &[2]).unwrap();
        history.follow(&split.invert());
        let now: Vec<_> = history.back.iter().map(|(place, _)| *place).collect();
        assert_eq!(now, [place(3), place(4)]);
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

    fn at(page: usize) -> Position {
        Position {
            page,
            sheet: page,
            point: Some([80., 250.]),
            inside: [true; 2],
        }
    }

    #[test]
    fn a_footnote_below_the_link_survives_the_indicator_advancing() {
        for mode in [ViewMode::Single, ViewMode::Facing] {
            let rows = Rows { mode, total: 20 };
            let link = at(9);
            let note = Position {
                page: 11,
                point: Some([80., 40.]),
                ..link
            };
            let stack = [(at(1), Distance::Far), (link, Distance::Any)];
            assert_eq!(prior(&stack, note, rows), Some(1));
            assert_eq!(prior(&stack, Position { page: 11, ..link }, rows), Some(0));
            assert_eq!(prior(&[(link, Distance::Far)], note, rows), None);
            for settled in [false, true] {
                let mut h = History::default();
                h.initial(1, at(1));
                h.explicit_jump(1, link, rows);
                if settled {
                    h.settle(1, note, rows, Distance::Far);
                }
                assert_eq!(h.step(1, Step::Back, note, rows), Some(link));
                h.initial(1, link);
                assert_eq!(
                    h.step(1, Step::Forward, link, rows),
                    Some(Position {
                        page: note.sheet,
                        ..note
                    })
                );
            }
        }
    }

    #[test]
    fn selecting_the_other_leaf_without_moving_does_not_add_a_step() {
        let rows = Rows {
            mode: ViewMode::Facing,
            total: 4,
        };
        let mut h = History::default();
        h.explicit_jump(1, at(1), rows);
        let same_place = Position { page: 2, ..at(1) };
        assert!(!h.can(Some(1), Step::Back, same_place, rows));
        h.settle(1, same_place, rows, Distance::Far);
        assert!(!h.can(Some(1), Step::Back, same_place, rows));
    }

    #[test]
    fn following_the_return_link_before_settle_keeps_both_starts() {
        let rows = single(20);
        let link = at(8);
        let note = Position {
            page: 9,
            point: Some([80., 30.]),
            ..link
        };
        let mut h = History::default();
        h.initial(1, at(7));
        h.explicit_jump(1, link, rows);
        h.explicit_jump(1, note, rows);
        h.settle(1, link, rows, Distance::Far);
        assert_eq!(
            h.step(1, Step::Back, link, rows),
            Some(Position {
                page: note.sheet,
                ..note
            })
        );
        h.initial(1, note);
        assert_eq!(h.step(1, Step::Back, note, rows), Some(link));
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
