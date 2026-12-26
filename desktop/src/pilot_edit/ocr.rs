//! An OCR result joins the document as one working revision (M20, section 11.1 item 5): the store
//! commits the searchable copy only if the bytes the run read are still the document's current ones
//! and the run was not stopped, both checked under the directory lock a Save also takes (S0, S2).
//! Electron's `replaceWorkingCopyFromPath` with `expectedDocumentRevisionToken`.
//!
//! Pending annotations stay pending: they were never in the bytes the run read, and the next Save
//! writes them onto the searchable copy. Saved ones are in those bytes, which the engine carries over,
//! and a Save finds them again by their `/NM` name. The drafts a crash keeps are rebound to the new
//! revision in the same commit.
use super::{
    Error, NoteDrafts, PilotEdit, Slot, changed, ensure_directory, holds_content, recovery,
    store_error,
};
use crate::{
    engine,
    store::{
        directory::{Change, DraftsAfter, Mutation, MutationResult, Source},
        fsio,
        lease::ReadLease,
    },
};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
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
    /// The file's revision when the run read it as opened.
    pub file_revision: Option<String>,
    /// Keeps the working revision's file while the run reads it.
    #[allow(dead_code, reason = "held, never read")]
    pub lease: Option<ReadLease>,
    document: Arc<Slot>,
    /// The private copy a run of the file as opened reads instead of the file.
    snapshot: OnceLock<(engine::Scratch, String)>,
}

impl OcrBasis {
    /// The store revision read. The file as opened becomes revision 1.
    pub fn revision(&self) -> u64 {
        self.expected.unwrap_or(1)
    }

    /// The bytes the whole run reads. Another program can write to the file as opened at any time, so
    /// the run gets its own copy, and only of the version the document shows. Copies the file where
    /// the disk cannot share it: call it on a worker.
    pub fn settle(&self, stopped: &dyn Fn() -> bool) -> Result<PathBuf, Error> {
        if self.file_revision.is_none() {
            return Ok(self.input.clone());
        }
        if let Some((scratch, _)) = self.snapshot.get() {
            return Ok(scratch.path().join(SNAPSHOT));
        }
        let (fact, opened) = match self.document.directory.lock().unwrap().as_mut() {
            Some(directory) => {
                let (path, fact) = self.document.destination(directory)?.ok_or_else(changed)?;
                if path != self.input || directory.snapshot().current.is_some() {
                    return Err(changed());
                }
                (fact, self.document.opened_content(directory))
            }
            None => (
                self.document.unchanged(&self.input).ok_or_else(changed)?,
                self.document.content.get().cloned(),
            ),
        };
        let scratch = engine::Scratch::create()?;
        let copy = scratch.path().join(SNAPSHOT);
        if fsio::clone_new_working(&self.input, &copy).is_err() {
            let _ = std::fs::remove_file(&copy);
            copy_stoppable(&self.input, &copy, stopped)?;
        }
        if stopped() {
            return Err(Error::new("cancelled", "OCR was stopped."));
        }
        let bytes = super::content(&mut File::open(&copy)?)?;
        // A same-size rewrite can preserve the date. Where the opened bytes
        // were not recorded, check the copy against the still-open version.
        if let Some(opened) = opened {
            if opened != bytes {
                return Err(changed());
            }
        } else {
            if holds_content(&self.input, &bytes).as_ref() != Some(&fact) {
                return Err(changed());
            }
            if self.document.fact.as_ref() == Some(&fact)
                && self.document.content.get_or_init(|| bytes.clone()) != &bytes
            {
                return Err(changed());
            }
        }
        let (scratch, _) = self.snapshot.get_or_init(|| (scratch, bytes));
        Ok(scratch.path().join(SNAPSHOT))
    }

    /// Without a snapshot (a correction) the engine read a mutable path.
    /// Matching bytes at the end cannot vouch for what it read in between.
    fn read_from(&self, file: &Path, revision: &str) -> Result<bool, Error> {
        match self.snapshot.get() {
            Some((_, bytes)) => Ok(holds_content(file, bytes).is_some()),
            None => Ok(engine::file_revision(file)? == revision),
        }
    }
}

const SNAPSHOT: &str = "opened.pdf";

fn copy_stoppable(source: &Path, target: &Path, stopped: &dyn Fn() -> bool) -> Result<(), Error> {
    let (mut from, mut to) = (File::open(source)?, File::create_new(target)?);
    let mut buffer = vec![0; 1 << 20];
    loop {
        if stopped() {
            return Err(Error::new("cancelled", "OCR was stopped."));
        }
        match from.read(&mut buffer)? {
            0 => return Ok(()),
            read => to.write_all(&buffer[..read])?,
        }
    }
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
                document: self.document.clone(),
                snapshot: OnceLock::new(),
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
            document: self.document.clone(),
            snapshot: OnceLock::new(),
        })
    }

    /// Whether the document is still the one the run read, for a result that commits nothing.
    /// `adopt_ocr` asks the same of a copy, under the directory lock. Call it on a worker.
    pub fn ocr_holds(&self, basis: &OcrBasis) -> bool {
        if !Arc::ptr_eq(&self.document, &basis.document)
            || basis
                .file_revision
                .as_ref()
                .is_some_and(|read| !basis.read_from(&basis.input, read).unwrap_or(false))
        {
            return false;
        }
        let slot = self.document.directory.lock().unwrap();
        let current = slot
            .as_ref()
            .and_then(|document| document.state().current)
            .map_or(1, |current| current.id);
        current == basis.revision()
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
        if !Arc::ptr_eq(&self.document, &basis.document) {
            return Err(changed());
        }
        let changed = || Error::new("revision", "The document changed while OCR ran.");
        let mut slot = self.document.directory.lock().unwrap();
        let document = ensure_directory(&mut slot, &self.document, &self.source, revision)?;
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
            if !basis.read_from(&destination, read)?
                || self.document.destination(document)?.is_none()
            {
                return Err(changed());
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
