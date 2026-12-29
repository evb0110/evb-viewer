//! The document's one command timeline: `useWorkspaceCommandLedger.ts`.
//!
//! File checkpoints, metadata inverses and annotation commands are entries of one sequence in the order
//! their producers registered them. The source is diagnostic, never a routing authority. The ledger keeps
//! at most 128 commands and 32 MiB of declared cost; the oldest retire first, and the newest stays
//! undoable even when it alone is above the budget. Costs are declared estimates, not measured memory.
//!
//! An inverse may run off the UI thread, so Undo and Redo are two calls: `begin_*` hands out a ticket and
//! the command, and `finish` settles that ticket against the entry's position at that time. Pruning in
//! between (a reset, a forgotten entity) has already rebased the cursor around what it removed, so
//! settling against the entry itself can never skip, replay or resurrect a survivor.
//!
//! The ledger owns its commands. Every call that drops one returns it, once, so the caller releases what
//! the command holds (the TypeScript `onDiscard`).

use std::collections::BTreeSet;
use std::sync::Arc;

pub const MAX_COMMANDS: usize = 128;
pub const MAX_COMMAND_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_COMMAND_BYTES: u64 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    File,
    Metadata,
    Annotation,
    #[cfg_attr(not(test), allow(dead_code))]
    ScanCleanup,
}

impl Source {
    #[cfg(test)]
    pub fn name(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Metadata => "metadata",
            Self::Annotation => "annotation",
            Self::ScanCleanup => "scan-cleanup",
        }
    }
}

pub struct Registration<C> {
    pub source: Source,
    /// `None`: the default cost.
    pub bytes: Option<u64>,
    /// The entities the command replays, in its producer's id space; `forget` drops only their owners.
    pub entities: Option<BTreeSet<String>>,
    pub command: C,
}

impl<C> Registration<C> {
    #[cfg(test)]
    pub fn new(source: Source, command: C) -> Self {
        Self {
            source,
            bytes: None,
            entities: None,
            command,
        }
    }
}

#[derive(Clone)]
struct Entry<C> {
    key: u64,
    source: Source,
    entities: Option<BTreeSet<String>>,
    bytes: u64,
    command: C,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Undo,
    Redo,
}

/// One Undo or Redo in flight. Settle it with `finish`.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct Ticket {
    key: u64,
    pub direction: Direction,
}

/// How an inverse settled.
pub enum Outcome {
    /// It did its work.
    Done,
    /// It found no work: the command is stale and leaves the timeline.
    #[cfg_attr(not(test), allow(dead_code))]
    NoWork,
    /// It failed: the command stays where it is and can be retried.
    #[cfg_attr(not(test), allow(dead_code))]
    Failed,
}

#[derive(Clone)]
pub struct Ledger<C> {
    /// Shared with the copies of the history: one command can hold every annotation of a book.
    entries: Vec<Arc<Entry<C>>>,
    /// The number of applied entries: the next Undo replays `entries[applied - 1]`.
    applied: usize,
    executing: bool,
    next_key: u64,
}

impl<C> Default for Ledger<C> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            applied: 0,
            executing: false,
            next_key: 0,
        }
    }
}

fn command<C: Clone>(entry: Arc<Entry<C>>) -> C {
    Arc::unwrap_or_clone(entry).command
}

impl<C: Clone> Ledger<C> {
    /// Records a new command after the applied ones. A command recorded while an inverse runs is that
    /// inverse's echo and is returned at once, unrecorded.
    #[must_use]
    pub fn register(&mut self, registration: Registration<C>) -> Vec<C> {
        if self.executing {
            return vec![registration.command];
        }
        let mut discarded: Vec<C> = self.entries.drain(self.applied..).map(command).collect();
        self.entries.push(Arc::new(Entry {
            key: self.next_key,
            source: registration.source,
            entities: registration.entities,
            bytes: registration.bytes.unwrap_or(DEFAULT_COMMAND_BYTES),
            command: registration.command,
        }));
        self.next_key += 1;
        let mut retained: u64 = self.entries.iter().map(|entry| entry.bytes).sum();
        let mut oldest = 0;
        while self.entries.len() - oldest > 1
            && (self.entries.len() - oldest > MAX_COMMANDS || retained > MAX_COMMAND_BYTES)
        {
            retained -= self.entries[oldest].bytes;
            oldest += 1;
        }
        discarded.extend(self.entries.drain(..oldest).map(command));
        self.applied = self.entries.len();
        discarded
    }

    /// Every command the timeline holds, oldest first.
    pub fn commands(&self) -> impl Iterator<Item = &C> {
        self.entries.iter().map(|entry| &entry.command)
    }

    pub fn commands_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut C> {
        self.entries
            .iter_mut()
            .map(|entry| &mut Arc::make_mut(entry).command)
    }

    pub fn can_undo(&self) -> bool {
        self.applied > 0
    }

    pub fn can_redo(&self) -> bool {
        self.applied < self.entries.len()
    }

    pub fn last_applied_key(&self) -> Option<u64> {
        self.applied
            .checked_sub(1)
            .map(|index| self.entries[index].key)
    }

    /// Updates the newest applied entry in place when it still carries `key`,
    /// discarding any undone redo tail. Returns `None` if `key` is no longer
    /// at the top of the applied stack or if `update`, which returns the new size, declines.
    #[must_use]
    pub fn coalesce_applied(
        &mut self,
        key: u64,
        update: impl FnOnce(&mut C) -> Option<u64>,
    ) -> Option<Vec<C>> {
        if self.executing {
            return None;
        }
        let index = self.applied.checked_sub(1)?;
        if self.entries[index].key != key {
            return None;
        }
        let entry = Arc::make_mut(&mut self.entries[index]);
        entry.bytes = update(&mut entry.command)?;
        let discarded = self.entries.drain(self.applied..).map(command).collect();
        Some(discarded)
    }

    /// Makes one step of the applied entries that are newer than `after`. `join` puts the second
    /// command into the first and returns the size of both.
    pub fn join_applied(&mut self, after: Option<u64>, mut join: impl FnMut(&mut C, C) -> u64) {
        let applied = &self.entries[..self.applied];
        let start = applied.partition_point(|entry| after.is_some_and(|key| entry.key <= key));
        if self.applied - start < 2 {
            return;
        }
        let rest: Vec<_> = self.entries.drain(start + 1..self.applied).collect();
        self.applied = start + 1;
        let first = Arc::make_mut(&mut self.entries[start]);
        for entry in rest {
            let entry = Arc::unwrap_or_clone(entry);
            first.bytes = join(&mut first.command, entry.command);
            if let (Some(ids), Some(more)) = (&mut first.entities, entry.entities) {
                ids.extend(more);
            }
        }
    }

    #[cfg(test)]
    pub fn next_undo_source(&self) -> Option<Source> {
        self.applied
            .checked_sub(1)
            .map(|index| self.entries[index].source)
    }

    #[cfg(test)]
    pub fn next_redo_source(&self) -> Option<Source> {
        self.entries.get(self.applied).map(|entry| entry.source)
    }

    /// Read the next command without acquiring a ticket or moving the cursor.
    pub(super) fn next_command(&self, direction: Direction) -> Option<&C> {
        if self.executing {
            return None;
        }
        let index = match direction {
            Direction::Undo => self.applied.checked_sub(1)?,
            Direction::Redo => self.applied,
        };
        self.entries.get(index).map(|entry| &entry.command)
    }

    /// Starts an Undo. `None` when there is nothing to undo or another inverse is running.
    pub fn begin_undo(&mut self) -> Option<(Ticket, &C)> {
        let index = self.applied.checked_sub(1)?;
        self.begin(index, Direction::Undo)
    }

    pub fn begin_redo(&mut self) -> Option<(Ticket, &C)> {
        self.begin(self.applied, Direction::Redo)
    }

    fn begin(&mut self, index: usize, direction: Direction) -> Option<(Ticket, &C)> {
        if self.executing {
            return None;
        }
        let entry = self.entries.get(index)?;
        self.executing = true;
        Some((
            Ticket {
                key: entry.key,
                direction,
            },
            &entry.command,
        ))
    }

    fn position(&self, ticket: &Ticket) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.key == ticket.key)
    }

    /// Settles an inverse. Returns whether it moved the timeline (the TypeScript result, with a failure
    /// reported as `false`), and the command when it retired.
    pub fn finish(&mut self, ticket: Ticket, outcome: Outcome) -> (bool, Option<C>) {
        self.executing = false;
        let done = matches!(outcome, Outcome::Done);
        let Some(position) = self.position(&ticket) else {
            // Pruned while it ran: it settles into nothing.
            return (done, None);
        };
        match outcome {
            Outcome::Failed => (false, None),
            Outcome::NoWork => {
                let retired = self.entries.remove(position);
                self.applied = position.min(self.entries.len());
                (false, Some(command(retired)))
            }
            Outcome::Done => {
                self.applied = match ticket.direction {
                    Direction::Undo => position,
                    Direction::Redo => position + 1,
                };
                (true, None)
            }
        }
    }

    /// Drops every command.
    #[cfg(test)]
    #[must_use]
    pub fn reset(&mut self) -> Vec<C> {
        self.applied = 0;
        self.entries.drain(..).map(command).collect()
    }

    /// Drops one source's commands; `None` drops every command.
    #[cfg(test)]
    #[must_use]
    pub fn reset_source(&mut self, source: Option<Source>) -> Vec<C> {
        match source {
            None => self.reset(),
            Some(source) => self.prune(|entry| entry.source == source),
        }
    }

    /// Drops the oldest entry `is` picks and every entry older than it.
    #[must_use]
    pub fn drop_through(&mut self, is: impl Fn(&C) -> bool) -> Vec<C> {
        let Some(position) = self.entries.iter().position(|entry| is(&entry.command)) else {
            return Vec::new();
        };
        self.applied = self.applied.saturating_sub(position + 1);
        self.entries.drain(..=position).map(command).collect()
    }

    /// A producer hard-removed these entities: only the commands of `source` that replay one of them
    /// lose their meaning. Commands that name no entity stay.
    #[must_use]
    pub fn forget(&mut self, source: Source, ids: &BTreeSet<String>) -> Vec<C> {
        if ids.is_empty() {
            return Vec::new();
        }
        self.prune(|entry| {
            entry.source == source
                && entry
                    .entities
                    .as_ref()
                    .is_some_and(|owned| !owned.is_disjoint(ids))
        })
    }

    fn prune(&mut self, remove: impl Fn(&Entry<C>) -> bool) -> Vec<C> {
        let mut removed_applied = 0;
        let mut kept = Vec::with_capacity(self.entries.len());
        let mut discarded = Vec::new();
        for (index, entry) in self.entries.drain(..).enumerate() {
            if remove(&entry) {
                if index < self.applied {
                    removed_applied += 1;
                }
                discarded.push(command(entry));
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        self.applied = (self.applied - removed_applied).min(self.entries.len());
        discarded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Counted(Rc<Cell<usize>>);

    impl Clone for Counted {
        fn clone(&self) -> Self {
            self.0.set(self.0.get() + 1);
            Self(self.0.clone())
        }
    }

    /// Views hold copies of the history, so each edit copies the ledger.
    #[test]
    fn a_copy_of_the_ledger_shares_its_commands() {
        let copies = Rc::new(Cell::new(0));
        let mut ledger = Ledger::default();
        for _ in 0..3 {
            let command = Counted(copies.clone());
            let discarded = ledger.register(Registration::new(Source::Annotation, command));
            assert!(discarded.is_empty());
        }
        let _view = ledger.clone();
        let command = Counted(copies.clone());
        let _ = ledger.register(Registration::new(Source::Annotation, command));
        assert_eq!(copies.get(), 0);
    }

    #[test]
    fn join_applied_leaves_cloned_ledger_intact() {
        let mut ledger = Ledger::default();
        let _ = ledger.register(Registration::new(Source::Annotation, vec![1u8]));
        let _ = ledger.register(Registration::new(Source::Annotation, vec![2u8]));
        let _ = ledger.register(Registration::new(Source::Annotation, vec![3u8]));
        let snapshot = ledger.clone();
        ledger.join_applied(Some(0), |first, next| {
            first.extend(next);
            first.len() as u64
        });
        let joined: Vec<&Vec<u8>> = ledger.commands().collect();
        assert_eq!(joined, vec![&vec![1u8], &vec![2u8, 3u8]]);
        let preserved: Vec<&Vec<u8>> = snapshot.commands().collect();
        assert_eq!(preserved, vec![&vec![1u8], &vec![2u8], &vec![3u8]]);
    }
}
