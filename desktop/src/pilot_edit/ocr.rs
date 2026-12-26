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
    scratch_error, store_error,
};
use crate::{
    engine,
    store::{
        directory::{Change, DraftsAfter, Mutation, MutationResult, Source},
        fsio,
        lease::ReadLease,
        witness,
    },
};
use std::{
    fs::File,
    io::{self, Read, Write},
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
    /// The original that passed selection, even if no page needed OCR.
    selected: OnceLock<String>,
    /// The private input for recognition and validation, only after selection.
    snapshot: OnceLock<(engine::Scratch, String)>,
}

impl OcrBasis {
    /// The store revision read. The file as opened becomes revision 1.
    pub fn revision(&self) -> u64 {
        self.expected.unwrap_or(1)
    }

    /// Selection is read-only and needs no private copy. Keep the file open
    /// and check both it and its name around the engine call.
    pub fn preflight<T>(
        &self,
        stopped: &dyn Fn() -> bool,
        select: impl FnOnce(&Path) -> T,
    ) -> Result<T, Error> {
        check_stop(stopped)?;
        if self.file_revision.is_none() {
            return Ok(select(&self.input));
        }
        let (mut file, approval, opened) = self.original()?;
        let check = |file: &mut File| -> Result<(), Error> {
            if let Some(known) = &opened
                && transfer(file, io::sink(), stopped)? != *known
            {
                return Err(changed());
            }
            self.check_file(file, &approval)
        };
        check(&mut file)?;
        let result = select(&self.input);
        check_stop(stopped)?;
        if witness::tells_last_change(&approval) {
            self.check_file(&file, &approval)?;
        } else {
            check(&mut file)?;
        }
        let _ = self.selected.set(opened.unwrap_or(approval));
        Ok(result)
    }

    fn original(&self) -> Result<(File, String, Option<String>), Error> {
        let opened = match self.document.directory.lock().unwrap().as_mut() {
            Some(directory) => {
                let (path, _) = self.document.destination(directory)?.ok_or_else(changed)?;
                // The first stored note can create revision 1 while models
                // load. It preserves the opened bytes, unlike a page edit.
                let manifest = directory.snapshot();
                if (path != self.input && path != fsio::resolve_destination(&self.input)?)
                    || manifest
                        .current
                        .as_ref()
                        .is_some_and(|revision| !manifest.is_unchanged_baseline_copy(revision))
                {
                    return Err(changed());
                }
                self.document.opened_content(directory)
            }
            None => self.document.content.get().cloned(),
        };
        let file = File::open(&self.input).map_err(|_| changed())?;
        let approval = witness::approval_of_file(&file)?;
        // A large file may have only a sample. A rewrite between the
        // sampled blocks can keep both the length and modification date.
        if opened.is_none()
            && (self.document.fact.is_none()
                || !self
                    .document
                    .opened_approval
                    .as_ref()
                    .is_some_and(|a| witness::proves_unchanged(a, &approval))
                || self
                    .document
                    .sample
                    .get()
                    .is_some_and(|sample| super::sample(&self.input).as_ref().ok() != Some(sample)))
        {
            return Err(changed());
        }
        Ok((file, approval, opened))
    }

    fn check_file(&self, file: &File, approval: &str) -> Result<(), Error> {
        if witness::approval_of_file(file)? != approval
            || witness::approval(&self.input)?.as_deref() != Some(approval)
        {
            return Err(changed());
        }
        Ok(())
    }

    /// After selection and model loading, give recognition and validation
    /// one immutable input. A working revision already has its own lease.
    pub fn settle(&self, stopped: &dyn Fn() -> bool) -> Result<PathBuf, Error> {
        check_stop(stopped)?;
        if self.file_revision.is_none() {
            return Ok(self.input.clone());
        }
        if let Some((scratch, _)) = self.snapshot.get() {
            return Ok(scratch.path().join(SNAPSHOT));
        }
        let (mut file, approval, opened) = self.original()?;
        let scratch = engine::Scratch::create().map_err(scratch_error)?;
        let copy = scratch.path().join(SNAPSHOT);
        let bytes = match fsio::clone_new_working(&self.input, &copy) {
            Ok(()) => {
                let bytes = transfer(&mut File::open(&copy)?, io::sink(), stopped)?;
                // Cloning takes a path. If we only had a sample, check the
                // clone against the handle we checked before the clone.
                if opened.is_none() && transfer(&mut file, io::sink(), stopped)? != bytes {
                    return Err(changed());
                }
                bytes
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
                ) =>
            {
                return Err(scratch_error(error));
            }
            Err(_) => {
                let _ = std::fs::remove_file(&copy);
                let needed = file.metadata()?.len();
                if crate::store::installed::available_space(scratch.path())
                    .is_ok_and(|free| free < needed)
                {
                    return Err(scratch_error(io::ErrorKind::StorageFull.into()));
                }
                #[cfg(test)]
                crate::store::drill::point("ocr-copy").map_err(scratch_error)?;
                let target = File::create_new(&copy).map_err(scratch_error)?;
                transfer(&mut file, target, stopped)?
            }
        };
        self.check_file(&file, &approval)?;
        if opened.is_some_and(|known| known != bytes)
            || (self.document.opened_approval.as_ref() == Some(&approval)
                && self.document.content.get_or_init(|| bytes.clone()) != &bytes)
        {
            return Err(changed());
        }
        let (scratch, _) = self.snapshot.get_or_init(|| (scratch, bytes));
        Ok(scratch.path().join(SNAPSHOT))
    }

    fn read_from(&self, file: &Path, revision: &str) -> Result<bool, Error> {
        if let Some((_, bytes)) = self.snapshot.get() {
            return Ok(holds_content(file, bytes).is_some());
        }
        if let Some(selected) = self.selected.get() {
            if let Some(bytes) = witness::content_fact(selected) {
                return Ok(holds_content(file, bytes).is_some());
            }
            return witness::is_approved(file, Some(selected)).map_err(Into::into);
        }
        // An unsettled correction read a mutable path.
        Ok(engine::file_revision(file)? == revision)
    }
}

const SNAPSHOT: &str = "opened.pdf";

fn check_stop(stopped: &dyn Fn() -> bool) -> Result<(), Error> {
    if stopped() {
        return Err(Error::new("cancelled", "OCR was stopped."));
    }
    Ok(())
}

/// Witness the bytes in the same pass that copies them on non-cloning disks.
fn transfer(
    source: &mut File,
    mut target: impl Write,
    stopped: &dyn Fn() -> bool,
) -> Result<String, Error> {
    use std::io::Seek;
    source.rewind()?;
    let length = source.metadata()?.len();
    let mut input = source.take(length);
    let mut hash = witness::ContentHasher::default();
    let mut buffer = vec![0; 1 << 20];
    loop {
        check_stop(stopped)?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            if input.limit() != 0 {
                return Err(changed());
            }
            return Ok(hash.finish());
        }
        target.write_all(&buffer[..count]).map_err(scratch_error)?;
        hash.update(&buffer[..count]);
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
                selected: OnceLock::new(),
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
            selected: OnceLock::new(),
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
