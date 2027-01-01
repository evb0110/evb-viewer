//! The rows of a list chosen for a command. Every list chooses by the same keys: the primary
//! modifier adds or removes one row, Shift takes the range from the row before, both add it.
//! What a plain click does is the list's own rule, and so is the order of its rows.
use gpui::Modifiers;
use std::{collections::BTreeSet, ops::Deref};

/// What the keys held during a click ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Plain,
    Toggle,
    Range { add: bool },
}

impl Pick {
    pub fn of(keys: Modifiers) -> Self {
        let primary = if cfg!(target_os = "macos") {
            keys.platform
        } else {
            keys.control
        };
        match (keys.shift, primary) {
            (true, add) => Self::Range { add },
            (false, true) => Self::Toggle,
            (false, false) => Self::Plain,
        }
    }
}

/// The chosen rows, where a range starts, and the row the keys are on.
#[derive(Clone, Debug)]
pub struct Selection<K> {
    chosen: BTreeSet<K>,
    pub anchor: Option<K>,
    pub cursor: Option<K>,
    revision: u64,
}

impl<K> Default for Selection<K> {
    fn default() -> Self {
        Self {
            chosen: BTreeSet::new(),
            anchor: None,
            cursor: None,
            revision: 0,
        }
    }
}

impl<K> Deref for Selection<K> {
    type Target = BTreeSet<K>;

    fn deref(&self) -> &BTreeSet<K> {
        &self.chosen
    }
}

impl<K: Ord + Clone> Selection<K> {
    pub fn single(row: Option<K>) -> Self {
        Self {
            chosen: row.iter().cloned().collect(),
            anchor: row.clone(),
            cursor: row,
            revision: 1,
        }
    }

    /// Changes whenever other rows are chosen.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Chooses exactly `rows`.
    pub fn set(&mut self, rows: impl IntoIterator<Item = K>) {
        let rows = rows.into_iter().collect();
        if self.chosen != rows {
            self.chosen = rows;
            self.revision += 1;
        }
    }

    /// Chooses nothing and forgets where a range would start.
    pub fn clear(&mut self) {
        self.set([]);
        self.move_to(None);
    }

    /// The next range starts at `row`, and the keys go on from there.
    pub fn move_to(&mut self, row: Option<K>) {
        self.anchor = row.clone();
        self.cursor = row;
    }

    pub fn toggle(&mut self, row: K) {
        if !self.chosen.remove(&row) {
            self.chosen.insert(row.clone());
        }
        self.revision += 1;
        self.move_to(Some(row));
    }

    /// Chooses the rows from the last one chosen, or else from `here`, to `to`. `between` lists
    /// them in either direction; a start that is no longer there is `None`.
    pub fn extend<R: IntoIterator<Item = K>>(
        &mut self,
        here: K,
        to: K,
        add: bool,
        between: impl Fn(&K, &K) -> Option<R>,
    ) {
        let from = self.anchor.clone().unwrap_or(here);
        let Some(rows) = between(&from, &to) else {
            self.set([to.clone()]);
            return self.move_to(Some(to));
        };
        let kept = if add {
            self.chosen.clone()
        } else {
            BTreeSet::new()
        };
        self.set(rows.into_iter().chain(kept));
        (self.anchor, self.cursor) = (Some(from), Some(to));
    }

    /// Carries every row through `to`, dropping those with no place left.
    pub fn retarget(&mut self, to: impl Fn(&K) -> Option<K>) {
        self.anchor = self.anchor.as_ref().and_then(&to);
        self.cursor = self.cursor.as_ref().and_then(&to);
        self.set(self.chosen.iter().filter_map(to).collect::<Vec<_>>());
    }
}
