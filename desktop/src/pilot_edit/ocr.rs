//! An OCR result joins the document as one working revision (M20, section 11.1 item 5): the store
//! commits the searchable copy only if the bytes the run read are still the document's current ones
//! and the run was not stopped, both checked under the directory lock a Save also takes (S0, S2).
//! Electron's `replaceWorkingCopyFromPath` with `expectedDocumentRevisionToken`.
//!
//! Pending annotations stay pending: they were never in the bytes the run read, and the next Save
//! writes them onto the searchable copy. Saved ones are in those bytes, which the engine carries over,
//! and a Save finds them again by their `/NM` name. The drafts a crash keeps are rebound to the new
//! revision in the same commit.
use super::{Error, NoteDrafts, PilotEdit, ensure_directory, recovery, store_error};
use crate::{
    engine,
    history::{
        document::FileCheckpoint,
        ledger::{Direction, Outcome},
    },
    store::{
        directory::{Change, DraftsAfter, Mutation, MutationResult, RestoreResult, Source},
        lease::ReadLease,
    },
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// A committed OCR result: the revision it replaced (1 for the destination's own bytes) and its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adopted {
    pub before: u64,
    pub after: u64,
}

/// What an OCR run reads, and what must still hold when its result is adopted.
pub struct OcrBasis {
    pub input: PathBuf,
    /// The working revision read, or none when the run read the file as opened.
    pub expected: Option<u64>,
    /// The file's revision when the run read it as opened.
    pub file_revision: Option<String>,
    /// Keeps the working revision's file while the run reads it.
    #[allow(dead_code, reason = "held, never read")]
    pub lease: Option<ReadLease>,
}

impl PilotEdit {
    /// The bytes an OCR run reads now: what the views show.
    pub fn ocr_basis(&self) -> Result<OcrBasis, Error> {
        let slot = self.document.directory.lock().unwrap();
        let document = slot.as_ref();
        if let Some(document) = document
            && let Some(current) = document.state().current
            && let Some(lease) = document.lease_current()
        {
            return Ok(OcrBasis {
                input: lease.path.clone(),
                expected: Some(current.id),
                file_revision: None,
                lease: Some(lease),
            });
        }
        let input = document
            .and_then(|document| document.state().destination)
            .map_or_else(|| self.source.clone(), PathBuf::from);
        Ok(OcrBasis {
            file_revision: Some(engine::file_revision(&input)?),
            input,
            expected: None,
            lease: None,
        })
    }

    /// Whether the document is still the one the run read, for a result that commits nothing.
    /// `adopt_ocr` asks the same of a copy, under the directory lock. Call it on a worker.
    pub fn ocr_holds(&self, basis: &OcrBasis) -> bool {
        let slot = self.document.directory.lock().unwrap();
        let current = slot
            .as_ref()
            .and_then(|document| document.state().current)
            .map_or(1, |current| current.id);
        current == basis.expected.unwrap_or(1)
            && basis.file_revision.as_ref().is_none_or(|read| {
                engine::file_revision(&basis.input).is_ok_and(|now| now == *read)
            })
    }

    /// Commits `candidate` as the working revision. `revision` is the file revision the document's
    /// first view read, which a new directory checks. Runs on a worker; `stopped` is asked last.
    pub fn adopt_ocr(
        &self,
        basis: &OcrBasis,
        revision: &str,
        candidate: &Path,
        notes: &NoteDrafts,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Adopted, Error> {
        let changed = || Error::new("revision", "The document changed while OCR ran.");
        let mut slot = self.document.directory.lock().unwrap();
        let document = ensure_directory(&mut slot, &self.document, &self.source, revision)?;
        let state = document.state();
        // The run can have read the destination before its private copy became revision 1.
        let expected = state.current.as_ref().map(|current| current.id);
        if expected.unwrap_or(1) != basis.expected.unwrap_or(1) {
            return Err(changed());
        }
        if let Some(read) = &basis.file_revision {
            let destination = state
                .destination
                .map_or_else(|| self.source.clone(), PathBuf::from);
            // OCR can reopen this mutable path between preflight, recognition and writing.
            // Equal destination bytes at adoption do not establish what the engine read.
            if engine::file_revision(&destination)? != *read
                || self.document.destination(document)?.is_none()
            {
                return Err(changed());
            }
        }
        crate::store::drill::delay_at("ocr-adoption");
        if stopped() {
            return Err(Error::new(
                "cancelled",
                "OCR was stopped before its result was applied.",
            ));
        }
        let drafts = if self.history.dirty() || !notes.is_empty() {
            let next = document.snapshot().next;
            recovery::encode(self, notes, document.id(), next)?
                .map_or(DraftsAfter::Clear, DraftsAfter::Replace)
        } else {
            DraftsAfter::Clear
        };
        let mutation = Mutation {
            change: Change::Rewrite {
                source: Source::Path(candidate),
                imported: false,
                open_only: false,
                destination: None,
            },
            drafts,
            // Recognized text is new text: search and selection read it afresh.
            inherit_text_identity: false,
        };
        let before = basis.expected.unwrap_or(1);
        match document.mutate(expected, mutation).map_err(store_error)? {
            MutationResult::Committed(revision) => {
                // Undo needs both sides: keep them with every revision history already names.
                let mut kept = self.history.file_revisions();
                kept.extend([before, revision.id]);
                if let Err(error) = document.retain(&kept.into_iter().collect::<Vec<_>>()) {
                    log::warn!("Could not prune OCR history: {error}");
                }
                Ok(Adopted {
                    before,
                    after: revision.id,
                })
            }
            MutationResult::Stale { .. } | MutationResult::Conflict => Err(changed()),
        }
    }

    /// A25: writes the review's word corrections into the OCR layer of the bytes `basis` read, then
    /// commits the result as `adopt_ocr` does. Runs the engine and the store: call it on a worker.
    pub fn correct_ocr(
        &self,
        basis: &OcrBasis,
        revision: &str,
        correction: &serde_json::Value,
        notes: &NoteDrafts,
    ) -> Result<Adopted, Error> {
        let job = serde_json::json!({"kind": "pdf-operation", "options": {
            "operation": "saveMutations", "payload": {"ocrCorrection": correction}
        }});
        let scratch = engine::Scratch::create()?;
        let result = engine::run(&[&basis.input], &scratch, job)?;
        let output = result
            .output
            .ok_or_else(|| Error::new("correction", "No corrected PDF was produced"))?;
        let bytes = std::fs::metadata(&output)?.len();
        if bytes == 0 || result.report["bytes"] != bytes || result.report["appended"] != true {
            return Err(Error::new("protocol", "Incomplete OCR correction result"));
        }
        self.adopt_ocr(basis, revision, &output, notes, &|| false)
    }

    /// The UI thread's record of an adopted OCR result: one undoable file entry, and the working
    /// bytes hold what the destination lacks, so the document is unsaved until a Save publishes them.
    pub fn ocr_adopted(&mut self, adopted: Adopted) {
        Arc::make_mut(&mut self.history).record_file(adopted.before, adopted.after);
        self.unpublished = true;
        self.history_revision = adopted.after;
        self.generation += 1;
        self.bytes += 1;
        self.moved = Some((self.bytes, super::PageChange::SameOrder));
    }

    /// Which bytes are current, as a count of the file entries' changes: views reopen when it moves.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// One Undo or Redo. A file entry makes its revision current in the store, without a copy, while
    /// the bytes are still the ones it left. Otherwise (a Save or another program changed them since)
    /// it finds no work and leaves the timeline; nothing is written. A Save holding the directory makes
    /// it wait for the next try.
    pub fn step(&mut self, direction: Direction, note_open: bool) -> Result<bool, Error> {
        if !self.history.bookmark_step_allowed(direction) {
            return Err(Error::new(
                "bookmark-depth",
                format!(
                    "Undo or Redo would recreate a bookmark tree deeper than {} levels",
                    crate::history::metadata::MAX_BOOKMARK_DEPTH
                ),
            )
            .with_reason(crate::engine::UserReason::BookmarkDepth(
                crate::history::metadata::MAX_BOOKMARK_DEPTH,
            )));
        }
        let slot = self.document.clone();
        let kept = self.history.file_revisions();
        let mut restored = None;
        let mut moved = None;
        let mut blocked = false;
        let mut file = |checkpoint: &FileCheckpoint, direction: Direction| {
            if note_open {
                blocked = true;
                return Outcome::Failed;
            }
            let Ok(mut slot) = slot.directory.try_lock() else {
                return Outcome::Failed;
            };
            let Some(document) = slot.as_mut() else {
                return Outcome::NoWork;
            };
            let (from, to) = match direction {
                Direction::Undo => (checkpoint.after, checkpoint.before),
                Direction::Redo => (checkpoint.before, checkpoint.after),
            };
            let current = document.state().current.map(|current| current.id);
            if current.unwrap_or(1) != from {
                return Outcome::NoWork;
            }
            match document.restore(current, to) {
                Ok(RestoreResult::Committed(_)) => {
                    let _ = document.retain(&kept.iter().copied().collect::<Vec<_>>());
                    restored = Some((to, document.snapshot().needs_publication()));
                    // M18: the views follow the pages back, or forward again. File entries without
                    // a page map (OCR, Text Review Apply) keep the page order intact.
                    moved = Some(match checkpoint.pages.as_ref() {
                        Some(map) => {
                            let map = match direction {
                                Direction::Undo => Arc::new(map.invert()),
                                Direction::Redo => map.clone(),
                            };
                            super::PageChange::Moved(map, Some(checkpoint.key()))
                        }
                        None => super::PageChange::SameOrder,
                    });
                    Outcome::Done
                }
                Ok(RestoreResult::Stale { .. } | RestoreResult::Conflict) => Outcome::NoWork,
                Err(_) => Outcome::Failed,
            }
        };
        let changed = Arc::make_mut(&mut self.history).step_with(direction, &mut file);
        if let Some((revision, unpublished)) = restored {
            self.history_revision = revision;
            self.unpublished = unpublished;
            self.bytes += 1;
            self.moved = moved.map(|change| (self.bytes, change));
        }
        if blocked {
            return Err(
                Error::new("note", "Finish or cancel the note being written first.")
                    .with_reason(crate::engine::UserReason::FinishNote),
            );
        }
        self.generation += u64::from(changed);
        Ok(changed)
    }
}
