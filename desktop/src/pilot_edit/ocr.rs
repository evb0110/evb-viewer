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
    store::{
        directory::{
            Change, CheckedRewrite, DraftsAfter, Mutation, MutationResult, Reconciled, Source,
        },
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

/// What an OCR run reads, and what must still hold when its result is adopted.
pub struct OcrBasis {
    pub input: PathBuf,
    /// The working revision read, or none when the run read the file as opened.
    pub expected: Option<u64>,
    /// A new store directory starts at zero, before any change of the bytes.
    pub byte_revision: u64,
    /// Whether the store directory had a protected original when the run started.
    pub protected_original: bool,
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
        let slot = self.document.directory.lock().unwrap();
        let document = slot.as_ref();
        if let Some(document) = document {
            let state = document.state();
            if let Some(current) = state.current
                && let Some(lease) = document.lease_current()
            {
                return Ok(OcrBasis {
                    input: lease.path.clone(),
                    expected: Some(current.id),
                    byte_revision: state.byte_revision,
                    protected_original: state.protected_original.is_some(),
                    file_revision: None,
                    lease: Some(lease),
                });
            }
            let input = state
                .destination
                .map_or_else(|| self.source.clone(), PathBuf::from);
            return Ok(OcrBasis {
                file_revision: Some(engine::file_revision(&input)?),
                input,
                expected: None,
                byte_revision: state.byte_revision,
                protected_original: state.protected_original.is_some(),
                lease: None,
            });
        }
        let input = self.source.clone();
        Ok(OcrBasis {
            file_revision: Some(engine::file_revision(&input)?),
            input,
            expected: None,
            byte_revision: 0,
            protected_original: false,
            lease: None,
        })
    }

    /// Whether the document is still the one the run read, for a result that commits nothing.
    /// `adopt_ocr` asks the same of a copy, under the directory lock. Call it on a worker.
    pub fn ocr_holds(&self, basis: &OcrBasis) -> bool {
        let slot = self.document.directory.lock().unwrap();
        if let Some(document) = slot.as_ref() {
            let state = document.state();
            if state.byte_revision != basis.byte_revision
                || state.protected_original.is_some() != basis.protected_original
            {
                return false;
            }
        }
        let current = slot
            .as_ref()
            .and_then(|document| document.state().current)
            .map_or(1, |current| current.id);
        current == basis.expected.unwrap_or(1)
            && basis.file_revision.as_ref().is_none_or(|read| {
                engine::file_revision(&basis.input).is_ok_and(|now| now == *read)
            })
    }

    /// Comparing a lost rewrite is read-only. A closing window can abandon
    /// this worker without waiting for it or letting it start a later change.
    pub(crate) async fn check_ocr(&self, candidate: &Path) -> Result<CheckedRewrite, Error> {
        let check = {
            let slot = self.document.directory.lock().unwrap();
            slot.as_ref()
                .ok_or_else(super::changed)?
                .check_rewrite(candidate)
                .map_err(store_error)?
        };
        #[cfg(test)]
        crate::store::drill::testing::wait_for_comparison().await;
        check.read().map_err(store_error)
    }

    pub(crate) fn settle_ocr(
        &self,
        basis: &OcrBasis,
        checked: CheckedRewrite,
    ) -> Result<Option<Adopted>, Error> {
        let mut slot = self.document.directory.lock().unwrap();
        let directory = slot.as_mut().ok_or_else(super::changed)?;
        let outcome = checked.settle(directory).map_err(store_error)?;
        Ok(self.reconciled_ocr(directory, basis, outcome))
    }

    fn reconciled_ocr(
        &self,
        directory: &mut super::DocumentDirectory,
        basis: &OcrBasis,
        outcome: Reconciled,
    ) -> Option<Adopted> {
        match outcome {
            Reconciled::NotApplied => None,
            Reconciled::Applied(after) => {
                let mut kept = self.history.file_revisions();
                kept.extend([basis.revision(), after]);
                self.document.keep_revisions(directory, kept);
                Some(Adopted { after })
            }
        }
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
        let mut slot = self.document.directory.lock().unwrap();
        // The first view may have opened a different file even before OCR started.
        let document = ensure_directory(&mut slot, &self.document, &self.source, revision)
            .map_err(|error| match error.code.as_str() {
                "revision" => file_changed(),
                _ => error,
            })?;
        let state = document.state();
        if state.byte_revision != basis.byte_revision
            || state.protected_original.is_some() != basis.protected_original
        {
            return Err(changed());
        }
        let outcome = document
            .reconcile_uncertain(candidate)
            .map_err(|error| store_error(error).with_reason(engine::UserReason::ChangeUncertain))?;
        if let Some(adopted) = self.reconciled_ocr(document, basis, outcome) {
            return Ok(adopted);
        }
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
        let drafts = recovery::encode(self, notes, document.id(), next)?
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

    /// The store revision of the bytes the edits are on. Undo and Redo of a file entry return to it.
    pub fn file_revision(&self) -> u64 {
        self.history.revision()
    }

    /// Which bytes are current, as a count of the file entries' changes: views reopen when it moves.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}
