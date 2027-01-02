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
    CopyAttempt, DuringSave, Error, PilotEdit, during_save, opening_directory, store_error,
};
use crate::{
    engine, jobs,
    store::{
        self,
        directory::{Change, DraftsAfter, Mutation, MutationResult, Source},
        lease::ReadLease,
        reach, witness,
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
    pub(crate) stop: jobs::Stop,
    pinned: std::sync::OnceLock<Pinned>,
    opened: Arc<super::Slot>,
    admitted: std::sync::OnceLock<String>,
    /// The working revision read, or none when the run read the file as opened.
    pub expected: Option<u64>,
    /// The file's revision when the run read it as opened.
    pub file_revision: Option<String>,
    /// Keeps the working revision's file while the run reads it.
    pub lease: Option<ReadLease>,
}

struct Pinned {
    copy: jobs::Output,
    lasting: Option<String>,
}

impl OcrBasis {
    /// Whether this basis already has an admitted source (a working lease, or a disk file verified on the worker).
    pub(crate) fn was_admitted(&self) -> bool {
        self.lease.is_some() || self.admitted.get().is_some()
    }

    /// Workers reopen the same private bytes for every engine phase.
    pub fn pin(&self, wanted: impl Fn() -> bool) -> Result<&PathBuf, Error> {
        if self.lease.is_some() {
            return Ok(&self.input);
        }
        if let Some(pin) = self.pinned.get() {
            return Ok(&pin.copy.path);
        }
        let deferred = self.admitted.get().is_none();
        let changed = || {
            Error::new(
                if deferred { "file-changed" } else { "revision" },
                "The file changed before OCR",
            )
        };
        let seen = witness::Seen::at_path(&self.input, false)?.ok_or_else(|| {
            if deferred {
                Error::new("no-document", "The file is no longer readable")
            } else {
                changed()
            }
        })?;
        if !wanted() {
            return Err(Error::new("cancelled", "OCR stopped"));
        }
        let fact = seen.fact();
        let (length, _) = witness::size_and_mtime(fact).ok_or_else(changed)?;
        let retimed = self
            .admitted
            .get()
            .is_some_and(|admitted| admitted != seen.approval());
        let trusted_opening = self.opened.trusted(seen.approval());
        let same_fact = self.opened.approval.as_ref().map_or_else(
            || {
                if deferred {
                    engine::witness_revision(fact) == self.file_revision
                } else {
                    !retimed
                }
            },
            |opened| witness::same(Some(opened.fact()), Some(fact)),
        );
        if !trusted_opening && self.opened.content.get().is_none() && !same_fact {
            return Err(changed());
        }
        // A weak opening clock can miss a same-tick rewrite outside a large PDF's sample.
        let full = |e: &std::io::Error| {
            matches!(
                e.kind(),
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
            )
        };
        let no_room = || {
            if trusted_opening && !retimed {
                let _ = self.admitted.set(seen.approval().to_owned());
                Ok(&self.input)
            } else {
                Err(super::scratch_error(std::io::ErrorKind::StorageFull.into()))
            }
        };
        let scratch = match store::drill::point("ocr-input")
            .and_then(|()| jobs::Output::scratch(&jobs::root(), "input.pdf"))
        {
            Err(e) if full(&e) => return no_room(),
            result => result?,
        };
        let path = &scratch.path;
        let copied = store::fsio::clone_new_working(&self.input, path).is_ok()
            || match super::copy_version(&self.input, fact, None, path, store::leaves_room, &wanted)
            {
                Ok(CopyAttempt::Copied) => true,
                Ok(CopyAttempt::NoRoom) => false,
                Ok(CopyAttempt::Interrupted | CopyAttempt::Stopped) => return Err(changed()),
                Err(e) if full(&e) => false,
                Err(e) => return Err(e.into()),
            };
        if !wanted() || !seen.admits(&std::fs::File::open(&self.input)?) {
            return Err(changed());
        }
        if !copied {
            return no_room();
        }
        if std::fs::metadata(path)?.len() != length {
            return Err(changed());
        }
        if !trusted_opening
            && !self
                .opened
                .check_opening(&mut std::fs::File::open(path)?, None, None)?
                .holds(same_fact)
        {
            return Err(changed());
        }
        let _ = self.admitted.set(seen.approval().to_owned());
        let pin = self.pinned.get_or_init(|| Pinned {
            copy: scratch,
            lasting: seen.lasting(),
        });
        Ok(&pin.copy.path)
    }

    /// Compare outside the directory lock. Only paths and cancellation cross
    /// into the watched read, so a late answer cannot change the store.
    fn proof(&self) -> Option<(String, String, Option<String>)> {
        let admitted = self.admitted.get()?.clone();
        let path = self.input.clone();
        let stop = self.stop.clone();
        let pin = self
            .pinned
            .get()
            .map(|p| (p.copy.path.clone(), p.lasting.clone()));
        let known = self.opened.content.get().cloned();
        let opening_proved = known.is_some() || pin.is_some() || self.opened.trusted(&admitted);
        reach::while_it_delivers(&self.input, reach::patience_for(&self.input), move || {
            reach::still_wanted().ok()?;
            let seen = witness::Seen::at_path(&path, false).ok()??;
            let approval = seen.approval().to_owned();
            // Only an initial lasting observation of the verified bytes can authorize a later read.
            let lasting = seen.lasting().filter(|_| opening_proved);
            let (length, _) = witness::size_and_mtime(witness::approved_fact(&approval)?)?;
            let digest = match pin {
                Some((copy, lasting)) if lasting.as_ref() != Some(&approval) => {
                    let mut file = std::fs::File::open(copy).ok()?;
                    let mut hash = witness::ContentHasher::default();
                    if file.metadata().ok()?.len() != length
                        || !witness::compare(&path, &mut file, length, |bytes| {
                            hash.update(bytes);
                            !stop.stopped() && reach::still_wanted().is_ok()
                        })
                        .ok()?
                    {
                        return None;
                    }
                    hash.finish()
                }
                Some((copy, _)) => known
                    .clone()
                    .or_else(|| witness::content_of_path(&copy, length).ok())?,
                None if approval == admitted => witness::content_of_path(&path, length).ok()?,
                None => return None,
            };
            (known.is_none_or(|opened| opened == digest) && !stop.stopped())
                .then_some((approval, digest, lasting))
        })?
    }

    /// The store revision read. The file as opened becomes revision 1.
    pub fn revision(&self) -> u64 {
        self.expected.unwrap_or(1)
    }
}

impl PilotEdit {
    fn build_basis(
        &self,
        input: PathBuf,
        expected: Option<u64>,
        file_revision: Option<String>,
        admitted: Option<String>,
        lease: Option<ReadLease>,
    ) -> OcrBasis {
        OcrBasis {
            stop: Default::default(),
            pinned: Default::default(),
            opened: self.document.clone(),
            admitted: admitted.map_or_else(Default::default, std::sync::OnceLock::from),
            file_revision,
            input,
            expected,
            lease,
        }
    }

    /// The bytes an OCR run reads now: what the views show.
    pub fn ocr_basis(&self) -> Result<OcrBasis, Error> {
        let slot = self.document.hold();
        let document = slot.as_ref();
        if let Some(document) = document
            && let Some(current) = document.state().current
            && let Some(lease) = document.lease_current()
        {
            return Ok(self.build_basis(
                lease.path.clone(),
                Some(current.id),
                None,
                None,
                Some(lease),
            ));
        }
        let input = document
            .and_then(|document| document.state().destination)
            .map_or_else(|| self.source.clone(), PathBuf::from);
        // The drive is asked without the directory.
        drop(slot);
        let admitted = witness::approval(&input)?.ok_or_else(super::changed)?;
        let revision = witness::approved_fact(&admitted)
            .and_then(engine::witness_revision)
            .ok_or_else(super::changed)?;
        Ok(self.build_basis(input, None, Some(revision), Some(admitted), None))
    }

    /// What an OCR run will read, taken from memory without touching the drive.
    /// `OcrBasis::pin` admits the on-disk file on the worker and compares `expected_file_revision`.
    pub fn ocr_basis_for(&self, expected_file_revision: Option<String>) -> Option<OcrBasis> {
        let shown = self.document.shown();
        if let Some((id, lease)) = shown.current {
            return Some(self.build_basis(lease.path.clone(), Some(id), None, None, Some(lease)));
        }
        let input = shown.destination.unwrap_or_else(|| self.source.clone());
        Some(self.build_basis(input, None, Some(expected_file_revision?), None, None))
    }

    /// Whether the document is still the one the run read, for a result that commits nothing.
    /// Call on a worker, as for `apply_ocr`.
    pub fn ocr_holds(&self, basis: &OcrBasis) -> bool {
        let proof = basis.proof();
        let slot = self.document.directory.lock().unwrap();
        let manifest = slot.as_ref().map(|doc| doc.snapshot());
        let current = manifest
            .and_then(|m| m.current.as_ref())
            .map_or(1, |r| r.id);
        let path = manifest
            .and_then(|m| m.destination.as_deref())
            .map_or(basis.input.as_path(), Path::new);
        current == basis.revision()
            && !basis.stop.stopped()
            && (basis.file_revision.is_none()
                || proof.is_some_and(|(approval, _, _)| {
                    witness::approval(path).ok().flatten() == Some(approval)
                }))
    }

    #[cfg(test)]
    pub fn adopt_ocr(
        &self,
        basis: &OcrBasis,
        revision: &str,
        candidate: &Path,
        notes: &super::NoteDrafts,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Adopted, Error> {
        let during = DuringSave::new(self.clone());
        let _ = during.update(self.clone(), notes.clone());
        self.apply_ocr(basis, revision, candidate, || Some(during), None, stopped)
    }

    /// Commits `candidate` as the working revision. `revision` is the file revision the document's
    /// first view read, which a new directory checks. Runs on a worker; `stopped` is asked last.
    pub fn apply_ocr(
        &self,
        basis: &OcrBasis,
        revision: &str,
        candidate: &Path,
        handover: impl FnOnce() -> Option<DuringSave>,
        review: Option<crate::ocr::review::Drafts>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Adopted, Error> {
        let changed = || Error::new("revision", "The document changed while OCR ran.");
        let file_changed = || {
            Error::new(
                "file-changed",
                "Could not confirm that the file on disk is the same one.",
            )
        };
        let proof = basis.proof();
        if stopped() {
            return Err(Error::new("cancelled", "OCR stopped before adoption"));
        }
        if basis.file_revision.is_some() && proof.is_none() {
            return Err(file_changed());
        }
        let mut slot = self.document.hold();
        if slot.is_none() {
            let opened = self
                .document
                .fact
                .as_deref()
                .and_then(engine::witness_revision);
            if opened.as_deref() != Some(revision) {
                return Err(file_changed());
            }
            *slot = Some(opening_directory(&self.document, &self.source)?);
        }
        let document = slot.as_mut().ok_or_else(changed)?;
        // The run can have read the destination before its private copy became revision 1.
        if super::history_revision(document) != basis.revision() {
            return Err(changed());
        }
        let before = document.state();
        if stopped() {
            return Err(Error::new("cancelled", "OCR stopped before adoption"));
        }
        // A late annotation inventory can need this same directory to preserve a
        // draft it could not replay. Never wait for the window under its lock.
        drop(slot);
        let during = handover().ok_or_else(|| Error::new("cancelled", "Document closed"))?;
        let mut slot = self.document.hold();
        let document = slot.as_mut().ok_or_else(changed)?;
        let state = document.state();
        let materialized = before.current.is_none()
            && state.baseline == before.baseline
            && state
                .current
                .as_ref()
                .is_some_and(|r| document.snapshot().is_unchanged_baseline_copy(r));
        if state.id != before.id
            || state.byte_revision != before.byte_revision
            || (state.current != before.current && !materialized)
        {
            return Err(changed());
        }
        if stopped() {
            return Err(Error::new("cancelled", "OCR stopped before adoption"));
        }
        // The window has retired its ordinary draft writer. Give new edits a
        // durable place before releasing the directory for a late revision one.
        let (files, _) = document.begin_meanwhile();
        during.begin(files.clone(), document.id(), basis.revision());
        let written = during.write_anew();
        let mut matches = true;
        if written
            && let Some((_, digest, _)) = &proof
            && let Some(lease) = document.lease_current()
        {
            let path = lease.path.clone();
            let stop = basis.stop.clone();
            drop(slot);
            let read = reach::while_it_delivers(&path, reach::patience_for(&path), move || {
                let mut file = std::fs::File::open(&lease.path).ok()?;
                let mut hash = witness::ContentHasher::default();
                witness::read_first(&mut file, lease.length, |bytes| {
                    if stop.stopped() {
                        return Err(std::io::ErrorKind::Interrupted.into());
                    }
                    hash.update(bytes);
                    reach::still_wanted()
                })
                .ok()?;
                Some(hash.finish())
            });
            matches = read.flatten().as_ref() == Some(digest);
            slot = self.document.hold();
        }
        let document = slot
            .as_mut()
            .filter(|d| d.id() == state.id)
            .ok_or_else(changed)?;
        let result = (|| {
            let refused = || Error::new("drafts", "Cannot protect edits during OCR");
            if !written {
                return Err(refused());
            }
            if stopped() {
                return Err(Error::new("cancelled", "OCR stopped before adoption"));
            }
            if !matches {
                return Err(file_changed());
            }
            let now = document.state();
            if now.current != state.current
                || now.byte_revision != state.byte_revision
                || now.baseline != state.baseline
                || now.destination != state.destination
            {
                return Err(changed());
            }
            #[cfg(test)]
            store::drill::point("ocr-before-source-check")?;
            if let Some((approval, _, _)) = &proof {
                let destination = now.destination.as_deref().ok_or_else(file_changed)?;
                let present = witness::approval(Path::new(destination)).ok().flatten();
                if document.is_away() || present.as_ref() != Some(approval) {
                    return Err(file_changed());
                }
            }
            if let Some((approval, digest, lasting)) = &proof
                && self.document.recovery_file != super::RecoveryFile::Changed
            {
                let fact = witness::approved_fact(approval).ok_or_else(file_changed)?;
                if document
                    .snapshot()
                    .opened_content()
                    .is_some_and(|old| old != digest)
                {
                    return Err(file_changed());
                }
                if document.snapshot().current.is_none()
                    && document.snapshot().opened_content().is_none()
                {
                    document
                        .describe_opened(digest, None, None)
                        .map_err(store_error)?;
                }
                let manifest = document.snapshot();
                let lasting = lasting.clone().or_else(|| {
                    manifest
                        .baseline_approval()
                        .filter(|before| *before == approval.as_str())
                        .map(str::to_owned)
                });
                if !witness::same(manifest.baseline.as_deref(), Some(fact))
                    || manifest.baseline_approval() != lasting.as_deref()
                {
                    document
                        .rebaseline_seen(fact.to_owned(), lasting)
                        .map_err(store_error)?;
                }
            }
            let expected = state.current.as_ref().map(|current| current.id);
            let next = document.snapshot().next;
            store::drill::delay_at("ocr-adoption");
            let (drafts, _, snapshot) = during.settle(during_save::Change::Ocr(review), next)?;
            if during.write() != Some(true) {
                return Err(refused());
            }
            let mutation = Mutation {
                change: Change::Rewrite {
                    source: Source::Path(candidate),
                    imported: false,
                    open_only: false,
                    destination: None,
                },
                drafts: DraftsAfter::Replace(drafts),
                // Recognized text is new text: search and selection read it afresh.
                inherit_text_identity: false,
            };
            if stopped() {
                return Err(Error::new("cancelled", "OCR stopped before adoption"));
            }
            #[cfg(test)]
            store::drill::point("ocr-before-regular")?;
            let result = document.mutate(expected, mutation).map_err(store_error)?;
            if matches!(result, MutationResult::Committed(_)) {
                during.ocr_committed(snapshot, &files);
            }
            Ok(result)
        })();
        document.leave_meanwhile(files);
        match result? {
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

    /// A25: writes the review's word corrections into the OCR layer of the bytes `basis` read, ready
    /// for the shared draft handover. Runs the engine and the store: call it on a worker.
    pub fn correct_ocr(
        &mut self,
        basis: &OcrBasis,
        page: &crate::ocr::review::Page,
        correction: &serde_json::Value,
    ) -> Result<(engine::Scratch, PathBuf), Error> {
        let input = basis.pin(|| true)?;
        let job = serde_json::json!({"kind": "pdf-operation", "options": {
            "operation": "saveMutations", "payload": {"ocrCorrection": correction}
        }});
        let scratch = engine::Scratch::create()?;
        let result = engine::run(&[input], &scratch, job)?;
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
        Ok((scratch, output))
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
