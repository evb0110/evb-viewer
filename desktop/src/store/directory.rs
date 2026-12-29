//! One document directory: `packages/document-store/documentDirectory.ts`.
//!
//! `manifest.json` is the only commit point. Revision files `r<id>.<ext>` are immutable up to the lengths the
//! manifest names (appends grow them past that and commit by naming more); the drafts file it names is
//! immutable too. Every call takes `&mut self`, so calls on one directory run one at a time, as the
//! TypeScript queue runs them. A directory owns its Save and Save As transaction (section 10.2):
//!
//! - S0 reserve: the expected revision, the signed-original policy and the destination lock, before anything.
//! - S1 freeze and S2 stage: pending edits become a revision file nobody names until the manifest does.
//! - S2a working commit: the manifest names the new revision before publication starts.
//! - S3 prepare: the pending publish names the staging file, then the witness the destination will have.
//! - S4 commit: the checked atomic replacement (`replace.rs`), keeping displaced bytes.
//! - S5 acknowledge: the destination's witness becomes the baseline and the record goes.
//! - S6 release: files nothing names are removed once no read lease holds them.
//!
//! A crash at any point leaves state `open` recovers: it cuts unfinished appends, removes files the manifest
//! does not name, and settles a publish whose outcome is unknown.

use super::installed::{inspection, next};
use super::kept_notices::KeptOriginal;
use super::lease::{self, Leases, ReadLease};
use super::manifest::{
    self, DOCUMENTS_DIR, Foreign, HistoryRevision, MANIFEST_NAME, Manifest, PendingPublish,
    Revision,
};
use super::meanwhile::{self, Meanwhile};
use super::signed::{self, Protected};
use super::{Store, StoreError, drill, fsio, gate, publication, reach, witness};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const COPY_BYTES: usize = 4 * 1024 * 1024;

/// Where a new revision file's bytes come from.
pub enum Source<'a> {
    /// Copied from a file outside the store (cloned where the system can).
    Path(&'a Path),
    /// As `Path`, refused where the disk would copy the bytes instead of sharing them.
    Clone(&'a Path),
    #[allow(
        dead_code,
        reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
    )]
    Bytes(&'a [u8]),
    /// Written by the caller into the created file.
    Writer(&'a mut dyn FnMut(&mut File) -> io::Result<()>),
    /// A file the caller wrote on the store's volume and gives up.
    Move(&'a Path),
}

pub enum DraftsAfter {
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    Keep,
    Clear,
    Replace(Value),
}

pub enum Change<'a> {
    #[allow(
        dead_code,
        reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
    )]
    Append(&'a [u8]),
    /// New bytes. `imported`: the person's own bytes without a destination, so they are the baseline.
    /// `open_only`: bytes only an open produced (decryption, normalization), never a user edit.
    Rewrite {
        source: Source<'a>,
        imported: bool,
        open_only: bool,
        destination: Option<String>,
    },
    /// What the caller appended to the current file in place after `own_current_file`.
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    Extend { ocr_applied: bool },
}

pub struct Mutation<'a> {
    pub change: Change<'a>,
    pub drafts: DraftsAfter,
    /// Reuse the parent's text identity: only for writers proven to keep page text and geometry.
    pub inherit_text_identity: bool,
}

impl<'a> Mutation<'a> {
    pub fn new(change: Change<'a>) -> Self {
        Self {
            change,
            drafts: DraftsAfter::Clear,
            inherit_text_identity: false,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum MutationResult {
    Committed(Revision),
    Stale { current: Option<Revision> },
    Conflict,
}

#[derive(Debug, PartialEq)]
#[allow(
    dead_code,
    reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
)]
pub enum RestoreResult {
    /// `None`: the document reads its destination again.
    Committed(Option<Revision>),
    Stale {
        current: Option<Revision>,
    },
    Conflict,
}

#[derive(Debug, PartialEq)]
pub enum DraftResult {
    Stored(Option<Revision>),
    Stale { current: Option<Revision> },
}

#[derive(Debug, PartialEq)]
pub enum SaveResult {
    Saved {
        revision: Option<Revision>,
        /// The SHA-256 of the bytes of `revision`, as they were published. Another program may have
        /// written the destination since.
        sha256: Option<String>,
        /// Bytes another program wrote around the publication, kept beside the destination.
        kept_original: Option<KeptOriginal>,
        /// The destination's volume refused the access rights the replaced file had of its own.
        lost_rights: bool,
        /// The destination was written but the acknowledgement failed; the record stays for recovery.
        acknowledgment_error: Option<String>,
        pending_publish: Option<PendingPublish>,
    },
    Stale {
        current: Option<Revision>,
    },
    /// The destination changed since it was last read or written: offer Save As.
    Conflict {
        kept_original: Option<KeptOriginal>,
        acknowledgment_error: Option<String>,
        pending_publish: Option<PendingPublish>,
    },
    /// No destination a plain Save may write: a new document, or a protected signed original.
    NeedsSaveAs,
}

#[derive(Default)]
pub struct SaveOptions<'a> {
    /// The revision the caller's edits are based on; `None` when the document has no bytes of its own.
    pub expected: Option<u64>,
    /// `byte_revision` when the caller read `expected`.
    pub byte_revision: Option<u64>,
    /// Pending edits to write into the bytes first.
    pub commit: Option<Mutation<'a>>,
    /// A new destination: Save As.
    pub save_as: Option<&'a Path>,
    pub save_as_expected: publication::Expected,
}

#[derive(Default)]
pub struct DraftGuard {
    pub byte_revision: Option<u64>,
    pub baseline: Option<Option<String>>,
    pub foreign_staged: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub id: String,
    pub byte_revision: u64,
    pub current: Option<Revision>,
    pub history: Vec<HistoryRevision>,
    pub destination: Option<String>,
    pub baseline: Option<String>,
    pub text_identity: Option<String>,
    pub dirty: bool,
    pub damaged: bool,
    pub protected_original: Option<Protected>,
}

pub enum Name<'a> {
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    Ext(&'a str),
    /// The file name the document is created under; its extension, or `bin`, names the revision files.
    File(&'a str),
    Picture(&'a str, &'a crate::workspace::document::Original),
}

pub enum Init<'a> {
    /// A document opened from a file: its bytes stay there until an edit needs a copy. The destination is
    /// kept with its folder resolved (`fsio::resolve_destination`); read it back from `state().destination`.
    Destination(&'a Path),
    /// As `Destination`, for a file whose drive does not answer now: the resolved path, and the fact of the
    /// version that was opened there.
    Opened(&'a Path, String),
    /// The first working revision will be a decrypted or repaired copy of this destination.
    Prepared(&'a Path, manifest::PreparedOpen),
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    Source {
        source: Source<'a>,
        imported: bool,
        open_only: bool,
        destination: Option<String>,
    },
}

/// A commit whose end the disk did not show: it holds `next`, or the manifest from before.
struct Lost {
    reason: String,
    next: Manifest,
}

struct Created {
    length: u64,
    witness: Option<String>,
}

/// A combined record stays beside the previous drafts until the page reader accepts its contents.
struct OpeningDrafts {
    name: String,
    number: u64,
    value: Value,
}

pub struct DocumentDirectory {
    first_copy: bool,
    id: String,
    root: PathBuf,
    dir: PathBuf,
    manifest: Manifest,
    damaged: bool,
    /// The commit nobody can tell the end of; see `commit_with`. Every call is refused until the directory
    /// is opened again.
    lost: Option<Lost>,
    byte_revision: u64,
    retained: BTreeSet<u64>,
    leases: Leases,
    protected: Option<Protected>,
    /// Pairs of `(destination, kept_path)` produced when settling interrupted publishes (ED-24).
    kept_originals: Vec<KeptOriginal>,
    /// What the last Save left written of the work done meanwhile, until drafts replace it.
    meanwhile: Option<Meanwhile>,
    opening: Option<OpeningDrafts>,
    /// The number under which a running Save writes that work.
    running: Option<u64>,
    /// The drafts file this process wrote or read last, by name, and the hash of its bytes.
    drafts_seen: Option<(String, [u8; 32])>,
    /// The `witness::approval` of every revision file as this process wrote or found it, by name. Only in
    /// memory: the next process finds the files anew.
    files_seen: BTreeMap<String, String>,
}

fn extension_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext)) if manifest::is_ext(ext) => ext.to_lowercase(),
        _ => "bin".into(),
    }
}

fn unreadable_drafts(error: serde_json::Error) -> StoreError {
    StoreError::Invalid(format!("unreadable drafts: {error}"))
}

fn file_len(path: &Path) -> io::Result<u64> {
    Ok(fs::metadata(path)?.len())
}

fn open_rw(path: &Path) -> io::Result<File> {
    #[cfg(test)]
    drill::point("open-rw")?;
    fsio::retry_windows(|| OpenOptions::new().read(true).write(true).open(path))
}

/// A worker check that earns a reusable `Seen::lasting` approval for the current baseline once the
/// swap's clock step has passed, without holding the document's directory lock during the read.
pub struct BaselineApproval {
    path: PathBuf,
    baseline: String,
    original: publication::Original,
}

impl BaselineApproval {
    pub(crate) fn for_content(path: PathBuf, baseline: String, content: String) -> Self {
        Self {
            path,
            baseline,
            original: publication::Original::Content(content),
        }
    }

    /// Compares the destination against the baseline once, after the file is lasting, and returns
    /// `(destination, baseline, approval)` only when the bytes still match and nothing changed the file.
    pub fn verify(self) -> io::Result<Option<(PathBuf, String, String)>> {
        let Some(lasting) = witness::Seen::at_path(&self.path)?.and_then(witness::Seen::lasting)
        else {
            return Ok(None);
        };
        if !witness::same(witness::approved_fact(&lasting), Some(&self.baseline)) {
            return Ok(None);
        }
        let mut verified = None;
        if !self.original.compare_once(&self.path, &mut verified)? {
            return Ok(None);
        }
        Ok(verified
            .filter(|stamp| *stamp == lasting)
            .map(|approval| (self.path, self.baseline, approval)))
    }
}

/// What this process knows of the file of a revision.
#[derive(PartialEq)]
pub(crate) struct RevisionProof {
    path: PathBuf,
    length: u64,
    seen: Option<String>,
    content: Option<String>,
}

impl RevisionProof {
    /// Whether the file opens and still has the bytes this process knows. A file that nothing changed is not
    /// read. One that was touched proves itself by its content, where the store noted that.
    /// The next start opens the name, so another file may not have taken it meanwhile.
    pub(crate) fn holds(&self) -> io::Result<bool> {
        let file = fsio::retry_windows(|| File::open(&self.path))?;
        if file.metadata()?.len() < self.length {
            return Ok(false);
        }
        let found = witness::approval_of_file(&file)?;
        if self
            .seen
            .as_ref()
            .is_some_and(|seen| witness::proves_unchanged(seen, &found))
            && witness::approval(&self.path)?.as_ref() == Some(&found)
        {
            return Ok(true);
        }
        let Some(content) = &self.content else {
            return Ok(false);
        };
        let read = witness::read_unchanged(&self.path, |file, _| {
            witness::content_of_file(file, self.length)
        })?;
        Ok(read.is_some_and(|read| read == *content))
    }
}

impl DocumentDirectory {
    fn blank(store: &Store, id: String, manifest: Manifest) -> Self {
        let dir = store.root.join(DOCUMENTS_DIR).join(&id);
        let protected = signed::read(&store.root, &id)
            .filter(|protected| !manifest.has_ended_protection(protected));
        Self {
            protected,
            id,
            root: store.root.clone(),
            dir,
            manifest,
            damaged: false,
            lost: None,
            byte_revision: 0,
            retained: BTreeSet::new(),
            leases: Leases::default(),
            kept_originals: Vec::new(),
            meanwhile: None,
            opening: None,
            running: None,
            first_copy: false,
            drafts_seen: None,
            files_seen: BTreeMap::new(),
        }
    }

    /// A Save starts, whose worker keeps this directory. The caller writes what an earlier one left before
    /// it drops that.
    pub fn begin_meanwhile(&mut self) -> (Meanwhile, Option<Meanwhile>) {
        let earlier = self.meanwhile.take();
        let last = earlier.as_ref().map_or(0, |earlier| earlier.number);
        let ended = self.manifest.meanwhile_ended();
        let number = last.max(ended) + 1;
        self.running = Some(number);
        (Meanwhile::new(&self.dir, number, ended), earlier)
    }

    /// The Save is over. The next drafts replace what it left.
    pub fn leave_meanwhile(&mut self, left: Meanwhile) {
        self.meanwhile = Some(left);
        self.running = None;
    }

    pub fn has_meanwhile(&self) -> bool {
        self.meanwhile.is_some()
    }

    /// Notes in `next`, which names new drafts or discards all, that this replaces what the last Save left.
    fn replace_meanwhile(&self, next: &mut Manifest) {
        if let Some(left) = &self.meanwhile {
            next.end_meanwhile(left.number);
        }
    }

    /// Notes in `next`, which a running Save commits with all unsaved work as its drafts, that this replaces
    /// what earlier Saves left. A late write of one that failed can be over the same revision. What the
    /// running Save writes is newer than its commit, so that stays.
    fn replace_earlier_meanwhile(&self, next: &mut Manifest) {
        if let Some(earlier) = self.running.map(|number| number - 1)
            && earlier > next.meanwhile_ended()
        {
            next.end_meanwhile(earlier);
        }
    }

    /// The drafts a start would take now, those written during a Save included, and the file they are in.
    pub fn next_drafts(&self) -> io::Result<Option<(String, serde_json::Value)>> {
        meanwhile::next_drafts(&self.dir, &self.manifest)
    }

    /// Takes what was written during a Save the last session did not finish as the drafts, if it is of the
    /// revision that is current now.
    fn adopt_meanwhile(&mut self, found: Option<meanwhile::Adopted>) -> Result<(), StoreError> {
        let Some(found) = found else {
            return Ok(());
        };
        let next = found.manifest;
        if let Some(value) = found.drafts {
            self.opening = Some(OpeningDrafts {
                number: next.meanwhile_ended(),
                name: next.drafts.expect("the file holding the drafts"),
                value,
            });
            return Ok(());
        }
        self.check_drafts(&next)?;
        // This file was there before, as the only copy of that work: a commit that fails leaves it.
        let adopted = next.drafts.clone();
        self.commit_with(next, false, adopted.as_deref())
    }

    /// The name and hash of the drafts `manifest` names, which must be readable.
    fn check_drafts(&self, manifest: &Manifest) -> Result<Option<(String, [u8; 32])>, StoreError> {
        let Some(drafts) = &manifest.drafts else {
            return Ok(None);
        };
        let bytes = fs::read(self.dir.join(drafts))?;
        crate::bounded_json::from_slice::<serde::de::IgnoredAny>(&bytes)
            .map_err(unreadable_drafts)?;
        Ok(Some((drafts.clone(), Sha256::digest(&bytes).into())))
    }

    /// Takes what was kept beside a destination by interrupted and failed publishes (ED-24).
    pub fn take_kept_originals(&mut self) -> Vec<KeptOriginal> {
        std::mem::take(&mut self.kept_originals)
    }

    pub fn create(
        store: &Store,
        name: Name<'_>,
        id: Option<String>,
        init: Init<'_>,
    ) -> Result<Self, StoreError> {
        let (ext, file_name) = match name {
            Name::Ext(ext) => (ext.to_string(), None),
            Name::File(file) | Name::Picture(file, _) => {
                (extension_of(file), Some(file.to_string()))
            }
        };
        if !manifest::is_ext(&ext) {
            return Err(StoreError::Invalid(format!(
                "unsupported document extension: {ext}"
            )));
        }
        let id = id.unwrap_or_else(fsio::random_uuid);
        if !manifest::is_store_id(&id) {
            return Err(StoreError::Invalid(format!(
                "invalid document directory id: {id}"
            )));
        }
        let mut base = Manifest::new(ext.clone(), file_name);
        if let Name::Picture(_, original) = name {
            base.set_picture(original);
        }
        let mut doc = Self::blank(store, id, base.clone());
        doc.first_copy = true;
        if (doc.id.starts_with("finished-")
            && (doc.dir.try_exists()? || store.root().join(format!(".{}", doc.id)).try_exists()?))
            || !fsio::list(&doc.dir)?.is_empty()
        {
            return Err(StoreError::Invalid(format!(
                "document directory {} already exists",
                doc.id
            )));
        }
        let created = (|| match init {
            Init::Destination(destination) | Init::Prepared(destination, _) => {
                let destination = &fsio::resolve_destination(destination)?;
                let look = witness::Seen::at_path(destination)?.ok_or_else(|| {
                    StoreError::Invalid("the destination has no readable content".into())
                })?;
                let mut initial = Manifest {
                    destination: Some(destination.to_string_lossy().into_owned()),
                    baseline: Some(look.fact().into()),
                    destination_text_identity: Some(manifest::mint_text_identity()),
                    ..base
                };
                if let Init::Prepared(_, kind) = init {
                    initial.mark_prepared_open(kind);
                }
                initial.note_approval(look.lasting());
                initial.require_proof();
                doc.commit_with(initial, true, None)
            }
            Init::Opened(destination, fact) => doc.commit_with(
                Manifest {
                    destination: Some(destination.to_string_lossy().into_owned()),
                    baseline: Some(fact),
                    destination_text_identity: Some(manifest::mint_text_identity()),
                    ..base
                },
                true,
                None,
            ),
            Init::Source {
                source,
                imported,
                open_only,
                destination,
            } => {
                let name = format!("r1.{ext}");
                let created = doc.create_revision_file(&name, source, imported)?;
                let current = Revision {
                    witness: created.witness.clone(),
                    text_identity: Some(manifest::mint_text_identity()),
                    open_only: open_only && !imported,
                    ..Revision::new(1, name, created.length)
                };
                doc.commit_with(
                    Manifest {
                        current: Some(current),
                        baseline: created.witness,
                        destination: destination.filter(|_| imported),
                        ..base
                    },
                    true,
                    None,
                )
            }
        })();
        if let Err(error) = created {
            let _ = fsio::remove(&doc.dir);
            return Err(error);
        }
        Ok(doc)
    }

    /// A new unsaved document of `bytes`, which Save As offers to write as `file`.
    pub fn generated(
        store: &Store,
        file: &str,
        id: Option<String>,
        bytes: &Path,
    ) -> Result<Self, StoreError> {
        let init = Init::Source {
            source: Source::Path(bytes),
            imported: false,
            open_only: false,
            destination: None,
        };
        let dir = store.root().join(DOCUMENTS_DIR);
        let made = Self::create(store, Name::File(file), id, init)?;
        if made.id.starts_with("finished-") {
            drill::point("generated-parent")?;
            fsio::where_able(fsio::sync_dir(&dir))?;
        }
        Ok(made)
    }

    /// Opens a directory after a crash or a clean close alike: the three recovery steps.
    pub fn open(store: &Store, id: &str) -> Result<Self, StoreError> {
        if !manifest::is_store_id(id) {
            return Err(StoreError::Invalid(format!(
                "invalid document directory id: {id}"
            )));
        }
        if store.stays_closed(id) {
            return Err(StoreError::Refused(
                "the working copy failed inspection and stays as it is".into(),
            ));
        }
        let dir = store.root.join(DOCUMENTS_DIR).join(id);
        let names = fsio::list(&dir)?;
        let manifest =
            manifest::decode_bytes(&fs::read(dir.join(MANIFEST_NAME))?).map_err(|reason| {
                StoreError::Invalid(format!("unreadable document manifest: {reason}"))
            })?;
        let damaged = manifest.current.as_ref().is_some_and(|current| {
            let size = names
                .contains(&current.file)
                .then(|| file_len(&dir.join(&current.file)).ok())
                .flatten();
            size.is_none_or(|size| size < current.length)
        });
        if damaged {
            // The unsaved work is in a revision file this computer cannot read: keep the directory as it is
            // for an open that finds the file, and refuse every change meanwhile.
            let mut doc = Self::blank(
                store,
                id.into(),
                Manifest {
                    current: None,
                    history: Vec::new(),
                    drafts: None,
                    ..manifest
                },
            );
            doc.damaged = true;
            return Ok(doc);
        }
        let mut doc = Self::blank(store, id.into(), manifest);
        doc.recover(&names)?;
        // The copy of a takeover that was under way shows the document without its drive.
        if doc.manifest.current.is_none() && doc.is_away() {
            doc.commit_finished_copy(false)?;
        }
        if signed::read(&doc.root, id)
            .is_some_and(|record| doc.manifest.has_ended_protection(&record))
        {
            signed::clear(&doc.root, id);
        }
        doc.resolve_linked_destination();
        // A draft of a version that did not check its repair has no record of the original to protect.
        if doc.protected.is_none()
            && doc.manifest.pages_missing()
            && let Some(destination) = &doc.manifest.destination
        {
            let protected =
                signed::capture_opened(Path::new(destination), doc.manifest.baseline.as_deref());
            // On disk before anyone sees the draft: the old app, started after a crash, goes by this record.
            if let Err(error) = signed::write(&doc.root, &doc.id, &protected) {
                stderr_line!(
                    "evb-viewer-next: document {id}: its protection is not recorded: {error}"
                );
            }
            doc.protected = Some(protected);
        }
        Ok(doc)
    }

    /// The predecessor keeps a destination as the user opened it; this app refuses to save through a link.
    /// When a folder on the way is one and the file behind it is the opened version, the document takes the
    /// real path. Otherwise the path stays, and Save asks for another place.
    fn resolve_linked_destination(&mut self) {
        let Some(destination) = self.manifest.destination.as_deref().map(Path::new) else {
            return;
        };
        if self.manifest.pending_publish.is_some()
            || self.is_away()
            || fsio::assert_no_symlink(destination).is_ok()
        {
            return;
        }
        let baseline = self.manifest.baseline.as_deref();
        let known = publication::Original::of_version(baseline).or_else(|| self.original());
        let resolved = fsio::resolve_destination(destination).ok().filter(|path| {
            let fact = || witness::file_witness(path, false).ok().flatten();
            path != destination
                && match (&known, fact()) {
                    // An equal time and size do not speak for bytes that are known.
                    (Some(known), Some(read)) => {
                        let same = known.compare(path).unwrap_or_else(|error| {
                            log::warn!("Cannot read a file behind a linked folder now: {error}");
                            false
                        });
                        same && fact().as_deref() == Some(&*read)
                    }
                    (None, read) => witness::same(read.as_deref(), baseline),
                    (Some(_), None) => false,
                }
        });
        // The next commit writes it.
        if let Some(path) = resolved.as_deref().and_then(Path::to_str) {
            self.manifest.rename_destination(path.to_owned());
        }
    }

    fn recover(&mut self, names: &[String]) -> Result<(), StoreError> {
        // A record that is refused leaves every file as it is.
        let found = meanwhile::adopted(&self.dir, names, &self.manifest)?;
        // 1. Cut an unfinished append. A redo revision can name the same file further than `current`.
        if let Some(current) = &self.manifest.current {
            let named = std::iter::once(current)
                .chain(
                    self.manifest
                        .history
                        .iter()
                        .filter_map(HistoryRevision::as_file),
                )
                .filter(|revision| revision.file == current.file)
                .map(|revision| revision.length)
                .max()
                .unwrap_or(current.length);
            let path = self.dir.join(&current.file);
            if file_len(&path)? > named {
                let _write = gate::write()?;
                let file = open_rw(&path)?;
                file.set_len(named)?;
                fsio::sync_file(&file)?;
            }
        }
        self.see_new_files();
        // 2. Delete what the manifest does not name, including drafts and temporary files of unfinished commits.
        // The copy of a takeover that was under way stays: it can be the only one.
        self.adopt_meanwhile(found)?;
        if self.opening.is_none() {
            self.retire_unused(names)?;
            self.drafts_seen = self.check_drafts(&self.manifest)?;
        }
        // 3. Settle a publish that was under way.
        self.resolve_pending().map(drop)
    }

    fn retire_unused(&mut self, names: &[String]) -> Result<(), StoreError> {
        let mut keep = self.manifest.named_files();
        keep.extend(self.manifest.taken_file());
        for name in names {
            if name != MANIFEST_NAME && !keep.contains(name) {
                fsio::remove(&self.dir.join(name))?;
            }
        }
        self.leases.retire(keep, Vec::new());
        Ok(())
    }

    /// Only after decoding, checking the pages and keeping any unread changes may the earlier
    /// drafts go. A publish or a destination check may have updated the manifest in the meantime.
    pub fn finish_recovery(&mut self) -> Result<(), StoreError> {
        let Some(opening) = self.opening.take() else {
            return Ok(());
        };
        let names = fsio::list(&self.dir)?;
        let mut next = self.manifest.clone();
        next.end_meanwhile(opening.number);
        next.drafts = self.write_drafts(DraftsAfter::Replace(opening.value))?;
        self.commit(next)?;
        self.retire_unused(&names)
    }

    /// The draft being opened first, then the previous one if a Save interrupted it.
    /// A partial recovery must keep both before the new draft replaces them.
    pub fn draft_files(&self) -> impl Iterator<Item = &str> {
        self.opening
            .iter()
            .map(|opening| opening.name.as_str())
            .chain(self.manifest.drafts.as_deref())
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub fn snapshot(&self) -> &Manifest {
        &self.manifest
    }

    #[cfg(test)]
    pub fn drafts(&self) -> Result<Option<Value>, StoreError> {
        Ok(self.recovery_drafts()?.map(std::borrow::Cow::into_owned))
    }

    /// Borrow the state already read from a combined record. An ordinary draft is read only here.
    pub fn recovery_drafts(&self) -> Result<Option<std::borrow::Cow<'_, Value>>, StoreError> {
        if let Some(opening) = &self.opening {
            return Ok(Some(std::borrow::Cow::Borrowed(&opening.value)));
        }
        let Some(name) = &self.manifest.drafts else {
            return Ok(None);
        };
        crate::bounded_json::from_slice(&fs::read(self.dir.join(name))?)
            .map(|value| Some(std::borrow::Cow::Owned(value)))
            .map_err(unreadable_drafts)
    }

    /// Whether the next start finds the unsaved work of this directory: the manifest, the working bytes
    /// and the drafts, all read back from the disk. Another program can restore or remove any of them.
    pub fn holds_unsaved_work(&self) -> bool {
        let manifest = &self.manifest;
        let recorded = fs::read(self.dir.join(MANIFEST_NAME))
            .ok()
            .and_then(|bytes| manifest::decode_bytes(&bytes).ok());
        self.admit().is_ok()
            && manifest.is_dirty()
            && !manifest.is_unedited_prepared_open()
            && recorded.is_some_and(|recorded| {
                manifest::encode_bytes(&recorded) == manifest::encode_bytes(manifest)
            })
            && match (&manifest.current, &manifest.destination) {
                (Some(current), _) => self.holds_revision(current).unwrap_or(false),
                // The drafts belong to one version of the person's own file, as the next start judges it.
                (None, Some(destination)) => {
                    let file = PathBuf::from(destination);
                    let answers = move || fs::symlink_metadata(file).is_ok();
                    let (file, baseline) = (PathBuf::from(destination), manifest.baseline.clone());
                    let original = self.original();
                    // Its drive can stop to answer at every step.
                    let is_same = move || {
                        let judged = |baseline: &String| {
                            fsio::retry_windows(|| {
                                publication::judge(&file, baseline, original.as_ref())
                            })
                        };
                        baseline.as_ref().is_some_and(|baseline| {
                            matches!(judged(baseline), Ok(publication::Destination::Same(_)))
                        }) && fsio::retry_windows(|| File::open(&file)).is_ok()
                    };
                    let path = Path::new(destination);
                    reach::within(path, reach::BRIEF, answers) == Some(true)
                        && reach::while_it_delivers(path, reach::BRIEF, is_same) == Some(true)
                }
                (None, None) => false,
            }
            && manifest.drafts.as_ref().is_none_or(|name| {
                self.drafts_seen.as_ref().is_some_and(|(seen, hash)| {
                    seen == name
                        && fs::read(self.dir.join(name))
                            .is_ok_and(|bytes| Sha256::digest(&bytes).as_slice() == hash)
                })
            })
    }

    /// What proves the working revision that a returning reader holds. Reading its file can take long, so the
    /// caller does that without this directory.
    pub(crate) fn lease_proof(&self, lease: &ReadLease) -> Option<RevisionProof> {
        let current = self.manifest.current.as_ref()?;
        (self.path(&current.file) == lease.path && current.length == lease.length)
            .then(|| self.proof_of(current))
    }

    fn holds_revision(&self, revision: &Revision) -> io::Result<bool> {
        self.proof_of(revision).holds()
    }

    fn proof_of(&self, revision: &Revision) -> RevisionProof {
        let noted = revision.witness.as_deref();
        RevisionProof {
            path: self.dir.join(&revision.file),
            length: revision.length,
            seen: self.files_seen.get(&revision.file).cloned(),
            content: noted
                .and_then(witness::content_fact)
                .or_else(|| revision.taken_content())
                .or_else(|| {
                    self.known_content()
                        .filter(|_| witness::same(noted, self.manifest.baseline.as_deref()))
                })
                .map(str::to_owned),
        }
    }

    /// Notes the revision files the manifest names now and did not name before. One it named before keeps
    /// its note: an undo back to a file that another program changed must not approve the change.
    fn see_new_files(&mut self) {
        let files: BTreeSet<String> = self
            .manifest
            .history
            .iter()
            .filter_map(HistoryRevision::as_file)
            .chain(&self.manifest.current)
            .map(|revision| revision.file.clone())
            .collect();
        self.files_seen.retain(|name, _| files.contains(name));
        for name in files {
            if !self.files_seen.contains_key(&name) {
                self.see_file(name);
            }
        }
    }

    /// Notes a revision file this process just wrote. Without a note only its content can prove it.
    fn see_file(&mut self, name: String) {
        match witness::approval(&self.dir.join(&name)) {
            Ok(Some(approval)) => self.files_seen.insert(name, approval),
            _ => self.files_seen.remove(&name),
        };
    }

    pub fn state(&self) -> State {
        let manifest = &self.manifest;
        State {
            id: self.id.clone(),
            byte_revision: self.byte_revision,
            current: manifest.current.clone(),
            history: manifest.history.clone(),
            destination: manifest.destination.clone(),
            baseline: manifest.baseline.clone(),
            text_identity: if self.damaged {
                None
            } else {
                manifest.current_text_identity()
            },
            dirty: self.damaged || self.opening.is_some() || manifest.is_dirty(),
            damaged: self.damaged,
            protected_original: self.protected.clone(),
        }
    }

    /// Refuses every call on a damaged or refusing directory.
    fn admit(&self) -> Result<(), StoreError> {
        if self.damaged {
            return Err(StoreError::Damaged(format!(
                "the unsaved changes of document {} are in a revision file that is missing or cut short",
                self.id
            )));
        }
        match &self.lost {
            Some(lost) => Err(StoreError::Uncertain(lost.reason.clone())),
            None => Ok(()),
        }
    }

    /// Reads the current revision.
    #[allow(
        dead_code,
        reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
    )]
    pub fn read(&self, offset: u64, length: u64) -> Result<Vec<u8>, StoreError> {
        let current = self.manifest.current.as_ref().ok_or_else(|| {
            StoreError::Invalid(
                "the document has no bytes of its own yet: read its destination".into(),
            )
        })?;
        let length = length.min(current.length.saturating_sub(offset));
        let mut file = File::open(self.dir.join(&current.file))?;
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; length as usize];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// S0: a lease on the current revision's bytes for a reader outside the store.
    pub fn lease_current(&self) -> Option<ReadLease> {
        let current = self.manifest.current.as_ref()?;
        Some(
            self.leases
                .acquire(&self.dir, &current.file, current.length),
        )
    }

    /// The store path the next revision's file will have, for a caller that prepares it itself.
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    pub fn next_revision_path(&self) -> PathBuf {
        self.path(&format!("r{}.{}", self.manifest.next, self.manifest.ext))
    }

    fn stale(&self, expected: Option<u64>) -> Option<Option<Revision>> {
        let current = self.manifest.current.clone();
        (current.as_ref().map(|current| current.id) != expected).then_some(current)
    }

    #[allow(
        dead_code,
        reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
    )]
    pub fn mutate(
        &mut self,
        expected: Option<u64>,
        mutation: Mutation<'_>,
    ) -> Result<MutationResult, StoreError> {
        self.mutate_with_assistant_removals(expected, mutation, None)
    }

    /// Applies `mutation` and records `removed_by_assistant` in the same manifest commit when `Some`.
    pub fn mutate_with_assistant_removals(
        &mut self,
        expected: Option<u64>,
        mutation: Mutation<'_>,
        removed_by_assistant: Option<u32>,
    ) -> Result<MutationResult, StoreError> {
        self.admit()?;
        self.apply_mutation(expected, mutation, removed_by_assistant)
    }

    /// The change of an edit and of a Save. All of its files are in the store.
    fn apply_mutation(
        &mut self,
        expected: Option<u64>,
        mutation: Mutation<'_>,
        removed_by_assistant: Option<u32>,
    ) -> Result<MutationResult, StoreError> {
        self.write_mutation(expected, mutation, removed_by_assistant)
            .map_err(|error| match error {
                StoreError::Io(error) => fsio::name_full_disk(&self.root, error).into(),
                error => error,
            })
    }

    fn write_mutation(
        &mut self,
        expected: Option<u64>,
        mutation: Mutation<'_>,
        removed_by_assistant: Option<u32>,
    ) -> Result<MutationResult, StoreError> {
        if let Some(current) = self.stale(expected) {
            return Ok(MutationResult::Stale { current });
        }
        let base = if matches!(mutation.change, Change::Append(_)) {
            match self.ensure_current(false)? {
                Some(base) => Some(base),
                None => return Ok(MutationResult::Conflict),
            }
        } else {
            self.manifest.current.clone()
        };
        // Drafts first: a failure leaves no revision file, and a pre-commit failure removes the
        // drafts file made by this attempt so retries do not accumulate orphans on a full disk.
        // A running Save gives all of it, or nothing.
        let has_all_unsaved_work = matches!(mutation.drafts, DraftsAfter::Replace(_));
        let prev_drafts_seen = self.drafts_seen.clone();
        let created_drafts =
            matches!(&mutation.drafts, DraftsAfter::Replace(value) if !value.is_null());
        let drafts = self.write_drafts(mutation.drafts)?;
        let own_drafts = created_drafts.then(|| drafts.clone()).flatten();
        let prepared = (|| -> Result<(Revision, Manifest), StoreError> {
            drill::point("s2-drafts-written")?;
            let manifest = self.manifest.clone();
            let id = manifest.next;
            let is_imported = matches!(mutation.change, Change::Rewrite { imported: true, .. });
            let parent_text_identity = manifest.current_text_identity();
            let text_identity = match parent_text_identity {
                Some(parent) if !is_imported && mutation.inherit_text_identity => parent,
                _ => manifest::mint_text_identity(),
            };
            let extended = base
                .clone()
                .filter(|_| self.longer_than_current().is_empty());
            let mut next_destination = manifest.destination.clone();
            let revision = match (mutation.change, extended) {
                (Change::Append(bytes), Some(extended)) => {
                    let path = self.dir.join(&extended.file);
                    let _write = gate::write()?;
                    let mut file = open_rw(&path)?;
                    file.seek(SeekFrom::Start(extended.length))?;
                    file.write_all(bytes)?;
                    drill::point("s2-appended")?;
                    fsio::sync_file(&file)?;
                    drop(file);
                    self.see_file(extended.file.clone());
                    Revision {
                        text_identity: Some(text_identity),
                        ocr_applied: extended.ocr_applied,
                        ..Revision::new(id, extended.file, extended.length + bytes.len() as u64)
                    }
                }
                (Change::Extend { ocr_applied }, Some(extended)) => {
                    let path = self.dir.join(&extended.file);
                    let file = open_rw(&path)?;
                    fsio::sync_file(&file)?;
                    self.see_file(extended.file.clone());
                    Revision {
                        text_identity: Some(text_identity),
                        ocr_applied: ocr_applied || extended.ocr_applied,
                        ..Revision::new(id, extended.file, file.metadata()?.len())
                    }
                }
                (Change::Extend { .. }, None) => {
                    return Err(StoreError::Invalid(format!(
                        "document {} cannot extend a file another revision extends",
                        self.id
                    )));
                }
                (change, _) => {
                    let name = format!("r{id}.{}", manifest.ext);
                    let (created, open_only) = match change {
                        Change::Rewrite {
                            source,
                            open_only,
                            destination,
                            ..
                        } => {
                            if is_imported && destination.is_some() {
                                next_destination = destination;
                            }
                            (
                                self.create_revision_file(&name, source, is_imported)?,
                                open_only,
                            )
                        }
                        Change::Append(bytes) => {
                            let base = base.expect("an append has a base revision");
                            let from = self.dir.join(&base.file);
                            let mut copy = |target: &mut File| {
                                copy_then_append(&from, base.length, bytes, target)
                            };
                            (
                                self.create_revision_file(&name, Source::Writer(&mut copy), false)?,
                                false,
                            )
                        }
                        Change::Extend { .. } => unreachable!("handled above"),
                    };
                    let can_mark_open_only = open_only
                        && !is_imported
                        && drafts.is_none()
                        && manifest.has_no_user_edits();
                    Revision {
                        witness: created.witness,
                        text_identity: Some(text_identity),
                        open_only: can_mark_open_only,
                        ..Revision::new(id, name, created.length)
                    }
                }
            };
            drill::point("s2-revision-written")?;
            let history = if revision.witness.is_none() {
                self.history_after(&manifest.history)
            } else {
                Vec::new()
            };
            let baseline = revision.witness.clone().or(manifest.baseline.clone());
            let mut next = Manifest {
                next: id + 1,
                current: Some(revision.clone()),
                history,
                destination: next_destination,
                baseline,
                drafts: drafts.clone(),
                ..manifest
            };
            if revision.witness.is_some() {
                next.forget_opened();
            }
            self.replace_meanwhile(&mut next);
            if has_all_unsaved_work {
                self.replace_earlier_meanwhile(&mut next);
            }
            if let Some(pages) = removed_by_assistant {
                next.note_removed_by_assistant(pages);
            }
            Ok((revision, next))
        })();
        let (revision, next) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if let Some(name) = own_drafts {
                    self.discard_copy(&name);
                }
                self.drafts_seen = prev_drafts_seen;
                return Err(error);
            }
        };
        if let Err(error) = self.commit_change(next) {
            if self.manifest.drafts != drafts {
                self.drafts_seen = prev_drafts_seen;
            }
            return Err(error);
        }
        Ok(MutationResult::Committed(revision))
    }

    /// Makes revision `revision_id` that history keeps current again, with `drafts` over it in the same
    /// commit: undo, or redo after an undo.
    pub fn restore(
        &mut self,
        expected: Option<u64>,
        revision_id: u64,
        drafts: DraftsAfter,
        removed_by_assistant: Option<u32>,
    ) -> Result<RestoreResult, StoreError> {
        self.admit()?;
        if let Some(current) = self.stale(expected) {
            return Ok(RestoreResult::Stale { current });
        }
        let manifest = self.manifest.clone();
        let current = manifest.current.clone();
        let Some(target) = manifest
            .history
            .iter()
            .find(|revision| revision.id() == revision_id)
            .cloned()
        else {
            return Ok(RestoreResult::Stale { current });
        };
        match &target {
            HistoryRevision::Destination { witness: kept, .. } => {
                let destination_holds =
                    manifest.destination.as_deref().is_some_and(|destination| {
                        witness::same(Some(kept), manifest.baseline.as_deref())
                            && witness::same(
                                publication::witness(Path::new(destination), false)
                                    .ok()
                                    .flatten()
                                    .as_deref(),
                                Some(kept),
                            )
                    });
                if !destination_holds {
                    return Ok(RestoreResult::Conflict);
                }
            }
            HistoryRevision::File(file) => {
                let size = file_len(&self.dir.join(&file.file)).ok();
                if size.is_none_or(|size| size < file.length) {
                    return Err(StoreError::Damaged(format!(
                        "revision {} of document {} is missing or cut short",
                        file.id, self.id
                    )));
                }
            }
        }
        let history = self.history_after(
            &manifest
                .history
                .iter()
                .filter(|revision| **revision != target)
                .cloned()
                .collect::<Vec<_>>(),
        );
        let restored = target.as_file().cloned();
        let destination_text_identity = match &target {
            HistoryRevision::Destination { text_identity, .. } => text_identity.clone(),
            HistoryRevision::File(_) => manifest.destination_text_identity.clone(),
        };
        let drafts = self.write_drafts(drafts)?;
        let mut next = Manifest {
            current: restored.clone(),
            destination_text_identity,
            history,
            drafts,
            ..manifest
        };
        self.replace_meanwhile(&mut next);
        if let Some(pages) = removed_by_assistant {
            next.note_removed_by_assistant(pages);
        }
        self.commit_change(next)?;
        Ok(RestoreResult::Committed(restored))
    }

    /// Keeps exactly the revisions `revision_ids` names in history, from now on and after every change.
    #[allow(
        dead_code,
        reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
    )]
    pub fn retain(&mut self, revision_ids: &[u64]) -> Result<(), StoreError> {
        self.admit()?;
        self.retained = revision_ids.iter().copied().collect();
        let history: Vec<_> = self
            .manifest
            .history
            .iter()
            .filter(|revision| {
                self.retained.contains(&revision.id()) || self.is_needed_to_verify(revision)
            })
            .cloned()
            .collect();
        if history.len() < self.manifest.history.len() {
            let next = Manifest {
                history,
                ..self.manifest.clone()
            };
            self.commit(next)?;
        }
        Ok(())
    }

    /// Stores unsaved state for revision `expected`; `None` deletes it. Nothing is copied.
    pub fn set_drafts(
        &mut self,
        expected: Option<u64>,
        drafts: Option<Value>,
        guard: DraftGuard,
    ) -> Result<DraftResult, StoreError> {
        self.admit()?;
        let captured_byte_revision = guard.byte_revision.unwrap_or(self.byte_revision);
        let captured_baseline = guard
            .baseline
            .unwrap_or_else(|| self.manifest.baseline.clone());
        let captured_foreign_staged = guard.foreign_staged.unwrap_or_else(|| {
            self.manifest
                .current
                .as_ref()
                .is_some_and(|current| current.foreign == Some(Foreign::Staged))
        });
        let manifest = &self.manifest;
        let current = manifest.current.clone();
        let stale = DraftResult::Stale {
            current: current.clone(),
        };
        if captured_foreign_staged
            || current
                .as_ref()
                .is_some_and(|current| current.foreign == Some(Foreign::Staged))
            || self.byte_revision != captured_byte_revision
        {
            return Ok(stale);
        }
        let current_id = current.as_ref().map(|current| current.id);
        if current_id == expected {
            if expected.is_none()
                && !witness::same(manifest.baseline.as_deref(), captured_baseline.as_deref())
            {
                return Ok(stale);
            }
        } else {
            let unchanged_copy = expected.is_none()
                && manifest.destination.is_some()
                && current.as_ref().is_some_and(|current| {
                    current.id == 1
                        && witness::same(current.witness.as_deref(), captured_baseline.as_deref())
                })
                && witness::same(manifest.baseline.as_deref(), captured_baseline.as_deref());
            if !unchanged_copy {
                return Ok(stale);
            }
        }
        let drafts = self.write_drafts(match drafts {
            Some(drafts) => DraftsAfter::Replace(drafts),
            None => DraftsAfter::Clear,
        })?;
        let mut next = Manifest {
            drafts,
            ..self.manifest.clone()
        };
        self.replace_meanwhile(&mut next);
        self.commit_with(next, false, None)?;
        Ok(DraftResult::Stored(self.manifest.current.clone()))
    }

    /// Gives the document bytes of its own, copying the destination in when it has none.
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    pub fn materialize(&mut self, as_it_is: bool) -> Result<Option<Revision>, StoreError> {
        self.admit()?;
        self.ensure_current(as_it_is)
    }

    /// Makes the current revision's file hold exactly its bytes, for a caller that appends in place and
    /// commits with `Change::Extend`. Revisions that name more of the file move to a copy of it.
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    pub fn own_current_file(&mut self) -> Result<Option<Revision>, StoreError> {
        self.admit()?;
        let Some(current) = self.manifest.current.clone() else {
            return Ok(None);
        };
        let longer = self.longer_than_current();
        if !longer.is_empty() {
            self.move_to_copy(longer)?;
        }
        let current = self.manifest.current.clone().unwrap_or(current);
        let path = self.dir.join(&current.file);
        if file_len(&path)? > current.length {
            let _write = gate::write()?;
            open_rw(&path)?.set_len(current.length)?;
            self.see_file(current.file.clone());
        }
        Ok(Some(current))
    }

    /// The destination holds the baseline's bytes under other metadata, `fact`. The revisions that hold
    /// those bytes keep naming them, and a baseline that names its content keeps that.
    pub fn rebaseline(&mut self, fact: String) -> Result<(), StoreError> {
        self.rebaseline_seen(fact, None)
    }

    /// As `rebaseline`, with the `witness::Seen::lasting` of the file whose bytes were compared.
    pub fn rebaseline_seen(
        &mut self,
        mut fact: String,
        lasting: Option<String>,
    ) -> Result<(), StoreError> {
        self.admit()?;
        if witness::content_fact(&fact).is_none()
            && let Some(content) = self
                .manifest
                .baseline
                .as_deref()
                .and_then(witness::content_fact)
        {
            fact = format!("{fact} {content}");
        }
        let mut next = self.manifest.clone();
        let before = next.baseline.replace(fact.clone());
        let held = |witness: &Option<String>| witness::same(witness.as_deref(), before.as_deref());
        for revision in next.current.iter_mut().chain(
            next.history
                .iter_mut()
                .filter_map(HistoryRevision::as_file_mut),
        ) {
            if held(&revision.witness) {
                revision.witness = Some(fact.clone());
            }
        }
        for revision in &mut next.history {
            if let HistoryRevision::Destination { witness, .. } = revision
                && witness::same(Some(witness), before.as_deref())
            {
                *witness = fact.clone();
            }
        }
        next.note_approval(lasting);
        self.commit(next)
    }

    /// Records what a start after a crash needs to judge the destination without a copy of it.
    pub fn describe_opened(
        &mut self,
        content: &str,
        pages: Option<&str>,
        marks: Option<&str>,
    ) -> Result<(), StoreError> {
        self.admit()?;
        let mut next = self.manifest.clone();
        next.describe_opened(content, pages, marks);
        self.commit(next)
    }

    /// Records how many pages the Assistant took out of the unsaved work, until a Save publishes it.
    pub fn note_removed_by_assistant(&mut self, pages: u32) -> Result<(), StoreError> {
        if self.manifest.removed_by_assistant() == pages {
            return Ok(());
        }
        self.admit()?;
        let mut next = self.manifest.clone();
        next.note_removed_by_assistant(pages);
        self.commit(next)
    }

    /// What each kept revision takes on the disk, by id. Revisions in one file share its bytes: the
    /// shortest takes its length, each longer one what it adds.
    pub fn revision_bytes(&self) -> BTreeMap<u64, u64> {
        let manifest = &self.manifest;
        let mut files: Vec<&Revision> = manifest
            .current
            .iter()
            .chain(manifest.history.iter().filter_map(HistoryRevision::as_file))
            .collect();
        files.sort_by_key(|revision| (&revision.file, revision.length));
        let mut previous: Option<&Revision> = None;
        files
            .into_iter()
            .map(|revision| {
                let shared = previous
                    .replace(revision)
                    .filter(|other| other.file == revision.file)
                    .map_or(0, |other| other.length);
                (revision.id, revision.length - shared)
            })
            .collect()
    }

    /// The store's own copy of the bytes the baseline names, if it keeps one: the version the
    /// destination had when it was opened or last saved.
    pub fn baseline_copy(&self) -> Option<ReadLease> {
        let manifest = &self.manifest;
        let copy = manifest
            .current
            .iter()
            .chain(manifest.history.iter().filter_map(HistoryRevision::as_file))
            .find(|revision| {
                witness::same(revision.witness.as_deref(), manifest.baseline.as_deref())
            })?;
        Some(self.leases.acquire(&self.dir, &copy.file, copy.length))
    }

    /// The store's copy of the bytes an interrupted Save may have left at the destination. Its record stays
    /// until the next Save or a Discard settles it.
    pub fn unsettled_copy(&self) -> Option<ReadLease> {
        let manifest = &self.manifest;
        let pending = manifest.pending_publish.as_ref()?;
        let staged = pending.witness.as_deref()?;
        if !self.is_destination(Path::new(&pending.destination)) {
            return None;
        }
        let copy = manifest
            .current
            .iter()
            .chain(manifest.history.iter().filter_map(HistoryRevision::as_file))
            .find(|revision| witness::same(revision.witness.as_deref(), Some(staged)))?;
        Some(self.leases.acquire(&self.dir, &copy.file, copy.length))
    }

    /// What is known of the bytes the destination held when it was opened or last saved.
    fn original(&self) -> Option<publication::Original> {
        use publication::Original;
        // First, as a copy made after the opening can hold a later change.
        if let Some(content) = self.known_content() {
            return Some(Original::Content(content.into()));
        }
        self.baseline_copy().map(Original::Copy)
    }

    /// How long to wait before the current unapproved baseline can become lasting, or `None` if it is
    /// already approved or this volume cannot prove it lasting.
    pub fn baseline_approval_wait(&self) -> Option<std::time::Duration> {
        if self.manifest.baseline_approval().is_some()
            || self.manifest.pending_publish.is_some()
            || self.is_away()
            || self.original().is_none()
        {
            return None;
        }
        let path = Path::new(self.manifest.destination.as_deref()?);
        witness::Seen::wait_until_lasting(path).ok().flatten()
    }

    /// Captures the inputs to verify the current unapproved baseline outside the directory lock.
    pub fn baseline_approval_check(&self) -> Option<BaselineApproval> {
        if self.manifest.baseline_approval().is_some()
            || self.manifest.pending_publish.is_some()
            || self.is_away()
        {
            return None;
        }
        let path = PathBuf::from(self.manifest.destination.as_deref()?);
        let baseline = self.manifest.baseline.clone()?;
        let original = self.original()?;
        Some(BaselineApproval {
            path,
            baseline,
            original,
        })
    }

    /// Records a lasting approval verified for `destination` and `baseline`, unless the document
    /// moved on meanwhile.
    pub fn note_baseline_approval(
        &mut self,
        destination: &Path,
        baseline: &str,
        approval: String,
    ) -> Result<bool, StoreError> {
        self.admit()?;
        if self.manifest.pending_publish.is_some()
            || !self.is_destination(destination)
            || self.manifest.baseline.as_deref() != Some(baseline)
            || !witness::same(witness::approved_fact(&approval), Some(baseline))
        {
            return Ok(false);
        }
        if self.manifest.baseline_approval() == Some(approval.as_str()) {
            return Ok(true);
        }
        let mut next = self.manifest.clone();
        next.note_approval(Some(approval));
        self.commit(next)?;
        Ok(true)
    }

    /// Verifies and records the lasting baseline approval synchronously.
    #[cfg(test)]
    pub fn approve_baseline(&mut self) -> Result<bool, StoreError> {
        let Some(check) = self.baseline_approval_check() else {
            return Ok(false);
        };
        let Some((destination, baseline, approval)) = check.verify()? else {
            return Ok(false);
        };
        self.note_baseline_approval(&destination, &baseline, approval)
    }

    /// The `content-v2` fact of the baseline's bytes, where it was noted.
    fn known_content(&self) -> Option<&str> {
        let baseline = self.manifest.baseline.as_deref();
        baseline
            .and_then(witness::content_fact)
            .or_else(|| self.manifest.opened_content())
    }

    /// What the destination holds now, after a time in which this directory was closed.
    #[cfg(test)]
    pub fn judge_destination(&self) -> io::Result<publication::Destination> {
        let manifest = &self.manifest;
        let (Some(path), Some(baseline)) = (&manifest.destination, &manifest.baseline) else {
            return Ok(publication::Destination::Missing);
        };
        publication::judge(Path::new(path), baseline, self.original().as_ref())
    }

    /// As `judge_destination`, to show the document after a crash. Where the system tells that nothing has
    /// changed the file since it became the baseline, that settles it without a read; otherwise the file is
    /// read once, and its `witness::Seen::lasting` comes along for `rebaseline_seen`. Neither is enough to
    /// replace the file: a Save compares the bytes itself.
    pub fn judge_destination_to_show(
        &self,
    ) -> io::Result<(publication::Destination, Option<String>, bool)> {
        let manifest = &self.manifest;
        let (Some(path), Some(baseline)) = (&manifest.destination, &manifest.baseline) else {
            return Ok((publication::Destination::Missing, None, false));
        };
        if self.is_away() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let path = Path::new(path);
        if let Some(noted) = manifest.baseline_approval()
            && let Some(found) = witness::approval(path)?
            && witness::proves_unchanged(&found, noted)
            && let Some(fact) = witness::approved_fact(&found)
        {
            return Ok((publication::Destination::Same(fact.into()), None, false));
        }
        publication::judge_to_show(path, baseline, self.original().as_ref())
    }

    /// Whether the drive of the document's file does not answer.
    pub fn is_away(&self) -> bool {
        let destination = self.manifest.destination.as_deref();
        destination.is_some_and(|path| reach::is_known_silent(Path::new(path)))
    }

    pub(crate) fn is_destination(&self, path: &Path) -> bool {
        self.manifest
            .destination
            .as_deref()
            .is_some_and(|own| lease::lookup_key(Path::new(own)) == lease::lookup_key(path))
    }

    /// Completes the version a Save As may replace with its content, unless `target` is the document's own
    /// file, whose bytes it knows whenever they changed. Reads the whole file.
    pub fn approve(
        &self,
        target: &Path,
        expected: publication::Expected,
    ) -> io::Result<publication::Expected> {
        if self.is_destination(target) {
            use publication::Expected;
            let Some(version) = expected.version() else {
                return Ok(expected);
            };
            let fact = witness::approved_fact(version).unwrap_or(version);
            let stamp = self
                .manifest
                .baseline_approval()
                .filter(|_| witness::same(Some(fact), self.manifest.baseline.as_deref()));
            if self.original().is_some() {
                return Ok(match stamp {
                    Some(stamp) => Expected::Stamped(fact.into(), stamp.into()),
                    None => Expected::Version(fact.into()),
                });
            }
            if let Some(stamp) = stamp {
                let approved = publication::with_content(target, Expected::Version(stamp.into()))?;
                if matches!(approved, Expected::Stamped(..)) {
                    return Ok(approved);
                }
            }
        }
        publication::with_content(target, expected)
    }

    /// Gives the document a private copy of its destination where the disk can share the bytes.
    /// Fails where it cannot, and when the destination no longer holds the baseline.
    pub fn clone_destination(
        &mut self,
        verify: impl FnOnce(&Path) -> bool,
    ) -> Result<(), StoreError> {
        self.admit()?;
        if self.manifest.current.is_some() || self.commit_finished_copy(false)?.is_some() {
            return Ok(());
        }
        let name = format!("r1.{}", self.manifest.ext);
        let created = self
            .create_from_destination(&name, false, true)?
            .ok_or_else(|| StoreError::Invalid("the destination changed".into()))?;
        if !verify(&self.dir.join(&name)) {
            self.discard_copy(&name);
            return Err(StoreError::Invalid("the destination changed".into()));
        }
        self.commit_first(name, created).map(drop)
    }

    /// As `clone_destination`, with a copy of the baseline's bytes the caller made at `copy_path`.
    pub fn adopt_copy(&mut self, copy: &Path) -> Result<(), StoreError> {
        self.admit()?;
        if self.manifest.current.is_some() || self.commit_finished_copy(false)?.is_some() {
            return Ok(());
        }
        let name = format!("r1.{}", self.manifest.ext);
        let created = Created {
            witness: self.manifest.baseline.clone(),
            ..self.create_revision_file(&name, Source::Move(copy), false)?
        };
        self.commit_first(name, created).map(drop)
    }

    /// Only a newly opened document can try once without an opening hash.
    pub fn take_first_copy(&mut self) -> bool {
        std::mem::take(&mut self.first_copy)
    }

    /// A name in the directory for a copy still being written, one that recovery removes.
    pub fn copy_path(&self) -> PathBuf {
        self.path(&format!(
            "r1.{}.{}.tmp",
            self.manifest.ext,
            fsio::random_uuid()
        ))
    }

    /// Protects the signed original at `path`: from now on a plain Save needs Save As, and Save As refuses it.
    #[allow(
        dead_code,
        reason = "store API for the callers after M14 (page operations, in-place OCR, signed originals)"
    )]
    pub fn protect_signed_original(&mut self, path: &Path) -> Result<(), StoreError> {
        self.admit()?;
        let protected = signed::capture_opened(path, self.manifest.baseline.as_deref());
        // On a volume without file ids it can equal a record that ended.
        if self.manifest.has_ended_protection(&protected) {
            let mut next = self.manifest.clone();
            next.forget_ended_protection();
            self.commit(next)?;
        }
        signed::write(&self.root, &self.id, &protected)?;
        self.protected = Some(protected);
        Ok(())
    }

    /// Protects the damaged file at `path` like a signed original: the working copy may lack pages it
    /// still holds. Lasts until a Save As.
    pub fn protect_incomplete_original(&mut self, path: &Path) -> Result<(), StoreError> {
        self.protect_signed_original(path)?;
        if self.manifest.pages_missing() {
            return Ok(());
        }
        let mut next = self.manifest.clone();
        next.mark_pages_missing();
        self.commit(next)
    }

    /// Whether a commit ended and nobody can tell how; see `commit_with`.
    pub fn uncertain(&self) -> bool {
        self.lost.is_some()
    }

    /// Whether the directory can go now that its last view closed: the reader `discarded` its unsaved work, or
    /// it holds nothing unsettled. After a lost commit the disk decides, read again: while it shows neither
    /// version the directory stays, and so does one that got the change. The next start then offers it. The
    /// question about unsaved work did not speak of that change, so its answer discards only a commit that
    /// left the bytes alone.
    pub fn may_go(&mut self, discarded: bool) -> bool {
        let mut discarded = discarded;
        let mut holds = &self.manifest;
        if let Some(lost) = &self.lost {
            let shown = fs::read(self.dir.join(MANIFEST_NAME))
                .ok()
                .and_then(|bytes| manifest::decode_bytes(&bytes).ok());
            if shown.as_ref() == Some(&lost.next) {
                discarded &= lost.next.current == self.manifest.current;
                holds = &lost.next;
            } else if shown.as_ref() != Some(&self.manifest) {
                return false;
            }
        }
        // An open's own decrypted or repaired copy the reader did not edit keeps nothing (M18).
        let goes = discarded || !holds.needs_publication() || holds.is_unedited_prepared_open();
        if goes {
            self.manifest = holds.clone();
            self.lost = None;
        }
        goes
    }

    /// Removes the directory and its signed-original record: the reader discarded its unsaved work, or
    /// its last view closed with nothing unsaved (`clearAllWorkingCopies` for one document).
    /// A publish that cannot be settled keeps the directory, the only record of where its files are.
    /// It notes there that the work was given up, so no later start offers it (`Manifest::is_discarded`).
    /// Answers the versions settling kept beside their files.
    pub fn remove(mut self) -> Result<Vec<KeptOriginal>, StoreError> {
        self.resolve_pending()?;
        if !self.manifest.is_settled() && !self.manifest.is_discarded() {
            let mut next = self.manifest.discarding();
            self.replace_meanwhile(&mut next);
            self.commit(next)?;
        }
        self.remove_recorded(|root, id| next::let_go(root, DOCUMENTS_DIR, id))
    }

    /// The reader discarded the work while the last Save is not settled. Until a `remove` settles that, the
    /// directory stays, and no start offers its work again.
    pub fn discard(mut self) -> Result<Self, StoreError> {
        self.admit()?;
        let mut next = self.manifest.discarding();
        self.replace_meanwhile(&mut next);
        self.commit(next)?;
        Ok(self)
    }

    /// `remove` at a start, for a directory whose settled save left nothing unsaved. No user closed it.
    pub fn clean_up(self) -> Result<Vec<KeptOriginal>, StoreError> {
        self.remove_recorded(next::clean_up)
    }

    fn remove_recorded(
        mut self,
        record: impl FnOnce(&Path, &str),
    ) -> Result<Vec<KeptOriginal>, StoreError> {
        self.resolve_pending()?;
        if !self.manifest.is_settled() {
            return Err(StoreError::Io(io::Error::other(
                "an interrupted save is not settled yet",
            )));
        }
        record(&self.root, &self.id);
        fsio::remove(&self.dir)?;
        signed::clear(&self.root, &self.id);
        Ok(self.take_kept_originals())
    }

    /// `clean_up` for a directory no view holds, without settling or checking it first.
    /// A refused directory stays, however little its manifest says it holds, and so does one with work
    /// whose manifest is not there, or whose manifest cannot be read or is not settled.
    pub fn remove_leftover(store: &Store, id: &str) -> Result<(), StoreError> {
        if store.leaves_alone(id) {
            return Ok(());
        }
        let dir = store.root().join(DOCUMENTS_DIR).join(id);
        // A file with the name of a document is not the app's.
        if !fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
            return Ok(());
        }
        // Without a manifest nothing says that its work is in its file.
        if inspection::is_unproved(&dir) {
            return Ok(());
        }
        if manifest::is_in(&dir).unwrap_or(true) {
            let manifest = dir.join(MANIFEST_NAME);
            if !manifest.symlink_metadata().is_ok_and(|meta| meta.is_file())
                || !meanwhile::read_manifest(&dir).is_ok_and(|manifest| manifest.is_settled())
            {
                return Ok(());
            }
            next::clean_up(store.root(), id);
        }
        fsio::remove(&dir)?;
        signed::clear(store.root(), id);
        Ok(())
    }

    /// Save, or Save As to `save_as`.
    pub fn save(&mut self, options: SaveOptions<'_>) -> Result<SaveResult, StoreError> {
        self.admit()?;
        let SaveOptions {
            expected,
            byte_revision,
            commit,
            save_as,
            save_as_expected,
        } = options;
        // S0: refusals that need no effect come first, so a refused Save leaves the edits where they were.
        let mut creates = false;
        let asked = save_as.and_then(Path::file_name);
        let resolved_target = match save_as {
            Some(target) => {
                Self::check_save_as_target(&self.manifest.ext, target)?;
                let made_up;
                let target = match save_as_expected {
                    publication::Expected::Fresh(_) => {
                        made_up = lease::new_name(target)?;
                        &made_up
                    }
                    _ => target,
                };
                self.check_reserved_target(target)?;
                creates = self.names_unproved_original(target);
                Some(fsio::resolve_destination(target)?)
            }
            None if self.protected.is_some() => return Ok(SaveResult::NeedsSaveAs),
            None => None,
        };
        let save_as = resolved_target.as_deref();
        let seen = &self.manifest.current;
        let base = if expected.is_none()
            && byte_revision == Some(self.byte_revision)
            && seen
                .as_ref()
                .is_some_and(|seen| seen.id == 1 && seen.foreign.is_none())
        {
            Some(1)
        } else {
            expected
        };
        if let Some(commit) = commit {
            match self.apply_mutation(base, commit, None)? {
                MutationResult::Committed(_) => {}
                MutationResult::Stale { current } => return Ok(SaveResult::Stale { current }),
                MutationResult::Conflict => {
                    return Ok(SaveResult::Conflict {
                        kept_original: None,
                        acknowledgment_error: None,
                        pending_publish: None,
                    });
                }
            }
        } else if let Some(current) = self.stale(base) {
            return Ok(SaveResult::Stale { current });
        }
        drill::point("s2a-committed")?;
        // A pending publish for another destination comes from a Save As whose adoption failed: settle it
        // later without switching this document's destination or baseline.
        if let Some(pre) = self.manifest.pending_publish.clone()
            && Some(&pre.destination) != self.manifest.destination.as_ref()
        {
            let manifest = self.manifest.clone();
            let clear_staged = manifest.current.as_ref().is_some_and(|current| {
                pre.witness.is_some()
                    && witness::same(current.witness.as_deref(), pre.witness.as_deref())
                    && !witness::same(pre.witness.as_deref(), manifest.baseline.as_deref())
            });
            let mut unsettled = manifest.unsettled.clone().unwrap_or_default();
            unsettled.push(pre);
            let current = manifest.current.clone().map(|current| {
                if clear_staged {
                    Revision {
                        witness: None,
                        ..current
                    }
                } else {
                    current
                }
            });
            self.commit(Manifest {
                current,
                pending_publish: None,
                unsettled: Some(unsettled),
                ..manifest
            })?;
        }
        if let Some(error) = self.resolve_pending()?
            && save_as.is_none()
            && let Some(pending) = self.manifest.pending_publish.clone()
        {
            return Err(StoreError::publication(error.into(), None, Some(pending)));
        }
        let saved = self.manifest.destination.clone();
        let baseline = self.manifest.baseline.clone();
        let destination = save_as
            .map(|target| target.to_string_lossy().into_owned())
            .or(saved);
        let Some(destination) = destination else {
            return Ok(SaveResult::NeedsSaveAs);
        };
        if save_as.is_none() && baseline.is_none() {
            return Ok(SaveResult::NeedsSaveAs);
        }
        if save_as.is_none() && self.manifest.current.is_none() {
            return Ok(saved_result(None, None));
        }
        let Some(current) = self.ensure_current(save_as.is_some())? else {
            return Ok(SaveResult::Conflict {
                kept_original: None,
                acknowledgment_error: None,
                pending_publish: None,
            });
        };
        if save_as.is_none() && witness::same(current.witness.as_deref(), baseline.as_deref()) {
            // An earlier Save published these bytes.
            let sha256 =
                witness::sha256_of_path(&self.dir.join(&current.file), current.length).ok();
            return Ok(saved_result(Some(current), sha256));
        }
        let mut destination = PathBuf::from(destination);
        let expected = if creates {
            publication::Expected::New
        } else if let (publication::Expected::Fresh(_), Some(name)) = (&save_as_expected, asked) {
            creates = true;
            let lock;
            (destination, lock) = lease::fresh(&destination.with_file_name(name))?;
            publication::Expected::Fresh(lock)
        } else if save_as.is_some() {
            save_as_expected
        } else {
            baseline.map_or(publication::Expected::Any, publication::Expected::Version)
        };
        // Before the destination is copied: the copy could already hold another program's bytes.
        let expected = self.approve(&destination, expected)?;
        let original = self
            .is_destination(&destination)
            .then(|| self.original())
            .flatten();
        self.keep_destination_revision()?;
        let created = destination.clone();
        let result =
            self.publish_revision(current, destination, expected, original, save_as.is_some());
        if save_as.is_some() && matches!(result, Ok(SaveResult::Saved { .. })) {
            signed::clear(&self.root, &self.id);
            self.protected = None;
        }
        if creates
            && matches!(
                result,
                Ok(SaveResult::Conflict {
                    acknowledgment_error: None,
                    ..
                })
            )
        {
            return Err(match fsio::entry(&created) {
                Err(error) if fsio::is_missing(&error) => StoreError::ReservedTarget(
                    "the volume cannot create a file without replacing one".into(),
                ),
                _ => StoreError::NameTaken,
            });
        }
        result
    }

    /// Whether `target` is the name in a protection record that nothing proves to be an original's. The old
    /// app writes such a record also for a new document, by the name it suggests. A copy of a signed PDF that
    /// it moved between windows can look the same while the drive of the original is away. So this document
    /// may take the name, but never replace a file there.
    fn names_unproved_original(&self, target: &Path) -> bool {
        self.manifest.destination.is_none()
            && self.manifest.baseline.is_none()
            && !self.manifest.pages_missing()
            && self.protected.as_ref().is_some_and(|protected| {
                protected.found_no_file() && signed::is_same(target, protected)
            })
    }

    /// A Save As name must represent the document's format and round-trip through the manifest.
    pub(crate) fn check_save_as_target(source_ext: &str, target: &Path) -> Result<(), StoreError> {
        if target.to_str().is_none() {
            return Err(StoreError::Invalid(
                "Choose a file name that uses valid Unicode".into(),
            ));
        }
        let extension = target
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .trim_end();
        let pdf = extension.eq_ignore_ascii_case("pdf");
        let djvu = extension.eq_ignore_ascii_case("djvu") || extension.eq_ignore_ascii_case("djv");
        if !(target.is_absolute() && (pdf || djvu)) {
            return Err(StoreError::ReservedTarget(format!(
                "Save As needs an absolute PDF or DjVu path: {}",
                target.display()
            )));
        }
        let source_djvu =
            source_ext.eq_ignore_ascii_case("djvu") || source_ext.eq_ignore_ascii_case("djv");
        if source_djvu != djvu {
            return Err(StoreError::Invalid(if source_djvu {
                "Choose a .djvu or .djv extension for this DjVu document".into()
            } else {
                "Choose a .pdf extension for this PDF document".into()
            }));
        }
        Ok(())
    }

    /// `isAllowedOriginalSavePath` and the signed-original policy of `documentSave.service.ts`.
    fn check_reserved_target(&self, target: &Path) -> Result<(), StoreError> {
        let resolved_root = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let resolved_target = target
            .parent()
            .and_then(|parent| std::fs::canonicalize(parent).ok())
            .unwrap_or_else(|| target.to_path_buf());
        if resolved_target.to_str().is_none() {
            return Err(StoreError::Invalid(
                "Choose a folder with a valid Unicode path".into(),
            ));
        }
        if resolved_target.starts_with(&resolved_root) {
            return Err(StoreError::ReservedTarget(
                "cannot save into the application's own store".into(),
            ));
        }
        if self.names_unproved_original(target) {
            return match fsio::entry(target) {
                Ok(_) => Err(StoreError::NameTaken),
                Err(error) if fsio::is_missing(&error) => Ok(()),
                Err(error) => Err(error.into()),
            };
        }
        if let Some(image) = self.manifest.picture() {
            match image.check(target, witness::path_fact(target)?.as_deref()) {
                Some(false) => {}
                Some(true) => return Err(StoreError::NameTaken),
                None => return Err(StoreError::Refused(
                    "Cannot check the original picture. Reconnect its drive or choose a new name."
                        .into(),
                )),
            }
        }
        if let Some(protected) = &self.protected
            && signed::is_same(target, protected)
        {
            return Err(if self.manifest.pages_missing() {
                StoreError::IncompleteOriginal
            } else {
                StoreError::SignedOriginal
            });
        }
        Ok(())
    }

    /// S3 to S5: publishes `current` to `destination`, checked against `expected`, and
    /// acknowledges the result. The pending publish records the staging file, then the staged witness.
    fn publish_revision(
        &mut self,
        current: Revision,
        destination: PathBuf,
        expected: publication::Expected,
        original: Option<publication::Original>,
        save_as: bool,
    ) -> Result<SaveResult, StoreError> {
        struct Progress {
            own: Option<PendingPublish>,
            attempted: Option<PendingPublish>,
            staged: bool,
        }
        let progress = RefCell::new(Progress {
            own: None,
            attempted: None,
            staged: false,
        });
        let source_path = self.dir.join(&current.file);
        let destination_text = destination.to_string_lossy().into_owned();
        let mut kept_originals = Vec::new();
        let published = {
            let this = RefCell::new(&mut *self);
            let record = |next: PendingPublish, revision: Revision| -> Result<(), StoreError> {
                let mut this = this.borrow_mut();
                let mut progress = progress.borrow_mut();
                let manifest = this.manifest.clone();
                let earlier = (manifest.pending_publish != progress.own)
                    .then(|| manifest.pending_publish.clone())
                    .flatten();
                progress.attempted = Some(next.clone());
                let mut unsettled = manifest.unsettled.clone();
                if let Some(earlier) = earlier {
                    unsettled.get_or_insert_with(Vec::new).push(PendingPublish {
                        baseline: earlier.baseline.or(manifest.baseline.clone()),
                        ..earlier
                    });
                }
                this.commit(Manifest {
                    current: Some(revision),
                    pending_publish: Some(next.clone()),
                    unsettled,
                    ..manifest
                })?;
                progress.own = Some(next);
                Ok(())
            };
            publication::publish(
                &destination,
                publication::Source {
                    path: &source_path,
                    length: current.length,
                },
                &expected,
                original.as_ref(),
                publication::Journal {
                    reserve: &mut |temp| {
                        record(
                            PendingPublish {
                                destination: destination_text.clone(),
                                temp: Some(temp.to_string_lossy().into_owned()),
                                baseline: expected.version().map(str::to_owned),
                                ..PendingPublish::default()
                            },
                            current.clone(),
                        )
                    },
                    stage: &mut |staged| {
                        let own = progress.borrow().own.clone().unwrap_or_default();
                        record(
                            PendingPublish {
                                destination: destination_text.clone(),
                                witness: Some(staged.into()),
                                ..own
                            },
                            Revision {
                                witness: Some(staged.into()),
                                ..current.clone()
                            },
                        )?;
                        progress.borrow_mut().staged = true;
                        Ok(())
                    },
                    owe: &mut |kept, from, cause, is_owed| {
                        let mut this = this.borrow_mut();
                        let owed =
                            PendingPublish::owed(destination_text.clone(), kept, cause, from);
                        let mut next = this.manifest.clone();
                        if is_owed {
                            next.owe(vec![owed]);
                        } else {
                            next.pay(&owed);
                        }
                        this.commit(next).map_err(io::Error::other)
                    },
                },
                &mut kept_originals,
            )
        };
        self.kept_originals.extend(kept_originals);
        let mut owed = Vec::new();
        for kept in &self.kept_originals {
            if kept.is_owed() {
                owed.push(PendingPublish::owed(
                    destination_text.clone(),
                    &kept.kept,
                    kept.cause,
                    None,
                ));
            }
        }
        if let Ok(
            publication::Outcome::Published { kept_original, .. }
            | publication::Outcome::Conflict { kept_original },
        ) = &published
        {
            // The file is saved, so these wait for the record that says so.
            if let Some(kept) = kept_original.as_ref().filter(|it| it.is_owed()) {
                owed.push(PendingPublish::owed(
                    destination_text.clone(),
                    &kept.kept,
                    kept.cause,
                    None,
                ));
            }
        } else if !owed.is_empty() {
            let mut next = self.manifest.clone();
            next.owe(std::mem::take(&mut owed));
            if next != self.manifest {
                // The reader hears of the Save itself, not of this.
                if let Err(error) = self.commit(next) {
                    log::warn!("a kept version is written down nowhere: {error}");
                }
            }
        }
        let Progress {
            own,
            attempted,
            staged,
        } = progress.into_inner();
        // The staging name is hidden, and only this record can find what is left there.
        let left_staged = own.clone().filter(|own| {
            own.temp.as_deref().is_some_and(|temp| {
                !fs::symlink_metadata(temp).is_err_and(|error| fsio::is_missing(&error))
            })
        });
        let published = match published {
            Ok(published) => published,
            Err(error) => {
                if !staged {
                    // A publish that failed before staging its bytes left the destination as it was.
                    if left_staged.is_none()
                        && own.as_ref().is_some_and(|own| own.witness.is_none())
                        && self.manifest.pending_publish == own
                    {
                        let next = Manifest {
                            pending_publish: None,
                            ..self.manifest.clone()
                        };
                        let _ = self.commit(next);
                    }
                    let surviving = self.manifest.pending_publish.clone();
                    let pending_publish = surviving.filter(|surviving| {
                        Some(surviving) == own.as_ref() || Some(surviving) == attempted.as_ref()
                    });
                    return Err(StoreError::publication(error, Some(false), pending_publish));
                }
                let pending = self.manifest.pending_publish.clone().or(own);
                return Err(StoreError::publication(error, None, pending));
            }
        };
        // Another program can write the new file until the Save is written down as done.
        let mut acknowledged = Ok(());
        let (published, kept_original) = match published {
            publication::Outcome::Published {
                mut installed,
                sha256,
                kept_original,
                lost_rights,
            } => {
                acknowledged = drill::point("s5-before-acknowledge");
                match installed.witness() {
                    Some(witness) => (
                        Some((witness, sha256, lost_rights, installed.verified)),
                        kept_original,
                    ),
                    None => (None, kept_original),
                }
            }
            publication::Outcome::Conflict { kept_original } => (None, kept_original),
        };
        match published {
            None => {
                // The staged witness named a file the destination did not end up holding.
                if staged {
                    let mut next = Manifest {
                        current: Some(current),
                        pending_publish: left_staged.clone(),
                        ..self.manifest.clone()
                    };
                    next.owe(owed);
                    if let Err(error) = self.commit(next) {
                        return Ok(SaveResult::Conflict {
                            kept_original,
                            acknowledgment_error: Some(error.to_string()),
                            pending_publish: self.manifest.pending_publish.clone(),
                        });
                    }
                }
                Ok(SaveResult::Conflict {
                    kept_original,
                    acknowledgment_error: None,
                    pending_publish: left_staged,
                })
            }
            Some((published, sha256, lost_rights, verified)) => {
                let revision = Revision {
                    witness: Some(published.clone()),
                    foreign: current.foreign.map(|_| Foreign::Committed),
                    ..current
                };
                let mut next = Manifest {
                    current: Some(revision.clone()),
                    pending_publish: None,
                    ..self.manifest.clone()
                };
                next.acknowledge_publication(destination_text.clone(), published);
                next.note_approval(verified);
                if save_as && let Some(protected) = &self.protected {
                    next.end_protection(protected);
                }
                if let Some(left) = left_staged {
                    let unsettled = next.unsettled.get_or_insert_default();
                    unsettled.push(left.installed());
                }
                next.owe(owed);
                // The file is saved and the version before it may be gone, so a failure from here on only
                // leaves the record for the next start: the Save still counts as done.
                let acknowledged = acknowledged
                    .map_err(StoreError::from)
                    .and_then(|()| self.commit(next));
                if let Err(error) = acknowledged {
                    let pending_publish = self.manifest.pending_publish.clone();
                    if save_as && self.manifest.destination.as_deref() != Some(&destination_text) {
                        return Err(StoreError::publication(error, Some(true), pending_publish));
                    }
                    return Ok(SaveResult::Saved {
                        revision: Some(revision),
                        sha256,
                        kept_original,
                        lost_rights,
                        acknowledgment_error: Some(error.to_string()),
                        pending_publish,
                    });
                }
                Ok(SaveResult::Saved {
                    revision: Some(revision),
                    sha256,
                    kept_original,
                    lost_rights,
                    acknowledgment_error: None,
                    pending_publish: None,
                })
            }
        }
    }

    /// Makes the document one that only Save As can write, as a generated one is: its destination was never
    /// the reader's choice. One commit takes the bytes and leaves the destination, so the old file is not
    /// needed afterwards and a full disk leaves no clean copy in between. A note written before the copy
    /// lets the next start finish it without the old file. The directory, its current revision and its
    /// drafts keep their names.
    pub fn leave_destination(&mut self) -> Result<(), StoreError> {
        self.admit()?;
        let Some(destination) = self.manifest.destination.clone() else {
            return Ok(());
        };
        let name = Path::new(&destination)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| StoreError::Invalid("the destination has no file name".into()))?;
        let current = match &self.manifest.current {
            Some(current) => current.clone(),
            None => match self.finished_copy()? {
                Some(copy) => copy,
                None => self.copy_noted(Path::new(&destination))?,
            },
        };
        let content = witness::content_of_path(&self.dir.join(&current.file), current.length)?;
        if self
            .manifest
            .being_taken()
            .is_some_and(|(noted, _)| noted != content)
        {
            return Err(StoreError::Invalid(
                "the destination changed while it was copied".into(),
            ));
        }
        self.commit_change(self.manifest.without_destination(name, current, content))
    }

    /// The copy an earlier start made and did not commit, if it holds all of the noted bytes. An error when
    /// it cannot be read now: that says nothing about its bytes, so nothing may replace it.
    fn finished_copy(&self) -> Result<Option<Revision>, StoreError> {
        let Some(((noted, opened), file)) =
            self.manifest.being_taken().zip(self.manifest.taken_file())
        else {
            return Ok(None);
        };
        let path = self.dir.join(&file);
        #[cfg(test)]
        drill::point("taken-copy-read")?;
        let length = match file_len(&path) {
            Ok(length) => length,
            Err(error) if fsio::is_missing(&error) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if witness::content_of_path(&path, length)? != noted {
            return Ok(None);
        }
        let witness = self.manifest.baseline.clone().filter(|_| opened);
        Ok(Some(self.first_revision(file, Created { length, witness })))
    }

    /// Refuses to replace the copy a takeover left, unless it was read, does not hold the noted bytes, and
    /// the destination still does.
    fn may_replace_taken_copy(&self, name: &str) -> Result<(), StoreError> {
        let Some((noted, _)) = self.manifest.being_taken() else {
            return Ok(());
        };
        if self.manifest.taken_file().as_deref() != Some(name)
            || !self.dir.join(name).try_exists()?
        {
            return Ok(());
        }
        let destination = PathBuf::from(self.manifest.destination.clone().unwrap_or_default());
        if self.finished_copy()?.is_none()
            && witness::content_of_path(&destination, file_len(&destination)?)? == noted
        {
            return Ok(());
        }
        Err(StoreError::Invalid(
            "the copy of a takeover can be the only one, so it stays".into(),
        ))
    }

    /// A document that still waits for its takeover uses that copy where it needs one of the opened bytes.
    /// `as_it_is`: bytes the destination got after the document was opened serve too. On a failure the copy stays.
    fn commit_finished_copy(&mut self, as_it_is: bool) -> Result<Option<Revision>, StoreError> {
        let copy = self
            .finished_copy()?
            .filter(|copy| as_it_is || copy.witness.is_some());
        if let Some(copy) = &copy {
            self.commit(self.manifest.with_taken_copy(copy.clone()))?;
        }
        Ok(copy)
    }

    /// Copies the destination after a note of its bytes. A destination that cannot be read changes nothing.
    fn copy_noted(&mut self, destination: &Path) -> Result<Revision, StoreError> {
        let content = witness::content_of_path(destination, file_len(destination)?)?;
        // After the read, so bytes that changed meanwhile do not count as the opened ones.
        let fact = publication::witness(destination, false)?;
        let opened = witness::same(fact.as_deref(), self.manifest.baseline.as_deref())
            && self.known_content().is_none_or(|known| known == content);
        if self.manifest.being_taken() != Some((content.as_str(), opened)) {
            self.commit(self.manifest.taking(&content, opened))?;
            // An earlier copy can hold what the destination holds only now.
            if let Some(copy) = self.finished_copy()? {
                return Ok(copy);
            }
        }
        let file = format!("r1.{}", self.manifest.ext);
        // The destination is not looked at again: it can be gone, and the note alone tells whether the copy
        // is whole. On a failure the copy stays for the next start.
        let created = Created {
            witness: self.manifest.baseline.clone().filter(|_| opened),
            ..self.create_revision_file(&file, Source::Path(destination), false)?
        };
        Ok(self.first_revision(file, created))
    }

    /// Whether this document without a destination holds all of what the file at `source` gave it: the
    /// bytes noted when it left that destination, or else the file's own. Reads whole files.
    pub fn holds_bytes_of(&self, source: &Path) -> io::Result<bool> {
        let manifest = &self.manifest;
        let Some(current) = manifest
            .current
            .as_ref()
            .filter(|_| !self.damaged && manifest.destination.is_none())
        else {
            return Ok(false);
        };
        let path = self.dir.join(&current.file);
        if let Some(content) = current.taken_content() {
            return Ok(witness::content_of_path(&path, current.length)? == content);
        }
        Ok(file_len(source)? == current.length
            && witness::same_bytes(&path, source, current.length)?)
    }

    /// Gives revision 1, kept without a file while the destination holds it, a file of its own before a
    /// publish replaces the destination's bytes. Without the opened bytes it keeps none, and the store
    /// refuses to restore that revision afterwards.
    fn keep_destination_revision(&mut self) -> Result<(), StoreError> {
        let manifest = self.manifest.clone();
        let Some(kept) = manifest
            .history
            .iter()
            .find(|revision| revision.as_file().is_none())
            .cloned()
        else {
            return Ok(());
        };
        if manifest.destination.is_none()
            || self.is_away()
            || !witness::same(kept.witness(), manifest.baseline.as_deref())
        {
            return Ok(());
        }
        let name = format!("r1.{}", manifest.ext);
        let Ok(Some(created)) = self.create_from_destination(&name, false, false) else {
            return Ok(());
        };
        // Equal metadata does not make another program's version the opened one.
        let path = self.dir.join(&name);
        let content = witness::content_of_path(&path, created.length).ok();
        if content.is_none() || content.as_deref() != manifest.opened_content() {
            let _ = fsio::remove(&path);
            return Ok(());
        }
        let revision = HistoryRevision::File(Revision {
            witness: kept.witness().map(str::to_string),
            text_identity: kept.text_identity().map(str::to_string),
            ..Revision::new(1, name, created.length)
        });
        let history = manifest
            .history
            .iter()
            .map(|other| {
                if *other == kept {
                    revision.clone()
                } else {
                    other.clone()
                }
            })
            .collect();
        self.commit(Manifest {
            history,
            ..manifest
        })
    }

    /// The current revision, copying the destination in as revision 1 when there is none; `None` on a
    /// conflict. With `as_it_is`, a destination another program changed is taken as it is now.
    fn ensure_current(&mut self, as_it_is: bool) -> Result<Option<Revision>, StoreError> {
        if let Some(current) = &self.manifest.current {
            return Ok(Some(current.clone()));
        }
        if self.manifest.destination.is_none() {
            return Err(StoreError::Invalid(format!(
                "document {} has neither bytes nor a destination",
                self.id
            )));
        }
        let name = format!("r1.{}", self.manifest.ext);
        if let Some(copy) = self.commit_finished_copy(as_it_is)? {
            return Ok(Some(copy));
        }
        let Some(created) = self.create_from_destination(&name, as_it_is, false)? else {
            return Ok(None);
        };
        self.commit_first(name, created).map(Some)
    }

    /// Revision 1, the destination's bytes in the file `name`.
    fn first_revision(&self, name: String, created: Created) -> Revision {
        let text_identity = match created.witness {
            None => Some(manifest::mint_text_identity()),
            Some(_) => {
                manifest::parse_text_identity(self.manifest.destination_text_identity.as_deref())
            }
        };
        Revision {
            foreign: created.witness.is_none().then_some(Foreign::Staged),
            witness: created.witness,
            text_identity,
            ..Revision::new(1, name, created.length)
        }
    }

    /// Makes the file `name`, the destination's bytes, revision 1.
    fn commit_first(&mut self, name: String, created: Created) -> Result<Revision, StoreError> {
        let current = self.first_revision(name, created);
        let next = Manifest {
            current: Some(current.clone()),
            ..self.manifest.clone()
        };
        let result = self.commit(next);
        // After a lost commit the manifest on the disk may name the file.
        if self.manifest.current.is_none() && self.lost.is_none() {
            self.discard_copy(&current.file);
        }
        result?;
        Ok(current)
    }

    /// A revision file copied from the destination, with the baseline as its witness while the destination
    /// holds it. `None`, and no file, when the destination changed during the copy or no longer holds the
    /// baseline (unless `as_it_is`).
    fn create_from_destination(
        &mut self,
        name: &str,
        as_it_is: bool,
        clone_only: bool,
    ) -> Result<Option<Created>, StoreError> {
        let destination = PathBuf::from(self.manifest.destination.clone().unwrap_or_default());
        let baseline = self.manifest.baseline.clone();
        let before = publication::witness(&destination, false)?;
        if !as_it_is && !witness::same(before.as_deref(), baseline.as_deref()) {
            return Ok(None);
        }
        let source = if clone_only {
            Source::Clone(&destination)
        } else {
            Source::Path(&destination)
        };
        let created = self.create_revision_file(name, source, false)?;
        let after = match publication::witness(&destination, false) {
            Ok(after) => after,
            Err(error) => {
                self.discard_copy(name);
                return Err(error.into());
            }
        };
        // A program can write other bytes and put the time back: what is known of the baseline's tells.
        let known = self.known_content();
        let unchanged = witness::same(after.as_deref(), baseline.as_deref())
            && match known {
                Some(content) => {
                    match witness::content_of_path(&self.dir.join(name), created.length) {
                        Ok(copied) => copied == content,
                        Err(error) => {
                            self.discard_copy(name);
                            return Err(error.into());
                        }
                    }
                }
                None => true,
            };
        if witness::same(before.as_deref(), after.as_deref()) && (unchanged || as_it_is) {
            return Ok(Some(Created {
                length: created.length,
                witness: if unchanged { baseline } else { None },
            }));
        }
        self.discard_copy(name);
        Ok(None)
    }

    /// Deletes the unfinished revision file `name`. While a takeover is open its copy stays: it can be the
    /// only one, and the note tells whether it is whole.
    fn discard_copy(&self, name: &str) {
        if self.manifest.taken_file().as_deref() != Some(name) {
            let _ = fsio::remove(&self.dir.join(name));
        }
    }

    /// Recovery step 3, also run before every Save: settles each publish whose outcome is unknown, adopting
    /// the latest when its destination holds what it published. A record whose destination cannot be read
    /// now stays for the next open or Save.
    /// A failed installation flush is reported on Save, but must not prevent opening the edits.
    fn resolve_pending(&mut self) -> Result<Option<io::Error>, StoreError> {
        let manifest = self.manifest.clone();
        let pending = manifest.pending_publish.clone();
        let unsettled = manifest.unsettled.clone().unwrap_or_default();
        if pending.is_none() && unsettled.is_empty() {
            return Ok(None);
        }
        let pending_witness = pending.as_ref().and_then(|pending| pending.witness.clone());
        let current_matches_pending = pending.is_some()
            && manifest.current.as_ref().is_some_and(|current| {
                witness::same(current.witness.as_deref(), pending_witness.as_deref())
            });
        let history_pending = (!current_matches_pending && pending.is_some())
            .then(|| {
                manifest
                    .history
                    .iter()
                    .filter_map(HistoryRevision::as_file)
                    .find(|revision| {
                        witness::same(revision.witness.as_deref(), pending_witness.as_deref())
                    })
                    .cloned()
            })
            .flatten();
        // The bytes the publish was to install. Equal metadata does not prove that the destination has them.
        let expected_source = pending
            .is_some()
            .then(|| {
                if current_matches_pending {
                    manifest.current.clone()
                } else {
                    history_pending.clone()
                }
            })
            .flatten()
            .map(|revision| (self.dir.join(&revision.file), revision.length));
        let cached: RefCell<Option<io::Result<String>>> = RefCell::new(None);
        let expected_content = || -> io::Result<String> {
            let (path, length) = expected_source.clone().expect("an expected source");
            let mut cached = cached.borrow_mut();
            match cached.get_or_insert_with(|| witness::content_of_path(&path, length)) {
                Ok(content) => Ok(content.clone()),
                Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
            }
        };
        // `None`: the destination could not be read, so the record stays.
        let mut kept_originals = Vec::new();
        let mut pending_sync_error = None;
        let mut next = manifest.clone();
        let mut settle = |record: &PendingPublish, is_pending: bool| {
            if reach::is_known_silent(Path::new(&record.destination))
                || publication::owed_files(record)
                    .into_iter()
                    .flatten()
                    .any(reach::is_known_silent)
            {
                return None;
            }
            let mut expected = expected_content;
            let expected: Option<&mut dyn FnMut() -> io::Result<String>> =
                match (&expected_source, is_pending) {
                    (Some(_), true) => Some(&mut expected),
                    _ => None,
                };
            let settled = match publication::settle(record, expected) {
                Ok(settled) => settled,
                Err(error) => {
                    if record.is_owed() {
                        log::warn!("recovery of an earlier version is deferred: {error}");
                    }
                    return None;
                }
            };
            kept_originals.extend(settled.kept_originals);
            if let Some(error) = settled.sync_error {
                if is_pending {
                    pending_sync_error = Some(error);
                    // Save As may leave this record behind. Keep the verified bytes
                    // with the original stage identity, without acknowledging the Save.
                    if let (Some(proof), Some(old)) = (settled.witness, &mut next.pending_publish)
                        && witness::content_fact(&proof).is_some()
                        && witness::same(Some(&proof), record.witness.as_deref())
                    {
                        old.witness = Some(proof);
                    }
                }
                return None;
            }
            Some(settled.witness)
        };
        let mut left = Vec::new();
        for record in &unsettled {
            if settle(record, false).is_none() {
                left.push(record.clone());
            }
        }
        let settled = pending.as_ref().map(|pending| settle(pending, true));
        self.kept_originals.extend(kept_originals);
        let found = settled.clone().flatten().flatten();
        // Only a revision the store no longer has leaves the metadata to decide.
        let direct = expected_source.is_none()
            && pending.is_some()
            && witness::same(found.as_deref(), pending_witness.as_deref());
        let verified = !direct
            && pending.is_some()
            && found.as_deref().and_then(witness::content_fact).is_some()
            && expected_source.is_some()
            && witness::same(found.as_deref(), expected_content().ok().as_deref());
        if let (Some(pending), Some(found)) = (&pending, &found)
            && (direct || verified)
        {
            next.acknowledge_publication(pending.destination.clone(), found.clone());
            if manifest.current.is_none()
                && !witness::same(Some(found), manifest.baseline.as_deref())
            {
                next.destination_text_identity = Some(manifest::mint_text_identity());
            }
            if let Some(current) = manifest.current.clone()
                && current_matches_pending
                && (verified || current.foreign == Some(Foreign::Staged))
            {
                next.current = Some(Revision {
                    witness: if verified {
                        Some(found.clone())
                    } else {
                        current.witness.clone()
                    },
                    foreign: current.foreign.map(|_| Foreign::Committed),
                    ..current
                });
            }
            // The document went on, so the installed version is in the history: it stays the baseline's copy.
            if verified && let Some(installed) = &history_pending {
                for revision in &mut next.history {
                    if let HistoryRevision::File(revision) = revision
                        && revision.id == installed.id
                    {
                        revision.witness = Some(found.clone());
                    }
                }
            }
        }
        // The document went back to the version before that Save, and the destination holds neither: the current
        // bytes are unsaved, not the baseline any more.
        if !direct
            && !verified
            && history_pending.is_some()
            && let (Some(pending), Some(Some(found))) = (&pending, &settled)
            && self.is_destination(Path::new(&pending.destination))
            && !witness::same(found.as_deref(), manifest.baseline.as_deref())
            && let Some(current) = &mut next.current
        {
            current.witness = None;
        }
        // A destination that could not be read keeps its record for later.
        if !matches!(settled, Some(None)) {
            next.pending_publish = None;
        }
        next.unsettled = (!left.is_empty()).then_some(left);
        // A Save As created the document's file, and the app ended before it could remove the record.
        let created = next
            .destination
            .as_deref()
            .is_some_and(|destination| self.names_unproved_original(Path::new(destination)));
        if created && let Some(protected) = &self.protected {
            next.end_protection(protected);
        }
        if next != manifest {
            self.commit(next)?;
        }
        if created {
            signed::clear(&self.root, &self.id);
            self.protected = None;
        }
        Ok(pending_sync_error)
    }

    fn longer_than_current(&self) -> Vec<Revision> {
        let Some(current) = &self.manifest.current else {
            return Vec::new();
        };
        self.manifest
            .history
            .iter()
            .filter_map(HistoryRevision::as_file)
            .filter(|other| other.file == current.file && other.length > current.length)
            .cloned()
            .collect()
    }

    /// Whether `revision` must stay so a publish can verify bytes: those of an unsettled metadata-only one,
    /// or those the destination holds, which the next one replaces.
    fn is_needed_to_verify(&self, revision: &HistoryRevision) -> bool {
        if revision.as_file().is_none() {
            return false;
        }
        if witness::same(revision.witness(), self.manifest.baseline.as_deref()) {
            return true;
        }
        let pending = self
            .manifest
            .pending_publish
            .as_ref()
            .and_then(|pending| pending.witness.as_deref());
        pending.is_some_and(|pending| {
            witness::content_fact(pending).is_none()
                && witness::same(revision.witness(), Some(pending))
        })
    }

    /// The history a change leaves: what the caller retains, and the revision the change replaces.
    fn history_after(&self, history: &[HistoryRevision]) -> Vec<HistoryRevision> {
        let manifest = &self.manifest;
        let archived = manifest.current.clone().map(|current| {
            HistoryRevision::File(match current.foreign {
                Some(Foreign::Staged) => Revision {
                    foreign: Some(Foreign::Committed),
                    ..current
                },
                _ => current,
            })
        });
        let replaced = archived.or_else(|| {
            manifest
                .baseline
                .clone()
                .map(|witness| HistoryRevision::Destination {
                    witness,
                    text_identity: manifest.destination_text_identity.clone(),
                    extra: Default::default(),
                })
        });
        let replaced_id = replaced.as_ref().map(HistoryRevision::id);
        history
            .iter()
            .filter(|revision| {
                (self.retained.contains(&revision.id()) || self.is_needed_to_verify(revision))
                    && Some(revision.id()) != replaced_id
            })
            .cloned()
            .chain(replaced)
            .collect()
    }

    /// Moves `moved`, revisions in one file, to a copy of it cut to the most they name.
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    fn move_to_copy(&mut self, moved: Vec<Revision>) -> Result<(), StoreError> {
        let manifest = self.manifest.clone();
        let name = format!("r{}.{}", manifest.next, manifest.ext);
        let length = moved
            .iter()
            .map(|revision| revision.length)
            .max()
            .unwrap_or(0);
        let target = self.dir.join(&name);
        fsio::copy_new_working(&self.dir.join(&moved[0].file), &target)?;
        let copied = (|| {
            drill::point("copy-before-cut")?;
            // The next start removes this unnamed copy and can give its name to a file of its own.
            let _write = gate::write()?;
            let file = open_rw(&target)?;
            if file.metadata()?.len() > length {
                file.set_len(length)?;
            }
            fsio::sync_file(&file)?;
            fsio::sync_dir(&self.dir)
        })();
        if let Err(error) = copied {
            let _ = fsio::remove(&target);
            return Err(error.into());
        }
        let rename = |revision: &Revision| {
            if moved.contains(revision) {
                Revision {
                    file: name.clone(),
                    ..revision.clone()
                }
            } else {
                revision.clone()
            }
        };
        self.commit(Manifest {
            next: manifest.next + 1,
            current: manifest.current.as_ref().map(rename),
            history: manifest
                .history
                .iter()
                .map(|revision| match revision {
                    HistoryRevision::File(file) => HistoryRevision::File(rename(file)),
                    other => other.clone(),
                })
                .collect(),
            ..manifest.clone()
        })
    }

    fn commit(&mut self, next: Manifest) -> Result<(), StoreError> {
        self.commit_with(next, false, None)
    }

    /// Commits a change of the current bytes. One that landed although the folder did not sync is a change
    /// like any other: the view must follow it.
    fn commit_change(&mut self, next: Manifest) -> Result<(), StoreError> {
        match self.commit(next.clone()) {
            Err(error) if self.manifest == next => {
                log::warn!("A document change committed with a sync error: {error}");
                Ok(())
            }
            result => result,
        }
    }

    /// Replaces the manifest, the only commit point, then deletes the files the new manifest no longer names
    /// (S6). Failures after the replacement are left to recovery, so a committed change never reports failure.
    /// A replacement that fails may still have landed, so this continues from what the disk holds: the new
    /// manifest, kept without deleting what the old one named; or the old one, without the new one's files.
    /// A disk that shows neither leaves the directory refusing everything until it is opened again.
    /// `adopted`: the file that `next` newly names but this change did not write.
    fn commit_with(
        &mut self,
        next: Manifest,
        initial: bool,
        adopted: Option<&str>,
    ) -> Result<(), StoreError> {
        let before = self.manifest.clone();
        let text = manifest::encode_bytes(&next);
        let path = self.dir.join(MANIFEST_NAME);
        let mut failure = None;
        if let Err(error) = drill::point("commit")
            .and_then(|()| fsio::write_atomic(&path, &text))
            .map_err(|error| fsio::name_full_disk(&self.root, error))
        {
            let on_disk = fs::read(&path).ok();
            if on_disk.as_deref() != Some(text.as_slice()) {
                if initial {
                    return Err(error.into());
                }
                if on_disk.as_deref() == Some(manifest::encode_bytes(&before).as_slice()) {
                    // What only the refused change names takes room on a disk that may be full, and its
                    // revision's name, which the next try needs.
                    for file in next.named_files().difference(&before.named_files()) {
                        if Some(file.as_str()) != adopted {
                            self.discard_copy(file);
                        }
                    }
                } else {
                    let reason = format!(
                        "document {} lost track of its manifest; open it again: {error}",
                        self.id
                    );
                    self.lost = Some(Lost {
                        reason: reason.clone(),
                        next,
                    });
                    return Err(StoreError::Uncertain(reason));
                }
                return Err(error.into());
            }
            failure = Some(error);
        }
        self.manifest = next;
        self.see_new_files();
        if !initial {
            self.record_revision_change(&before);
        }
        if let Some(error) = failure {
            return Err(error.into());
        }
        if let Some(left) = self
            .meanwhile
            .take_if(|left| left.number <= self.manifest.meanwhile_ended())
            && let Err(error) = left.remove()
        {
            // The manifest tells the next start that these are over.
            log::warn!("Cannot remove unsaved edits that were replaced: {error}");
        }
        drill::point("s6-before-release")?;
        let named = self.manifest.named_files();
        let unnamed = before.named_files().difference(&named).cloned().collect();
        for file in self.leases.retire(named, unnamed) {
            let _ = fsio::remove(&self.dir.join(file));
        }
        Ok(())
    }

    /// Advances `byte_revision` when the current bytes, their foreign state or an unmaterialized baseline
    /// change; an unchanged materialization, a file move, retention, drafts and publish records leave it.
    fn record_revision_change(&mut self, before: &Manifest) {
        let next = &self.manifest;
        let unchanged_materialization = before.current.is_none()
            && next.current.as_ref().is_some_and(|current| {
                current.id == 1
                    && current.foreign.is_none()
                    && current.witness.is_some()
                    && witness::same(current.witness.as_deref(), before.baseline.as_deref())
            })
            && witness::same(next.baseline.as_deref(), before.baseline.as_deref());
        if unchanged_materialization {
            return;
        }
        let key = |manifest: &Manifest| {
            manifest
                .current
                .as_ref()
                .map(|current| (current.id, current.foreign))
        };
        let current_changed = key(before) != key(next);
        let unmaterialized_baseline_changed = before.current.is_none()
            && next.current.is_none()
            && before.baseline != next.baseline
            && !witness::same(before.baseline.as_deref(), next.baseline.as_deref());
        if current_changed || unmaterialized_baseline_changed {
            self.byte_revision += 1;
        }
    }

    /// Writes the drafts a change leaves as a new file, for the change's manifest to name.
    fn write_drafts(&mut self, after: DraftsAfter) -> Result<Option<String>, StoreError> {
        match after {
            DraftsAfter::Keep => Ok(self.manifest.drafts.clone()),
            DraftsAfter::Clear | DraftsAfter::Replace(Value::Null) => Ok(None),
            DraftsAfter::Replace(value) => {
                let name = format!("drafts-{}.json", fsio::random_uuid());
                let (path, bytes) = (self.dir.join(&name), serde_json::to_vec(&value)?);
                if let Err(error) = fsio::write_atomic(&path, &bytes) {
                    // As with `commit_change`: a file that landed counts although the folder did not sync.
                    if fs::read(&path).ok().as_deref() != Some(bytes.as_slice()) {
                        let _ = fsio::remove(&path);
                        return Err(fsio::name_full_disk(&self.root, error).into());
                    }
                    log::warn!("Unsaved edits were written with a sync error: {error}");
                }
                self.drafts_seen = Some((name.clone(), Sha256::digest(&bytes).into()));
                Ok(Some(name))
            }
        }
    }

    /// Creates a revision file; with `with_witness`, also its content witness.
    fn create_revision_file(
        &self,
        name: &str,
        source: Source<'_>,
        with_witness: bool,
    ) -> Result<Created, StoreError> {
        self.may_replace_taken_copy(name)?;
        let path = self.dir.join(name);
        let mut made = false;
        let created = (|| -> io::Result<Created> {
            fsio::ensure_dir(&self.dir)?;
            if self.manifest.has_taking_note() && !self.manifest.named_files().contains(name) {
                // What a takeover left here is cut short or not the destination's bytes any more.
                fsio::remove(&path)?;
            }
            let mut hashed = None;
            match source {
                Source::Move(file) => {
                    move_into_store(file, &path)?;
                    made = true;
                }
                Source::Path(file) => {
                    fsio::copy_new_working(file, &path)?;
                    made = true;
                    fsio::sync_file(&open_rw(&path)?)?;
                }
                Source::Clone(file) => {
                    fsio::clone_new_working(file, &path)?;
                    made = true;
                    fsio::sync_file(&open_rw(&path)?)?;
                }
                Source::Bytes(bytes) => {
                    let _write = gate::write()?;
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)?;
                    made = true;
                    file.write_all(bytes)?;
                    fsio::sync_file(&file)?;
                    if with_witness {
                        let mut hasher = witness::ContentHasher::default();
                        hasher.update(bytes);
                        hashed = Some(hasher.finish());
                    }
                }
                Source::Writer(write) => {
                    // Not across `write`. A file that the next start finds here unnamed, it removes.
                    let entered = gate::write()?;
                    let mut file = OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true)
                        .open(&path)?;
                    made = true;
                    drop(entered);
                    write(&mut file)?;
                    fsio::sync_file(&file)?;
                }
            }
            #[cfg(test)]
            drill::point("revision-directory-sync")?;
            fsio::sync_dir(&self.dir)?;
            let length = file_len(&path)?;
            let witness = match (with_witness, hashed) {
                (false, _) => None,
                (true, Some(hashed)) => Some(hashed),
                (true, None) => Some(witness::content_of_path(&path, length)?),
            };
            Ok(Created { length, witness })
        })();
        if created.is_err() && made {
            self.discard_copy(name);
        }
        Ok(created.map_err(|error| fsio::name_full_disk(&self.root, error))?)
    }
}

fn saved_result(revision: Option<Revision>, sha256: Option<String>) -> SaveResult {
    SaveResult::Saved {
        revision,
        sha256,
        kept_original: None,
        lost_rights: false,
        acknowledgment_error: None,
        pending_publish: None,
    }
}

/// `move`: a link the store takes over when the caller's file is private, a copy otherwise; durable.
fn move_into_store(file: &Path, target: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let private = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(file)?.permissions().mode() & 0o600 == 0o600
    };
    #[cfg(not(unix))]
    let private = !fs::metadata(file)?.permissions().readonly();
    let is_linked = private && {
        let _write = gate::write()?;
        fs::hard_link(file, target).is_ok()
    };
    if !is_linked {
        fsio::copy_new_working(file, target)?;
    }
    if let Err(error) = open_rw(target).and_then(|file| fsio::sync_file(&file)) {
        let _ = fsio::remove(target);
        return Err(error);
    }
    fsio::sync_parent(target);
    if let Err(error) = fsio::remove(file) {
        if file.is_file() {
            let _ = fsio::remove(target);
        }
        return Err(error);
    }
    Ok(())
}

/// An append whose file a redo revision extends differently goes to a new file.
fn copy_then_append(from: &Path, length: u64, bytes: &[u8], target: &mut File) -> io::Result<()> {
    let mut source = File::open(from)?.take(length);
    let mut buffer = vec![0; COPY_BYTES];
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        target.write_all(&buffer[..read])?;
    }
    target.write_all(bytes)
}
