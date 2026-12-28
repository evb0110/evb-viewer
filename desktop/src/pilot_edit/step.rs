//! One Undo or Redo. A step over a file entry changes which bytes are current, so it runs as a page
//! operation does: begun on the UI thread, done on a worker that compares whole files and commits to
//! the store, and recorded on the UI thread. Every other step is done at once.
use super::{
    Error, NoteDrafts, PageChange, PilotEdit, geometry::Rect, kinds, recovery, store_error,
};
use crate::{
    engine::UserReason,
    history::{document::FileCheckpoint, ledger::Direction, pages::Slot},
    store::{
        StoreError,
        directory::{DraftsAfter, RestoreResult},
    },
};
use std::{path::Path, sync::Arc};

pub enum Step {
    /// Done; false when there was nothing to undo or redo.
    Done(bool),
    /// The step changes the current bytes: `run` it on a worker, then `finish_step`.
    File(Box<StepTicket>),
}

/// Where a step changed something: a zero-based page, and the part of it unless it is the whole page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub(crate) page: u32,
    pub(crate) bounds: Option<Rect>,
}

pub struct StepTicket {
    pub(crate) turn: crate::assistant::scope::Turn,
    edits: PilotEdit,
    direction: Direction,
    checkpoint: FileCheckpoint,
    removed_by_assistant: Option<u32>,
}

/// A step the store has settled, waiting for the UI thread to record it.
pub struct StepDone {
    direction: Direction,
    result: Result<Stepped, Error>,
}

struct Stepped {
    change: PageChange,
    unpublished: bool,
}

fn busy() -> Error {
    Error::new("busy", "The document is being saved or changed.")
        .with_reason(UserReason::HistoryBusy)
}

fn unavailable() -> Error {
    Error::new(
        "history-revision",
        "The document's version on the other side of this change is not available.",
    )
    .with_reason(UserReason::HistoryAfterSave)
}

impl PilotEdit {
    /// Where the next step in `direction` changes annotations, from the top of the document down.
    pub fn next_places(&self, direction: Direction) -> Vec<Place> {
        let mut places: Vec<Place> = self
            .history
            .next_annotations(direction)
            .map(|entity| Place {
                page: entity.page_index,
                bounds: kinds::bounds(entity),
            })
            .collect();
        places.sort_by(|a, b| {
            let top = |place: &Place| place.bounds.map_or(0., |bounds| bounds.top);
            a.page.cmp(&b.page).then(top(a).total_cmp(&top(b)))
        });
        places
    }

    /// The pages that show what the step just finished did, if it changed pages. OCR and the like keep
    /// every page as it looks.
    pub fn stepped_places(&self) -> Vec<Place> {
        let pages = self.moved().map_or_else(Vec::new, |map| map.outcome());
        pages
            .into_iter()
            .map(|page| Place { page, bounds: None })
            .collect()
    }

    /// Starts one Undo or Redo. A step that cannot be done is refused with its reason and stays on the
    /// timeline, so nothing older is undone in its place; `busy` can be tried again. No draft is written
    /// while a Save runs, so a step done then would be lost in a crash.
    pub fn begin_step(&mut self, direction: Direction, note_open: bool) -> Result<Step, Error> {
        if self.paging || self.history.annotations().saving() {
            return Err(busy());
        }
        if !self.history.bookmark_step_allowed(direction) {
            return Err(Error::new(
                "bookmark-depth",
                format!(
                    "Undo or Redo would recreate a bookmark tree deeper than {} levels",
                    crate::history::metadata::MAX_BOOKMARK_DEPTH
                ),
            )
            .with_reason(UserReason::BookmarkDepth(
                crate::history::metadata::MAX_BOOKMARK_DEPTH,
            )));
        }
        let Some(checkpoint) = self.history.next_file(direction).cloned() else {
            let changed = Arc::make_mut(&mut self.history).step(direction);
            self.generation += u64::from(changed);
            return Ok(Step::Done(changed));
        };
        if note_open {
            return Err(
                Error::new("note", "Finish or cancel the note being written first.")
                    .with_reason(UserReason::FinishNote),
            );
        }
        Ok(Step::File(Box::new(StepTicket {
            edits: self.clone(),
            direction,
            checkpoint,
            turn: Default::default(),
            removed_by_assistant: None,
        })))
    }

    /// Records a step the store settled on the history the document holds now. Nothing was edited in
    /// between, but a read of the annotations may have joined it.
    pub fn finish_step(&mut self, done: StepDone) -> Result<(), Error> {
        let Stepped {
            change,
            unpublished,
        } = done.result?;
        let stepped = Arc::make_mut(&mut self.history).step(done.direction);
        debug_assert!(stepped, "an edit ran during a step");
        self.unpublished = unpublished;
        self.generation += 1;
        self.bytes += 1;
        self.moved = Some((self.bytes, change));
        Ok(())
    }

    /// The whole step at once, as the worker and the UI thread do it together.
    #[cfg(test)]
    pub fn step(&mut self, direction: Direction, note_open: bool) -> Result<bool, Error> {
        match self.begin_step(direction, note_open)? {
            Step::Done(changed) => Ok(changed),
            Step::File(ticket) => self.finish_step(ticket.run()).map(|()| true),
        }
    }
}

#[cfg(test)]
impl PilotEdit {
    /// Runs `with` while this thread holds the document's directory, as a worker does.
    pub fn with_directory_held_for_test<T>(&self, with: impl FnOnce() -> T) -> T {
        let _held = self.document.directory.lock().unwrap();
        with()
    }
}

impl StepTicket {
    /// Why a step cannot run now; it can be tried again.
    pub fn busy() -> Error {
        busy()
    }

    /// Whether `edits` is still what this step began on.
    pub fn belongs_to(&self, edits: &PilotEdit) -> bool {
        self.edits.shares_store(edits) && self.edits.generation == edits.generation
    }

    pub(crate) fn set_review(&mut self, review: crate::ocr::review::Drafts) {
        self.edits.review = review;
    }

    /// A step back over an insertion removes its inserted pages.
    pub fn page_removals(&self) -> Option<(u64, u32)> {
        let map = self.checkpoint.pages.as_ref()?;
        let removed = match self.direction {
            Direction::Undo => map
                .slots()
                .iter()
                .filter(|slot| matches!(slot, Slot::Inserted))
                .count() as u32,
            Direction::Redo => map.removed_count(),
        };
        Some((self.checkpoint.key(), removed))
    }

    /// Commits the updated assistant page-removal count in the same manifest write as the restore.
    pub fn with_removed_by_assistant(mut self, pages: u32) -> Self {
        self.removed_by_assistant = Some(pages);
        self
    }

    pub fn run(self) -> StepDone {
        StepDone {
            direction: self.direction,
            result: self.commit(),
        }
    }

    /// Makes the revision across the entry current in the store, without a copy and with that side's
    /// unsaved edits as the drafts of the same commit, so a crash finds one side or the other. The
    /// published file is not touched. Reads whole files: only for a worker.
    fn commit(self) -> Result<Stepped, Error> {
        let Self {
            mut edits,
            direction,
            checkpoint,
            turn,
            removed_by_assistant,
        } = self;
        let shared = edits.document.clone();
        let mut slot = shared.hold();
        let document = slot.as_mut().ok_or_else(unavailable)?;
        // A worker's result is in the store and not in this history yet.
        if super::history_revision(document) != edits.history.revision() {
            return Err(busy());
        }
        if shared.destination_by_content(document)?.is_none()
            && let Some(destination) = &document.snapshot().destination
            // The document's own Save that was reported as failed, or not recorded. The step does not
            // settle it: that would remove the file it replaced, which a Discard still has to keep.
            && document
                .unsettled_copy()
                .is_none_or(|copy| super::holds_copy(Path::new(destination), &copy).is_none())
        {
            return Err(Error::new(
                "file-changed",
                "The file was changed or moved by another program.",
            )
            .with_reason(UserReason::HistoryFileChanged));
        }
        Arc::make_mut(&mut edits.history).step(direction);
        edits.generation += 1;
        let revision = edits.history.revision();
        // The outside file itself stands for this version: only bytes known to be the opened ones do.
        if document
            .snapshot()
            .history
            .iter()
            .any(|kept| kept.id() == revision && kept.as_file().is_none())
            && shared.opened_content(document).is_none()
        {
            return Err(unavailable());
        }
        // M18: the views follow the pages back, or forward again. File entries without a page map
        // (OCR, Text Review Apply) keep the page order intact.
        let change = match &checkpoint.pages {
            Some(map) => {
                let map = match direction {
                    Direction::Undo => Arc::new(map.invert()),
                    Direction::Redo => map.clone(),
                };
                PageChange::Moved(map, Some(checkpoint.key()))
            }
            None => PageChange::SameOrder,
        };
        if let PageChange::Moved(map, key) = &change {
            edits.review.moved(Some(map), *key);
        }
        // The edits these bytes lack, whatever the published file holds of them.
        let drafts = recovery::encode(&edits, &NoteDrafts::new(), document.id(), revision)?
            .map_or(DraftsAfter::Clear, DraftsAfter::Replace);
        let current = document.state().current.map(|current| current.id);
        if turn.over() {
            return Err(Error::new(
                "cancelled",
                "The turn ended before the history step.",
            ));
        }
        match document
            .restore(current, revision, drafts, removed_by_assistant)
            .map_err(|error| match error {
                StoreError::Damaged(_) => unavailable(),
                error => store_error(error),
            })? {
            RestoreResult::Committed(_) => {}
            RestoreResult::Stale { .. } | RestoreResult::Conflict => return Err(unavailable()),
        }
        // The side left outlives the store's change of current revision.
        shared.keep_revisions(document, edits.history.file_revisions());
        Ok(Stepped {
            change,
            unpublished: document.snapshot().needs_publication(),
        })
    }
}
