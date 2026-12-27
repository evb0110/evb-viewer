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
    ocr::session::Rest,
    store::{
        directory::{Change, DraftsAfter, Mutation, MutationResult, Source},
        lease::ReadLease,
    },
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// A committed OCR result: its store revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adopted {
    pub after: u64,
}

/// Only alive while a worker is applying OCR. The UI replaces this snapshot
/// before coalescing a write, including when the reader returns to stored text.
pub(crate) type OcrDrafts = std::sync::Mutex<Option<(PilotEdit, NoteDrafts)>>;

/// What an OCR run reads, and what must still hold when its result is adopted.
pub struct OcrBasis {
    pub input: PathBuf,
    pub(crate) drafts: Option<(Arc<OcrDrafts>, bool)>,
    /// The working revision read, or none when the run read the file as opened.
    pub expected: Option<u64>,
    /// The file's revision when the run read it as opened.
    pub file_revision: Option<String>,
    /// Keeps the working revision's file while the run reads it.
    #[allow(dead_code, reason = "held, never read")]
    pub lease: Option<ReadLease>,
}

impl OcrBasis {
    /// The store revision read. The file as opened becomes revision 1.
    pub fn revision(&self) -> u64 {
        self.expected.unwrap_or(1)
    }
}

impl PilotEdit {
    /// The bytes an OCR run reads now: what the views show.
    pub fn ocr_basis(&self) -> Result<OcrBasis, Error> {
        let slot = self.document.hold();
        let document = slot.as_ref();
        if let Some(document) = document
            && let Some(current) = document.state().current
            && let Some(lease) = document.lease_current()
        {
            return Ok(OcrBasis {
                drafts: None,
                input: lease.path.clone(),
                expected: Some(current.id),
                file_revision: None,
                lease: Some(lease),
            });
        }
        let input = document
            .and_then(|document| document.state().destination)
            .map_or_else(|| self.source.clone(), PathBuf::from);
        // The drive is asked without the directory.
        drop(slot);
        Ok(OcrBasis {
            drafts: None,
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
        let file_changed = || {
            Error::new(
                "file-changed",
                "Could not confirm that the file on disk is the same one.",
            )
        };
        let mut slot = self.document.hold();
        // The first view may have opened a different file even before OCR started.
        let document = ensure_directory(&mut slot, &self.document, &self.source, revision)
            .map_err(|error| match error.code.as_str() {
                "revision" => file_changed(),
                _ => error,
            })?;
        let state = document.state();
        // The run can have read the destination before its private copy became revision 1.
        let expected = state.current.as_ref().map(|current| current.id);
        if expected.unwrap_or(1) != basis.revision() {
            return Err(changed());
        }
        if let Some(read) = &basis.file_revision {
            let destination = state
                .destination
                .map_or_else(|| self.source.clone(), PathBuf::from);
            // OCR can reopen this mutable path between preflight, recognition and writing.
            // Equal destination bytes at adoption do not establish what the engine read.
            if !engine::file_revision(&destination).is_ok_and(|now| now == *read)
                || self.document.destination(document)?.is_none()
            {
                return Err(file_changed());
            }
            self.document.describe_opened(document)?;
        }
        crate::store::drill::delay_at("ocr-adoption");
        if stopped() {
            return Err(Error::new(
                "cancelled",
                "OCR was stopped before its result was applied.",
            ));
        }
        let next = document.snapshot().next;
        // Under the directory lock no earlier writer can overtake this choice.
        // Drop the snapshot lock before encoding or touching the disk.
        let latest = if let Some((live, correcting)) = &basis.drafts {
            let snapshot = live.lock().unwrap().clone();
            let (mut edits, notes) = snapshot
                .ok_or_else(|| Error::new("drafts", "Cannot protect the placed picture"))?;
            // Apply freezes Review while its engine runs, but notes and pictures
            // remain editable. Only this worker has consumed the correction.
            if *correcting {
                edits.review = self.review.snapshot();
            }
            Some((edits, notes))
        } else {
            None
        };
        let (current, notes) = latest
            .as_ref()
            .map_or((self, notes), |(edits, notes)| (edits, notes));
        if current.file_revision() != self.file_revision() {
            return Err(changed());
        }
        let drafts = recovery::encode(current, notes, document.id(), next)?
            .map_or(DraftsAfter::Clear, DraftsAfter::Replace);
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
        match document.mutate(expected, mutation).map_err(store_error)? {
            MutationResult::Committed(revision) => {
                // Undo needs both sides: keep them with every revision history already names.
                let mut kept = self.history.file_revisions();
                kept.extend([basis.revision(), revision.id]);
                self.document.keep_revisions(document, kept);
                Ok(Adopted { after: revision.id })
            }
            MutationResult::Stale { .. } | MutationResult::Conflict => Err(changed()),
        }
    }

    /// A25: writes the review's word corrections into the OCR layer of the bytes `basis` read, then
    /// commits the result as `adopt_ocr` does. Runs the engine and the store: call it on a worker.
    pub fn correct_ocr(
        mut self,
        basis: &OcrBasis,
        revision: &str,
        page: &crate::ocr::review::Page,
        correction: &serde_json::Value,
        notes: &NoteDrafts,
    ) -> Result<(Adopted, crate::ocr::review::Drafts), Error> {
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
        self.review.applied(page, || {
            crate::ocr::catalog::read_page(&output, page.number)
        })?;
        let adopted = self.adopt_ocr(basis, revision, &output, notes, &|| false)?;
        Ok((adopted, self.review))
    }

    /// The UI thread's record of an adopted OCR result: one undoable file entry, and the working
    /// bytes hold what the destination lacks, so the document is unsaved until a Save publishes them.
    pub fn ocr_adopted(&mut self, adopted: Adopted) {
        let history = Arc::make_mut(&mut self.history);
        history.record_file(adopted.after);
        history.limit_file_bytes(&self.document.revision_bytes.lock().unwrap());
        self.unpublished = true;
        self.generation += 1;
        self.bytes += 1;
        self.moved = Some((self.bytes, super::PageChange::SameOrder));
    }

    pub fn ocr_rest(&self) -> Option<&Rest> {
        self.history.ocr_rest()
    }

    pub fn set_ocr_rest(&mut self, rest: Option<Rest>) {
        Arc::make_mut(&mut self.history).set_ocr_rest(rest);
    }

    /// The store revision of the bytes the edits are on. Undo and Redo of a file entry return to it.
    pub fn file_revision(&self) -> u64 {
        self.history.revision()
    }

    /// Which bytes are current, as a count of the file entries' changes: views reopen when it moves.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}
