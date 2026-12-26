//! The annotation edits of one document (M17) on M13's semantic history: every kind the PDF holds or an
//! editor creates, read from the bytes once on open (`import`), changed through `create`, `update`, `remove`
//! and `move_by`, and written by Save. Keep this session when reopening a saved copy.
//! The field owns its draft until FreeText admission succeeds. The engine work of FreeText and Save runs on
//! a worker, never on the UI thread; what joins the history is decided on the UI thread against the history
//! the document holds then, so an edit in a linked view during a Save stays unsaved (M14, row 3 of section
//! 3.6). Save publishes through the document store, and unsaved edits are kept there as drafts for a crash.
use self::kinds::Target;
use crate::{
    engine::{self, Error, Scratch},
    history::{
        annotations::{Binding, Entity, Identity as EntityIdentity, Kind, MAX_KEPT_PICTURES},
        document::{DocumentHistory, PendingSave, Settled},
    },
    jobs::Stop,
    layout::PageBox,
    store::{
        self, Store, StoreError,
        directory::{
            Change, DocumentDirectory, DraftGuard, DraftResult, DraftsAfter, Init, Mutation, Name,
            SaveOptions, SaveResult, Source,
        },
        kept_notices::{KeptCause, KeptOriginal},
        publication::{Destination, Expected},
    },
};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub mod combine;
pub mod combine_progress;
mod during_save;
mod generated;
pub(crate) mod geometry;
pub(crate) mod kinds;
mod late_edits;
mod ocr;
pub mod optimize;
mod original_labels;
pub use during_save::DuringSave;
pub use kinds::{AnnotationInventory, InventoryOmission, MAX_ANNOTATION_RECORDS};
pub use ocr::{Adopted, OcrBasis};
mod metadata;
mod pages;
pub use pages::{
    EqualizeOutcome, EqualizePage, Margins, OutputEdits, PageOp, PageProgress, Paged, PagesDone,
    extract_name,
};
mod protected;
mod step;
pub(crate) use protected::{MAX_PASSWORD_BYTES, wipe_string};
pub use protected::{Secret, Unlock, opens_prepared};
pub use step::{Step, StepDone, StepTicket};
#[cfg(test)]
mod combine_process_tests;
#[cfg(test)]
mod page_process_tests;
#[cfg(test)]
mod protected_process_tests;
#[cfg(test)]
pub(crate) mod protected_tests;
pub(crate) mod recovery;
#[cfg(test)]
mod tests;

/// The durable identity a saved annotation is found by again: its `/NM` and page.
#[derive(Clone, Debug, PartialEq)]
struct Identity {
    name: String,
    page_index: u32,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// The native writer uses the Unix epoch for a missing batch date, including on sticky notes.
fn modified_at() -> String {
    jiff::Timestamp::now()
        .strftime("D:%Y%m%d%H%M%SZ")
        .to_string()
}

#[cfg(test)]
thread_local! {
    /// Walks over the live annotations on this thread.
    static LIVE_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn entity(kind: Kind, page_index: u32, author: Option<String>, fields: Value) -> Entity {
    let Value::Object(mut fields) = fields else {
        unreachable!("fields are an object")
    };
    fields.insert("createdAt".into(), now().into());
    fields.insert("modifiedAt".into(), Value::Null);
    let id = match kind {
        Kind::Shape => format!("{}{}", kinds::SHAPE_PREFIX, unique_name()),
        _ => unique_name(),
    };
    let mut entity = Entity {
        kind,
        identity: EntityIdentity { id, pdf_ref: None },
        page_index,
        revision: 0,
        persisted_revision: -1,
        deleted: false,
        author,
        materialized: false,
        image_data: None,
        fields,
    };
    entity.detach_image_data();
    entity
}

#[derive(PartialEq)]
pub struct Appearance {
    pub digest: String,
    pub document: String,
}

/// A FreeText note as the accessible page reads it: one-based page, PDF rectangle.
#[derive(Clone)]
pub struct Note {
    pub name: String,
    pub page: usize,
    pub rect: [f64; 4],
    pub text: String,
}

/// What the accessible page reads beside the saved notes it read from the bytes.
#[derive(Default)]
pub(crate) struct NoteEdits {
    pub added: Vec<Note>,
    pub removed: Vec<(usize, String)>,
    /// The annotations that are no text boxes, which the view names in its language.
    pub remarks: Vec<crate::selection::layer::Remark>,
}

/// The compact reference the view engine's edit slices name (`12R`, `12R1`).
fn compact_reference(pdf_ref: &str) -> Option<String> {
    let (object, generation) = pdf_ref.strip_suffix(" R")?.split_once(' ')?;
    Some(match generation {
        "0" => format!("{object}R"),
        _ => format!("{object}R{generation}"),
    })
}

/// What one Save did, for the user.
#[derive(Debug, PartialEq)]
pub enum Saved {
    Done,
    /// Written, but the volume refused the access rights the file had of its own: it has its folder's now.
    LostRights,
    /// Written; another program changed the file meanwhile, and its bytes were kept here.
    KeptOriginal(PathBuf),
    /// Written, but recording it failed; recovery settles it on the next start.
    Unacknowledged,
    /// Save As wrote the new copy, but the tab could not adopt it and still uses the original.
    Unadopted,
}

/// One document's store directory, created at the first Save or the first unsaved edit, whichever comes
/// first. Every copy of a document's edits shares this slot, so a Save and a drafts write never create two.
struct Slot {
    /// What `remember_sample` read of a large file. No proof for a Save.
    sample: std::sync::OnceLock<String>,
    store: Option<Store>,
    directory: Mutex<Option<DocumentDirectory>>,
    /// The file as it opened, held open: when its name leaves the folder before the first edit, the
    /// directory is made from these bytes and the edits stay savable (with Save As).
    opened: Option<Mutex<File>>,
    originals: std::sync::OnceLock<original_labels::Originals>,
    /// The metadata of `opened` at that moment, and its content witness once a worker has read it. None
    /// after a crash when the file is not proven to be the version the edits are on.
    fact: Option<String>,
    content: std::sync::OnceLock<String>,
    /// What each store revision takes on the disk, as the last change of the kept ones left them. Apart
    /// from `directory`, which a worker can hold for long: the UI thread reads this.
    revision_bytes: Mutex<BTreeMap<u64, u64>>,
    /// Recovered edits whose file changed while the app was away: the views show the file as it is now,
    /// which is not the version a plain Save may replace.
    changed_since_crash: bool,
    /// Recovered edits whose file changed while the app was away and whose own version the store has: the
    /// views show that version, not the file.
    on_earlier_version: bool,
    /// The destination does not hold the version the edits were made on: the views show the store's copy.
    replaced: AtomicBool,
    /// The destination's bytes were compared and are another version's, or could not be read after a crash.
    /// That it has the baseline's size, time and id then proves nothing until a comparison agrees.
    disproved: AtomicBool,
    /// Whether a private copy was tried since the directory was made; one try is enough.
    copied: AtomicBool,
    /// What `DocumentDirectory::uncertain` last answered, for the UI thread while a worker holds `directory`.
    uncertain: AtomicBool,
    /// The file is a result in the old app's own folder that the store could not take over. The reader
    /// never chose that place, so it is unsaved and only Save As writes it.
    unplaced: AtomicBool,
}

impl Slot {
    /// Keeps a copy of the stored draft, of which not everything came back, before an edit replaces it.
    fn keep_draft_copy(&self) -> Result<(), String> {
        let (Some(store), Some(directory)) = (&self.store, &*self.directory.lock().unwrap()) else {
            return Ok(());
        };
        keep_draft_copy(store, directory)
    }

    fn projection(&self, source: &Path) -> DocumentProjection {
        let slot = self.directory.lock().unwrap();
        self.projection_locked(source, &slot)
    }

    fn projection_locked(
        &self,
        source: &Path,
        slot: &Option<DocumentDirectory>,
    ) -> DocumentProjection {
        let unplaced = self.unplaced.load(Ordering::Relaxed);
        let Some(document) = slot.as_ref() else {
            return DocumentProjection {
                destination: source.to_owned(),
                published_destination: true,
                directory: None,
                requires_save_as: unplaced,
                pages_missing: false,
                working: None,
                version: self.fact.clone(),
            };
        };
        let state = document.state();
        let published_destination = state.destination.is_some();
        let working = self.working_lease(document);
        DocumentProjection {
            destination: state
                .destination
                .map_or_else(|| source.to_owned(), PathBuf::from),
            published_destination,
            directory: Some(state.id),
            requires_save_as: unplaced
                || !published_destination
                || state.protected_original.is_some(),
            pages_missing: document.snapshot().pages_missing(),
            working,
            version: state.baseline,
        }
    }

    fn working_lease(&self, document: &DocumentDirectory) -> Option<store::lease::ReadLease> {
        (document.snapshot().destination.is_none()
            || document.snapshot().needs_publication()
            || self.unplaced.load(Ordering::Relaxed)
            || self.replaced.load(Ordering::Relaxed))
        .then(|| document.lease_current())
        .flatten()
    }

    /// The bytes that were opened, through the handle that has been open since. Each copy needs
    /// exclusive access to the file cursor.
    fn opened_bytes(&self) -> Result<std::sync::MutexGuard<'_, File>, Error> {
        use std::io::Seek;
        let mut file = self.opened.as_ref().ok_or_else(changed)?.lock().unwrap();
        if store::witness::metadata_fact(&file).ok() != self.fact
            && content(&mut file).ok().as_ref() != Some(self.content.get().ok_or_else(changed)?)
        {
            return Err(changed());
        }
        file.rewind()?;
        Ok(file)
    }

    /// The fact of the file at `path` when it still holds the opened bytes. A sync or backup program can
    /// touch the file or copy the same bytes over it, so other metadata is settled by the contents.
    fn unchanged(&self, path: &Path) -> Option<String> {
        let mut file = File::open(path).ok()?;
        let fact = store::witness::metadata_fact(&file).ok()?;
        if self.fact.as_ref() == Some(&fact) {
            return Some(fact);
        }
        let length = file.metadata().ok()?.len();
        let opened = match self.content.get() {
            Some(content) => content.clone(),
            None => {
                let mut opened = self.opened_bytes().ok()?;
                (opened.metadata().ok()?.len() == length).then(|| content(&mut opened).ok())??
            }
        };
        (opened.starts_with(&format!("content-v2:{length}:"))
            && content(&mut file).ok()? == opened
            && store::witness::holds_version(path, &fact))
        .then_some(fact)
    }

    /// The destination and its fact, while it holds the version the edits were made on. Another program can
    /// touch the file or write the same bytes again: the store's copy of that version settles it, or
    /// before there is one what is known of the opened bytes. The baseline then follows, and the store
    /// compares the next Save with the file as it is now.
    fn destination(
        &self,
        directory: &mut DocumentDirectory,
    ) -> Result<Option<(PathBuf, String)>, Error> {
        self.find_destination(directory, false)
    }

    /// As `destination`, but the same size, date and file id do not settle it: the bytes are compared
    /// with the store's copy of that version, or with what is known of the opened ones. Without either
    /// the metadata decides, unless the bytes were found to differ before. Reads whole files: only for a worker.
    fn destination_by_content(
        &self,
        directory: &mut DocumentDirectory,
    ) -> Result<Option<(PathBuf, String)>, Error> {
        self.find_destination(directory, true)
    }

    fn find_destination(
        &self,
        directory: &mut DocumentDirectory,
        by_content: bool,
    ) -> Result<Option<(PathBuf, String)>, Error> {
        let manifest = directory.snapshot();
        let Some(path) = manifest.destination.clone().map(PathBuf::from) else {
            return Ok(None);
        };
        let baseline = manifest.baseline.clone().unwrap_or_default();
        // Revision 1 without a file: no Save has replaced the bytes `content` is of.
        let as_opened = manifest.current.is_none()
            || manifest.history.iter().any(|revision| {
                revision.as_file().is_none()
                    && store::witness::same(revision.witness(), Some(&baseline))
            });
        // Some systems do not even show the numbers of a file that cannot be read: it is not held.
        let now = store::witness::path_fact(&path).ok().flatten();
        let held = store::witness::holds_version(&path, &baseline);
        // The same bytes copied to a new file, or a volume that renumbers: the store refuses to replace a
        // file with another id, so the contents settle it now and the baseline follows.
        let renumbered = held && !store::witness::same(now.as_deref(), Some(&baseline));
        let differs = held && self.disproved.load(Ordering::Relaxed);
        let found = if self.changed_since_crash {
            if held {
                Some(baseline)
            } else {
                store::witness::path_fact(&path)?
            }
        } else if differs && !by_content {
            None
        } else if held && !by_content && !renumbered {
            Some(baseline)
        } else {
            let by_content = by_content || renumbered;
            let same = match directory.baseline_copy() {
                Some(copy) => holds_copy(&path, &copy),
                None => match self.opened_content(directory).filter(|_| as_opened) {
                    Some(opened) if by_content => holds_content(&path, &opened),
                    _ if differs => None,
                    _ if held && !(renumbered && as_opened) => Some(baseline.clone()),
                    _ => as_opened.then(|| self.unchanged(&path)).flatten(),
                },
            };
            if let Some(fact) = same.as_ref().filter(|fact| **fact != baseline) {
                directory.rebaseline(fact.clone()).map_err(store_error)?;
            }
            // A file that cannot be read now is not judged, and what was found before stays.
            if same.is_some() || File::open(&path).is_ok() {
                // Equal numbers and other bytes.
                let disproved = same.is_none() && held && (differs || !renumbered);
                self.disproved.store(disproved, Ordering::Relaxed);
            }
            same
        };
        self.replaced.store(found.is_none(), Ordering::Relaxed);
        Ok(found.map(|fact| (path, fact)))
    }

    /// What is known of the bytes that were opened.
    fn opened_content(&self, directory: &DocumentDirectory) -> Option<String> {
        directory
            .snapshot()
            .opened_content()
            .map(str::to_owned)
            .or_else(|| self.content.get().cloned())
    }

    /// Makes the store know the opened bytes while the destination alone holds them: a Save replaces
    /// them, and Undo must tell them from another program's.
    fn describe_opened(&self, directory: &mut DocumentDirectory) -> Result<(), Error> {
        let manifest = directory.snapshot();
        let Some(path) = manifest.destination.as_ref().filter(|_| {
            manifest.current.is_none()
                && manifest.opened_content().is_none()
                && !self.changed_since_crash
        }) else {
            return Ok(());
        };
        let opened = match self.content.get() {
            Some(content) => content.clone(),
            None => content(&mut File::open(path)?)?,
        };
        directory
            .describe_opened(&opened, None, None)
            .map_err(store_error)
    }

    /// Notes the content of a file read since it opened, before the first edits are stored: they come back
    /// after a crash also where the volume has numbered the file anew. `keep_copy` does more, later.
    fn describe_known(&self, directory: &mut DocumentDirectory) {
        let is_opened = store::witness::same(
            directory.snapshot().baseline.as_deref(),
            self.fact.as_deref(),
        );
        if let Some(content) = self.content.get().filter(|_| is_opened)
            && let Err(error) = directory.describe_opened(content, None, None)
        {
            stderr_line!("evb-viewer-next: cannot note the content of the open file: {error}");
        }
    }

    /// Keeps the revisions the history names. A failure leaves more than that.
    fn keep_revisions(&self, directory: &mut DocumentDirectory, kept: BTreeSet<u64>) {
        if let Err(error) = directory.retain(&kept.into_iter().collect::<Vec<_>>()) {
            log::warn!("Could not prune the document's history: {error}");
        }
        *self.revision_bytes.lock().unwrap() = directory.revision_bytes();
    }

    /// The bytes the edits belong to: the working revision, or without one the destination while it is
    /// still the file they were made on. When another program has replaced or moved that file, its bytes
    /// are read through the open handle.
    fn base(&self, directory: &mut DocumentDirectory) -> Result<Base, Error> {
        let destination = self.destination(directory)?;
        if let Some(lease) = directory.lease_current() {
            return Ok(Base {
                path: lease.path.clone(),
                kept: Kept::Working(lease),
            });
        }
        if let Some((path, fact)) = destination {
            self.describe_opened(directory)?;
            return Ok(Base {
                path,
                kept: Kept::Destination(fact),
            });
        }
        let mut opened = self.opened_bytes()?;
        let scratch = Scratch::create()?;
        let path = scratch.path().join("opened.pdf");
        std::io::copy(&mut *opened, &mut File::create_new(&path)?)?;
        Ok(Base {
            path,
            kept: Kept::Opened(scratch),
        })
    }

    /// Gives the directory the private copy a disk that cannot share bytes did not give it at once, if
    /// that leaves `room`. The document stays usable meanwhile: only the ends hold the directory.
    fn keep_copy(&self, room: fn(&Path, u64) -> bool) -> Result<(), Error> {
        let (id, destination, baseline, copy) = {
            let mut slot = self.directory.lock().unwrap();
            let Some(directory) = slot.as_mut() else {
                return Ok(());
            };
            if directory.snapshot().current.is_some() || directory.clone_destination().is_ok() {
                return Ok(());
            }
            let manifest = directory.snapshot();
            let (Some(destination), Some(baseline)) =
                (manifest.destination.clone(), manifest.baseline.clone())
            else {
                return Ok(());
            };
            (
                directory.id().to_owned(),
                destination,
                baseline,
                directory.copy_path(),
            )
        };
        let mine = |slot: &Option<DocumentDirectory>| {
            slot.as_ref().is_some_and(|directory| {
                directory.id() == id && directory.snapshot().current.is_none()
            })
        };
        // A close removes the directory, and a Save leaves a copy of its own: both end this one.
        let wanted = || match self.directory.try_lock() {
            Ok(slot) => mine(&slot),
            Err(_) => true,
        };
        let kept = (|| {
            if copy_version(Path::new(&destination), &baseline, &copy, room, wanted)? {
                let mut slot = self.directory.lock().unwrap();
                if mine(&slot)
                    && let Some(directory) = slot.as_mut()
                {
                    directory.adopt_copy(&copy).map_err(store_error)?;
                }
            }
            Ok(())
        })();
        let _ = store::fsio::remove(&copy);
        kept
    }
}

/// Copies the file at `source` to the new file `target` while it is the version `baseline` names;
/// false when it is not, when it stops being `wanted`, or without `room` for it.
fn copy_version(
    source: &Path,
    baseline: &str,
    target: &Path,
    room: fn(&Path, u64) -> bool,
    wanted: impl Fn() -> bool,
) -> Result<bool, Error> {
    use std::io::{Read, Write};
    /// How much waits for the disk at once: a close and other programs wait no longer than that.
    const SYNC_BYTES: usize = 16 << 20;
    let mut source = File::open(source)?;
    let same = |file: &File| {
        store::witness::metadata_fact(file)
            .is_ok_and(|fact| store::witness::is_version(&fact, baseline))
    };
    let folder = target.parent().unwrap_or(target);
    if !same(&source) || !room(folder, source.metadata()?.len()) {
        return Ok(false);
    }
    let mut target = File::create_new(target)?;
    let mut buffer = vec![0; 1 << 20];
    let mut unsynced = 0;
    loop {
        if !wanted() {
            return Ok(false);
        }
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        target.write_all(&buffer[..read])?;
        unsynced += read;
        if unsynced >= SYNC_BYTES {
            store::fsio::sync_file(&target)?;
            unsynced = 0;
        }
    }
    store::fsio::sync_file(&target)?;
    Ok(same(&source))
}

/// A fingerprint of the pages `page` finds: edits fit another version of the file while it is the same.
fn page_fingerprint(page: impl Fn(u32) -> Option<PageBox>, limit: u32) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut count = 0;
    while count < limit
        && let Some(page) = page(count)
    {
        for value in page.view_box.iter().chain([&page.user_unit]) {
            hash.update(value.to_le_bytes());
        }
        hash.update(page.rotation.to_le_bytes());
        count += 1;
    }
    (count > 0).then(|| format!("{count}:{}", store::witness::hex(&hash.finalize())))
}

/// The marks of the pages of the PDF at `path`, one word each. Call it on a worker.
fn page_marks(path: &Path) -> Option<String> {
    let marks = engine::read_page_marks(path).ok()?;
    let words: Vec<_> = marks
        .iter()
        .map(|mark| mark.as_deref().unwrap_or("-"))
        .collect();
    Some(words.join(" "))
}

/// The pages of `now` known to be at the place they had in `opened`: their mark is there in both, and
/// no other page has it. A changed page, one of several that paint the same, and one without a mark
/// prove nothing.
fn pages_in_place(opened: &str, now: &str) -> BTreeSet<u32> {
    let alone = |marks: &str| {
        let mut places = HashMap::new();
        for (index, mark) in (0u32..).zip(marks.split(' ')) {
            places
                .entry(mark.to_owned())
                .and_modify(|place| *place = None)
                .or_insert(Some(index));
        }
        places.remove("-");
        places
    };
    let now = alone(now);
    alone(opened)
        .into_iter()
        .filter_map(|(mark, place)| place.filter(|_| now.get(&mark) == Some(&place)))
        .collect()
}

/// Whether every page the recovered edits belong to is known in a file another program changed, where
/// `manifest` describes the opened version. `recover` has found the same page boxes in the same order, but
/// a revised page keeps its size: only the page marks tell. A record of an older version, without any
/// description, has only the size and time of the file (`same_version`).
fn edits_fit(
    manifest: &store::manifest::Manifest,
    same_version: bool,
    source: &Path,
    page: impl Fn(u32) -> Option<PageBox>,
    recovered: &recovery::Recovered,
) -> bool {
    if same_version
        && !manifest.needs_proof()
        && manifest.opened_content().is_none()
        && manifest.opened_pages().is_none()
    {
        return true;
    }
    let mut pages: BTreeSet<u32> = recovered
        .entities
        .iter()
        .map(|entity| entity.page_index)
        .chain(
            recovered
                .notes
                .values()
                .map(|note| note.annotation().page_index),
        )
        .chain(recovered.late.iter().map(late_edits::LateEdit::page_index))
        .collect();
    // Bookmarks, labels and the opening page name pages of the whole document.
    if !recovered.metadata.is_empty() {
        pages.extend((0..).take_while(|index| page(*index).is_some()));
    }
    pages.is_empty()
        || manifest
            .opened_marks()
            .and_then(|opened| Some(pages_in_place(opened, &page_marks(source)?)))
            .is_some_and(|known| pages.is_subset(&known))
}

/// Why the edits a crash left did not come back. Their directory stays.
#[derive(Debug, PartialEq)]
pub enum Unrecovered {
    /// Another program replaced the file, no copy of the opened version exists, and the pages of the
    /// edits differ, cannot be told from others, or were never described.
    OtherPages,
    Failed(String),
}

impl<T: Into<String>> From<T> for Unrecovered {
    fn from(message: T) -> Self {
        Self::Failed(message.into())
    }
}

/// The fact of the file at `path` when its bytes are those of `copy`.
fn holds_copy(path: &Path, copy: &store::lease::ReadLease) -> Option<String> {
    let file = File::open(path).ok()?;
    let fact = store::witness::metadata_fact(&file).ok()?;
    (file.metadata().ok()?.len() == copy.length
        && store::witness::same_bytes(path, &copy.path, copy.length).ok()?
        && store::witness::holds_version(path, &fact))
    .then_some(fact)
}

/// The fact of the file at `path` when its bytes are those `opened` names.
fn holds_content(path: &Path, opened: &str) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let fact = store::witness::metadata_fact(&file).ok()?;
    (content(&mut file).ok()? == opened && store::witness::holds_version(path, &fact))
        .then_some(fact)
}

/// What was read of a file when it opened.
#[derive(Clone, Debug)]
pub enum OpenedContent {
    /// The content witness of the whole file.
    Whole(String),
    /// The `sample` of a large one. It only settles the settings of Scan Cleanup, never a Save or a recovery.
    Sample(String),
}

/// A hash of the length and of 64 blocks of 64 KiB, spread evenly over the file from its first to its last.
/// It does not see a change between the blocks: with size, time and file number as they were, too, that
/// change stays unnoticed.
pub fn sample(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    const BLOCKS: u64 = 64;
    const BLOCK_BYTES: u64 = 64 * 1024;
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let last = length.saturating_sub(BLOCK_BYTES);
    let mut hash = Sha256::new();
    hash.update(length.to_le_bytes());
    let mut block = Vec::new();
    for index in 0..BLOCKS {
        // Divided first, so that no length overflows.
        let at = last / (BLOCKS - 1) * index + last % (BLOCKS - 1) * index / (BLOCKS - 1);
        file.seek(SeekFrom::Start(at))?;
        block.clear();
        (&mut file).take(BLOCK_BYTES).read_to_end(&mut block)?;
        hash.update(&block);
    }
    Ok(store::witness::hex(&hash.finalize()))
}

fn content(file: &mut File) -> std::io::Result<String> {
    let length = file.metadata()?.len();
    store::witness::content_of_file(file, length)
}

fn changed() -> Error {
    Error::new("revision", "The source changed.")
}

/// `Slot::base`: a PDF to read, and what keeps its bytes there.
struct Base {
    path: PathBuf,
    kept: Kept,
}

enum Kept {
    Working(#[allow(dead_code, reason = "held, never read")] store::lease::ReadLease),
    Destination(String),
    Opened(#[allow(dead_code, reason = "held, never read")] Scratch),
}

impl Base {
    /// Asked once the bytes are read: another program can replace the destination meanwhile.
    fn check(&self) -> Result<(), Error> {
        match &self.kept {
            Kept::Destination(baseline) if !store::witness::holds_version(&self.path, baseline) => {
                Err(changed())
            }
            Kept::Working(_) | Kept::Destination(_) | Kept::Opened(_) => Ok(()),
        }
    }
}

/// A fresh open can checkpoint new annotations immediately. A recovered
/// draft needs its original working baseline before we can replace it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Baseline {
    Fresh,
    Recovering,
    Ready,
}

/// How a byte-changing step affected page order: OCR and Text Review Apply keep every page where
/// it is, while page operations carry their page-identity delta.
#[derive(Clone)]
enum PageChange {
    SameOrder,
    Moved(Arc<crate::history::pages::PageMap>, Option<u64>),
}

/// The exact in-memory label state a preview was shaped (or refused) for. Unlike PDF round-trip
/// dirty checks, previews live strictly in memory, so any edit invalidates a stale preview and an
/// undo back to the exact state reuses it.
#[derive(Clone)]
enum Shaped {
    Ready(crate::history::semantic::Snapshot),
    Refused(crate::history::semantic::Snapshot),
}

impl Shaped {
    fn ready_for(&self, entity: &Entity) -> bool {
        matches!(self, Self::Ready(snapshot) if snapshot.matches_entity(entity))
    }

    fn refused_for(&self, entity: &Entity) -> bool {
        matches!(self, Self::Refused(snapshot) if snapshot.matches_entity(entity))
    }
}

/// The store's one authority snapshot. The UI can retain these values without taking its lock.
pub(crate) struct DocumentProjection {
    pub destination: PathBuf,
    pub published_destination: bool,
    pub directory: Option<String>,
    pub requires_save_as: bool,
    /// The bytes come from a damaged destination and may lack pages it still holds.
    pub pages_missing: bool,
    pub working: Option<store::lease::ReadLease>,
    /// The version of the destination's file these edits were made on.
    pub(crate) version: Option<String>,
}

/// What the document said (`PilotEdit::content`) before and after one operation's own commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Committed {
    pub before: u64,
    pub after: u64,
}

/// Where the step that commits an operation records its change, for whoever asked for it.
pub type Commit = Arc<std::sync::OnceLock<Committed>>;

#[derive(Clone)]
pub struct PilotEdit {
    /// The file as opened, until the document has a store directory with a destination.
    source: PathBuf,
    /// One directory per document, behind a lock: every call on it takes `&mut`.
    document: Arc<Slot>,
    /// Shared, so that the many readers and the worker that stores the drafts copy nothing.
    history: Arc<DocumentHistory>,
    /// An interrupted Save can leave the sole copy of the edits in the
    /// working bytes, with no annotation commands left to replay.
    unpublished: bool,
    /// Display previews of FreeText notes by annotation id; the saved note is generated from its text.
    appearances: HashMap<String, Arc<Appearance>>,
    /// The exact label state each preview was shaped (or refused) for: a label changed since shows
    /// no stale preview, and an undo back to that state shows it again.
    shaped: HashMap<String, Shaped>,
    /// Bumped by every change to the history: the drafts a crash checkpoint holds name it.
    generation: u64,
    /// The steps of `generation` that left the content alone: a read of what the file holds, a Save.
    kept: u64,
    baseline: Baseline,
    /// Bumped when a file entry changes which bytes are current: the views read them again (M20).
    bytes: u64,
    /// A page operation runs: editing waits for its result (M18).
    paging: bool,
    /// How many pages the Assistant took out since the last Save, for the next write of the drafts.
    removed_by_assistant: u32,
    /// How the change that made `bytes` current affected page order.
    moved: Option<(u64, PageChange)>,
    /// Recovered work that waits for the read of the bytes.
    late: Vec<late_edits::LateEdit>,
    /// Something of the recovered drafts was not understood, so the bytes can hold an earlier state of it.
    is_partly_recovered: bool,
    /// The title a bookmark without one is written with, in the reader's language (M18).
    untitled: Arc<str>,
    /// Author name stamped on newly created annotations (`authorName`, W25).
    author: Option<String>,
    /// Test-only: completes `SaveTicket::run` in-process as published without spawning `evb-engine`.
    #[cfg(test)]
    fake_publish: Option<fn() -> Saved>,
}

/// A FreeText note checked by the engine off the UI thread, before it joins the history.
pub struct PreparedNote {
    document: Arc<Slot>,
    byte_revision: u64,
    entity: Entity,
    style: serde_json::Map<String, Value>,
    /// The box the field opened on, if a grip or the shaper changed it.
    rect_before: Option<geometry::Rect>,
    appearance: Arc<Appearance>,
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the preview PDF the process tests inspect")
    )]
    bytes: Vec<u8>,
}

/// A command on the current annotation selection. Movement is in each
/// page's own marker space, so keyboard nudges can differ across pages.
pub(crate) enum AnnotationEdit<'a> {
    Move(f64, f64),
    Color(&'a str),
    Style(&'a str, &'a Value),
    Turn(&'a [PageBox], f64),
    Delete,
}

static NEXT_SAVE_AS_OPTIMIZE_ID: AtomicU64 = AtomicU64::new(1);

const SAVE_AS_OPT_IDLE: u8 = 0;
const SAVE_AS_OPT_ACTIVE: u8 = 1;
const SAVE_AS_OPT_SKIPPED: u8 = 2;
const SAVE_AS_OPT_ADOPTED: u8 = 3;
const SAVE_AS_OPT_FINISHED: u8 = 4;

/// Coordinates an in-flight Save As lossless optimization with the UI so a
/// slow optimization can show progress and be skipped without aborting Save As.
/// Uses one atomic state machine so Skip wins strictly until candidate adoption,
/// and adoption wins thereafter.
pub struct SaveAsOptimize {
    id: u64,
    state: AtomicU8,
    notify: futures::channel::mpsc::UnboundedSender<()>,
}

impl SaveAsOptimize {
    pub fn new() -> (Arc<Self>, futures::channel::mpsc::UnboundedReceiver<()>) {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        (
            Arc::new(Self {
                id: NEXT_SAVE_AS_OPTIMIZE_ID.fetch_add(1, Ordering::Relaxed),
                state: AtomicU8::new(SAVE_AS_OPT_IDLE),
                notify: tx,
            }),
            rx,
        )
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_active(&self) -> bool {
        self.state.load(Ordering::Acquire) == SAVE_AS_OPT_ACTIVE
    }

    pub fn is_skipped(&self) -> bool {
        self.state.load(Ordering::Acquire) == SAVE_AS_OPT_SKIPPED
    }

    #[cfg(test)]
    pub fn is_adopted(&self) -> bool {
        self.state.load(Ordering::Acquire) == SAVE_AS_OPT_ADOPTED
    }

    /// Requests Skip for this run. Returns `true` if Skip won (or had already
    /// won), and `false` once candidate adoption or run completion already won.
    pub fn skip(&self) -> bool {
        match self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                matches!(state, SAVE_AS_OPT_IDLE | SAVE_AS_OPT_ACTIVE)
                    .then_some(SAVE_AS_OPT_SKIPPED)
            }) {
            Ok(previous) => {
                if previous == SAVE_AS_OPT_ACTIVE {
                    self.ping();
                }
                true
            }
            Err(state) => state == SAVE_AS_OPT_SKIPPED,
        }
    }

    fn enter(&self) -> bool {
        if self
            .state
            .compare_exchange(
                SAVE_AS_OPT_IDLE,
                SAVE_AS_OPT_ACTIVE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.ping();
            true
        } else {
            false
        }
    }

    /// Atomically commits adoption of the verified candidate. Returns `false`
    /// if Skip already won, in which case the candidate must be discarded.
    fn try_adopt(&self) -> bool {
        if self
            .state
            .compare_exchange(
                SAVE_AS_OPT_ACTIVE,
                SAVE_AS_OPT_ADOPTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.ping();
            true
        } else {
            false
        }
    }

    fn leave(&self) {
        if self
            .state
            .compare_exchange(
                SAVE_AS_OPT_ACTIVE,
                SAVE_AS_OPT_FINISHED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.ping();
        }
    }

    fn ping(&self) {
        let _ = self.notify.unbounded_send(());
    }

    #[cfg(test)]
    pub(crate) fn enter_for_test(&self) -> bool {
        self.enter()
    }

    #[cfg(test)]
    pub(crate) fn try_adopt_for_test(&self) -> bool {
        self.try_adopt()
    }

    #[cfg(test)]
    pub(crate) fn leave_for_test(&self) {
        self.leave()
    }
}

struct SaveAsOptimizeGuard<'a>(&'a SaveAsOptimize);

impl Drop for SaveAsOptimizeGuard<'_> {
    fn drop(&mut self) {
        self.0.leave();
    }
}

/// A Save frozen on the UI thread (S1); `run` does the writing on a worker. Edits made meanwhile, in this
/// view or a linked one, get later revisions and stay unsaved when `finish_save` settles it.
pub struct SaveTicket {
    source: PathBuf,
    revision: String,
    document: Arc<Slot>,
    save_as: Option<PathBuf>,
    save_as_expected: Expected,
    pending: PendingSave,
    deletes: Vec<Removal>,
    /// The saved pictures among them, which Undo can bring back.
    pictures: Vec<SavedPicture>,
    written: Vec<Entity>,
    /// The metadata parts the working bytes lack (M18).
    metadata: serde_json::Map<String, Value>,
    during: DuringSave,
    pages: Arc<[PageBox]>,
    /// Repair PDF and Save (M18): the bytes are rebuilt and validated before they publish.
    repair: bool,
    /// W25 `optimizePdfOnSaveAs`: run lossless Save As rewrite when true.
    optimize_lossless: bool,
    /// Optional UI progress/skip coordination for a Save As optimization.
    optimize_control: Option<Arc<SaveAsOptimize>>,
    #[cfg(test)]
    fake_publish: Option<fn() -> Saved>,
}

/// A saved annotation a Save deletes, found again in the bytes by `/NM`, else by its bound object.
#[derive(Clone)]
struct Removal {
    identity: Identity,
    pdf_ref: Option<String>,
}

/// What a publication itself knows of the file it wrote. Another program can write the file right
/// after it, so nothing here is read from the destination again.
#[derive(Clone, Debug, Default)]
pub struct Receipt {
    /// The store's witness; empty where it gave none, which no file matches.
    pub witness: String,
    /// The SHA-256 of the published bytes.
    pub sha256: Option<String>,
}

/// A picture only the file holds.
struct SavedPicture {
    id: String,
    object: (u64, u64),
}

enum Outcome {
    Published(Vec<Binding>, Receipt),
    Working(Vec<Binding>),
    Unwritten,
}

pub struct SaveDone {
    pending: PendingSave,
    /// The bytes the settled history will describe, if the save committed work.
    history_revision: Option<u64>,
    outcome: Outcome,
    result: Result<Saved, Error>,
    /// The pixels of the deleted pictures, for Undo.
    kept_pictures: Vec<(String, Arc<str>)>,
    /// What this save, or settling a prior interrupted publish, kept beside a destination, so the UI
    /// can persist and display kept-original notices (ED-24).
    pub kept_originals: Vec<KeptOriginal>,
    /// The copy of changes that never came back, on the first Save since.
    pub left_out: Option<PathBuf>,
}

/// Also marks the document, so that its next Save names the copy.
fn keep_draft_copy(store: &Store, directory: &DocumentDirectory) -> Result<(), String> {
    let Some(name) = directory.snapshot().drafts.as_deref() else {
        return Ok(());
    };
    store::installed::left_out::keep_changes(
        store.root(),
        directory.id(),
        name,
        &directory.path(name),
    )
    .map(drop)
    .map_err(|error| format!("the unsaved changes cannot be kept: {error}"))
}

/// The Save is about to replace the drafts without the notes `outgrown`, which grew too long for a draft. Of
/// those one can hold an earlier text, a copy stays, and the reader is told of it.
fn keep_outgrown(slot: &Slot, directory: &DocumentDirectory, outgrown: &[String]) {
    let Some(store) = slot.store.as_ref().filter(|_| !outgrown.is_empty()) else {
        return;
    };
    let kept = directory.next_drafts().and_then(|name| {
        let Some(name) = name else { return Ok(()) };
        let path = directory.path(&name);
        let record = crate::bounded_json::from_slice(&std::fs::read(&path)?)?;
        if recovery::holds_note(&record, outgrown) {
            store::installed::left_out::keep_changes(store.root(), directory.id(), &name, &path)?;
        }
        Ok(())
    });
    if let Err(error) = kept {
        // The editor still has the whole text, so the Save goes on.
        log::warn!("Cannot keep the earlier text of a note that is too long: {error}");
    }
}

impl SaveDone {
    /// The receipt of the file this save published, if it published one.
    pub fn take_receipt(&mut self) -> Option<Receipt> {
        match &mut self.outcome {
            Outcome::Published(_, receipt) => Some(std::mem::take(receipt)),
            Outcome::Working(_) | Outcome::Unwritten => None,
        }
    }
}

/// A note being written that has not been added yet, kept with the drafts for a crash (P11).
#[derive(Clone, Debug)]
pub struct NoteDraft {
    // The entity is only a proposal until the user accepts the field.
    // Its identity and appearance survive typing, transfer and recovery.
    base: Arc<Entity>,
    // The history held this annotation, so its absence there means it was removed.
    existing: bool,
    // Only the properties changed in this editor join the text command.
    style: serde_json::Map<String, Value>,
    generation: u64,
    // Where a click placed a text box. It widens from there with its text until the user chooses
    // a size. Saving writes the grown box into `base` meanwhile.
    grows: Option<geometry::Rect>,
    /// True for a draft decoded from crash recovery until reconciled with the file read (Border 2).
    recovered: bool,
    /// Style keys populated from legacy fallback without `DRAFT_STYLE` (cleared on reconciliation or edit).
    recovered_style_keys: BTreeSet<String>,
    /// Entity fields named in `changedFields` by the recovery envelope (preserved during Border 2 reconciliation).
    recovered_changed_fields: BTreeSet<String>,
    pub text: String,
}

impl PartialEq for NoteDraft {
    fn eq(&self, other: &Self) -> bool {
        self.base == other.base
            && self.existing == other.existing
            && self.style == other.style
            && self.generation == other.generation
            && self.grows == other.grows
            && self.text == other.text
    }
}

impl NoteDraft {
    pub fn new(
        page_index: u32,
        page: PageBox,
        rect: [f64; 4],
        font_size: f64,
    ) -> Result<Self, Error> {
        Ok(Self::label(
            page_index,
            geometry::Rect::from_pdf(page, rect)?,
            font_size,
            0,
        ))
    }

    pub(crate) fn label(
        page_index: u32,
        rect: geometry::Rect,
        font_size: f64,
        rotation: u16,
    ) -> Self {
        Self {
            base: Arc::new(entity(
                Kind::TextBox,
                page_index,
                None,
                json!({
                    "text": "", "rect": rect,
                    "fontSize": font_size, "color": "#111827", "rotation": rotation,
                }),
            )),
            generation: 0,
            grows: None,
            style: Default::default(),
            recovered: false,
            existing: false,
            recovered_style_keys: BTreeSet::new(),
            recovered_changed_fields: BTreeSet::new(),
            text: String::new(),
        }
    }

    /// The label's text in `color`.
    pub fn colored(mut self, color: &str) -> Self {
        self.set_color(color);
        self
    }

    /// Updates this draft's annotation colour in place (for live inspector recolouring).
    pub(crate) fn set_color(&mut self, color: &str) {
        Arc::make_mut(&mut self.base).fields["color"] = json!(color);
    }

    /// Sets the author name on a new note or text-box draft (W25).
    pub fn authored(mut self, author: Option<String>) -> Self {
        Arc::make_mut(&mut self.base).author = author;
        self
    }

    /// Where the box starts while its size still comes from the text.
    pub(crate) fn grows(&self) -> Option<geometry::Rect> {
        self.grows
    }

    pub(crate) fn grow_from(&mut self, placed: Option<geometry::Rect>) {
        self.grows = placed;
    }

    pub(crate) fn set_box_rect(&mut self, rect: geometry::Rect) {
        Arc::make_mut(&mut self.base).fields["rect"] = json!(rect);
    }

    pub(crate) fn label_field(&self, key: &str) -> Option<&Value> {
        self.style.get(key).or_else(|| self.base.fields.get(key))
    }

    pub(crate) fn restyle_label(&mut self, key: &str, value: Value) {
        self.recovered_style_keys.remove(key);
        if !crate::history::semantic::same_field(
            self.base.kind,
            key,
            self.base.fields.get(key),
            Some(&value),
        ) {
            self.style.insert(key.into(), value);
        } else {
            self.style.remove(key);
        }
    }

    pub(crate) fn is_recovered(&self) -> bool {
        self.recovered
    }

    /// Border 2: reconciles a crash-recovered draft against the file's entity on `page`.
    /// Numeric fields on `base` matching the file within `page`'s rounding adopt the file's
    /// values, and recovered `style` entries matching the file within rounding are dropped.
    pub(crate) fn reconcile_with_file(&mut self, file: &Entity, page: PageBox) {
        if self.base.identity.id != file.identity.id
            || self.base.kind != file.kind
            || self.base.page_index != file.page_index
        {
            return;
        }
        let rounding = Some(crate::history::semantic::PageRounding::for_page(page));
        let mut adopted = crate::history::semantic::adopt_file_fields_matching(
            &self.base,
            file,
            rounding,
            |key| !self.recovered_changed_fields.contains(key),
        );
        adopted.deleted = file.deleted;
        self.base = Arc::new(adopted);
        let kind = file.kind;
        self.style.retain(|key, value| {
            !(self.recovered_style_keys.contains(key)
                && crate::history::semantic::same_field_within(
                    kind,
                    key,
                    file.fields.get(key),
                    Some(value),
                    rounding,
                ))
        });
        self.recovered = false;
        self.recovered_style_keys.clear();
        self.recovered_changed_fields.clear();
    }

    pub(crate) fn style_snapshot(&self) -> serde_json::Map<String, Value> {
        self.style.clone()
    }

    /// Updates the draft's baseline after an in-session Save while keeping the
    /// note or label open. Style entries that changed while a worker ran stay pending.
    pub(crate) fn sync_committed(
        &mut self,
        committed: &Entity,
        committed_style: &serde_json::Map<String, Value>,
    ) {
        self.existing = true;
        self.base = Arc::new(committed.clone());
        self.style.retain(|key, value| {
            !committed_style.get(key).is_some_and(|committed_value| {
                crate::history::semantic::same_field(
                    self.base.kind,
                    key,
                    Some(committed_value),
                    Some(value),
                )
            })
        });
    }

    /// Replaces the draft's baseline with `entity` when an unchanged card follows
    /// an external edit, undo/redo, or page move.
    pub(crate) fn follow_entity(&mut self, entity: &Entity) {
        self.existing = true;
        self.base = Arc::new(entity.clone());
        self.style.clear();
    }

    /// Updates the page index of a draft following a `PageMap` delta.
    pub(crate) fn set_page_index(&mut self, page_index: u32) {
        Arc::make_mut(&mut self.base).page_index = page_index;
    }

    #[cfg(test)]
    pub(crate) fn style_changed(&self, saved: &Entity) -> bool {
        self.style.iter().any(|(key, value)| {
            !crate::history::semantic::same_field(
                saved.kind,
                key,
                saved.fields.get(key),
                Some(value),
            )
        })
    }

    /// Whether anything here was changed by hand, also an emptied label that would not be saved.
    pub(crate) fn touched(&self) -> bool {
        !self.style.is_empty()
            || Self::editing(&self.base).is_none_or(|original| original.text != self.text)
    }

    /// Whether a crash must not lose this editor: also an emptied label, for its style. A label that
    /// was only placed holds nothing of the reader's.
    pub(crate) fn worth_recovering(&self) -> bool {
        self.has_local_changes() || !self.style.is_empty() || (self.existing && self.touched())
    }

    /// Whether this draft has uncommitted local edits relative to its own
    /// `base` snapshot (text, style, or place), independent of external changes
    /// made to the shared document elsewhere.
    pub(crate) fn has_local_changes(&self) -> bool {
        // A recovered detached editor must not be dismissed as unchanged.
        if self.base.deleted {
            return true;
        }
        let base_text = Self::editing(&self.base)
            .map(|original| original.text)
            .unwrap_or_default();
        if !self.sticky_note() && self.text.trim().is_empty() {
            return false;
        }
        if base_text.is_empty() && self.style.is_empty() && self.text.trim().is_empty() {
            return false;
        }
        !self.style.is_empty() || self.text != base_text
    }

    /// A sticky note placed with its icon's top left at PDF point `at` of `page`, in `color`.
    pub fn sticky(
        page_index: u32,
        page: PageBox,
        at: [f64; 2],
        color: &str,
    ) -> Result<Self, Error> {
        // The writer draws a 20-point icon: its middle is the clicked place, kept on the page.
        let size = 20. / page.user_unit;
        let [left, bottom, right, top] = page.view_box;
        let x = (at[0] - size / 2.).clamp(left, (right - size).max(left));
        let y = (at[1] + size / 2.).clamp((bottom + size).min(top), top);
        let rect = [x, (y - size).max(bottom), (x + size).min(right), y];
        Ok(Self {
            base: Arc::new(entity(
                Kind::Note,
                page_index,
                None,
                json!({
                    "contents": "", "position": geometry::Rect::from_pdf(page, rect)?,
                    "color": color, "open": false,
                }),
            )),
            generation: 0,
            grows: None,
            style: Default::default(),
            recovered: false,
            existing: false,
            recovered_style_keys: BTreeSet::new(),
            recovered_changed_fields: BTreeSet::new(),
            text: String::new(),
        })
    }

    /// Open a saved or pending note, markup comment or label for editing.
    pub fn editing(entity: &Entity) -> Option<Self> {
        let key = match entity.kind {
            Kind::TextBox if entity.fields.get("readOnly") != Some(&Value::Bool(true)) => "text",
            Kind::Note | Kind::TextMarkup => "contents",
            _ => return None,
        };
        Some(Self {
            text: entity.fields.get(key)?.as_str()?.to_owned(),
            base: Arc::new(entity.clone()),
            style: Default::default(),
            generation: 0,
            grows: None,
            recovered: false,
            existing: true,
            recovered_style_keys: BTreeSet::new(),
            recovered_changed_fields: BTreeSet::new(),
        })
    }

    /// Sticky notes and comments on markup both write /Contents directly.
    pub fn sticky_note(&self) -> bool {
        matches!(self.base.kind, Kind::Note | Kind::TextMarkup)
    }

    pub fn markup_comment(&self) -> bool {
        self.base.kind == Kind::TextMarkup
    }

    pub(crate) fn marker(&self) -> Option<geometry::Rect> {
        if let Some(rect) = self.style.get("rect") {
            return serde_json::from_value(rect.clone()).ok();
        }
        kinds::bounds(&self.base)
    }

    pub(crate) fn annotation(&self) -> &Entity {
        &self.base
    }

    pub fn page(&self) -> usize {
        self.base.page_index as usize + 1
    }

    /// The annotation the draft adds or edits.
    pub fn id(&self) -> &str {
        &self.base.identity.id
    }
}

/// Shown and never changed: its file or its look does not allow it.
pub(crate) fn locked(entity: &Entity) -> bool {
    entity.fields.get("readOnly") == Some(&Value::Bool(true))
}

/// Compositions belong to the stable tab, including through a transfer.
pub type NoteDrafts = std::collections::BTreeMap<String, NoteDraft>;

fn history_revision(directory: &DocumentDirectory) -> u64 {
    directory.snapshot().current.as_ref().map_or(1, |r| r.id)
}

fn ensure_directory<'a>(
    slot: &'a mut Option<DocumentDirectory>,
    document: &Slot,
    source: &Path,
    revision: &str,
) -> Result<&'a mut DocumentDirectory, Error> {
    if slot.is_none() {
        let store = document
            .store
            .as_ref()
            .ok_or_else(|| Error::new("store", "No document store for this session"))?;
        let name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".into());
        let moved = matches!(std::fs::metadata(source), Err(error) if error.kind() == std::io::ErrorKind::NotFound);
        // A second view opened after the replacement names the new file, not the one the edits are on.
        let other = !moved
            && (engine::file_revision(source)? != revision
                || document.opened.as_ref().is_some_and(|file| {
                    engine::handle_revision(&file.lock().unwrap())
                        .is_ok_and(|opened| opened != revision)
                }))
            && document.unchanged(source).is_none();
        let created = if moved || other {
            // The file was moved, deleted or replaced after it opened: its bytes are still the open
            // handle's, and the edits go on a copy of them. A replaced file stays the destination, so
            // Save finds the conflict; without a file Save asks for Save As.
            let mut opened = document.opened_bytes()?;
            let destination = other
                .then(|| store::fsio::resolve_destination(source))
                .transpose()?
                .map(|path| path.to_string_lossy().into_owned());
            document.replaced.store(true, Ordering::Relaxed);
            let mut copy = |out: &mut File| std::io::copy(&mut *opened, out).map(drop);
            DocumentDirectory::create(
                store,
                Name::File(&name),
                None,
                Init::Source {
                    source: Source::Writer(&mut copy),
                    imported: other,
                    open_only: !other,
                    destination,
                },
            )
        } else {
            DocumentDirectory::create(store, Name::File(&name), None, Init::Destination(source))
                .map(|mut directory| {
                    // At once where that is free; `keep_copy` handles the other disks.
                    if directory.clone_destination().is_err() {
                        document.describe_known(&mut directory);
                    }
                    directory
                })
        };
        *slot = Some(created.map_err(store_error)?);
    }
    Ok(slot.as_mut().unwrap())
}

impl PilotEdit {
    pub fn new(source: PathBuf, store: Option<Store>) -> Self {
        let opened = File::open(&source).ok();
        Self::with_opened(source, store, opened)
    }

    fn with_opened(source: PathBuf, store: Option<Store>, opened: Option<File>) -> Self {
        Self {
            source,
            document: Arc::new(Slot {
                fact: opened
                    .as_ref()
                    .and_then(|file| store::witness::metadata_fact(file).ok()),
                content: Default::default(),
                sample: Default::default(),
                revision_bytes: Default::default(),
                changed_since_crash: false,
                on_earlier_version: false,
                replaced: Default::default(),
                disproved: Default::default(),
                copied: Default::default(),
                uncertain: Default::default(),
                unplaced: Default::default(),
                opened: opened.map(Mutex::new),
                originals: Default::default(),
                store,
                directory: Mutex::new(None),
            }),
            history: Arc::default(),
            unpublished: false,
            appearances: HashMap::new(),
            shaped: HashMap::new(),
            generation: 0,
            kept: 0,
            baseline: Baseline::Fresh,
            bytes: 0,
            paging: false,
            removed_by_assistant: 0,
            moved: None,
            late: Vec::new(),
            is_partly_recovered: false,
            untitled: Arc::from("Untitled Bookmark"),
            author: None,
            #[cfg(test)]
            fake_publish: None,
        }
    }

    /// Reads the opened file of up to `limit` bytes once, so that later a touched file is known from a
    /// rewritten one. Reads the whole file: call it on a worker.
    pub fn remember_content(&self, limit: u64) {
        let slot = &self.document;
        if slot.content.get().is_some() || slot.fact.is_none() {
            return;
        }
        // Its own handle: a Save may need the cursor of the other one meanwhile.
        let Ok(mut file) = File::open(&self.source) else {
            return;
        };
        let same = |file: &File| store::witness::metadata_fact(file).ok() == slot.fact;
        if same(&file)
            && file
                .metadata()
                .is_ok_and(|metadata| metadata.len() <= limit)
            && let Ok(content) = content(&mut file)
            && same(&file)
        {
            let _ = slot.content.set(content);
        }
    }

    /// Reads a sample of the opened file above `limit` bytes, which `remember_content` leaves out. Call it
    /// on a worker.
    pub fn remember_sample(&self, limit: u64) {
        let slot = &self.document;
        let same = || store::witness::path_fact(&self.source).ok().flatten() == slot.fact;
        if std::fs::metadata(&self.source).is_ok_and(|file| file.len() > limit)
            && same()
            && let Ok(sample) = sample(&self.source)
            && same()
        {
            let _ = slot.sample.set(sample);
        }
    }

    /// What was read of the file as it opened, if that was `version`.
    pub fn opened_content(&self, version: &str) -> Option<OpenedContent> {
        // The metadata fact leads each kind of version.
        let slot = &self.document;
        (slot.fact.as_deref()? == version.split(' ').next()?)
            .then(|| {
                let whole = slot.content.get().cloned().map(OpenedContent::Whole);
                whole.or_else(|| slot.sample.get().cloned().map(OpenedContent::Sample))
            })
            .flatten()
    }

    /// Reads the SHA-256 of the file as it opened, if that was the version `revision`, also after a Save
    /// put another one in its place. Reads the whole file: call it on a worker.
    pub fn opened_sha256(&self) -> impl Fn(&str) -> Option<String> + Send + use<> {
        // Not the history, which the next edit would have to copy.
        let document = self.document.clone();
        move |revision| {
            let mut opened = document.opened_bytes().ok()?;
            let is_version = engine::handle_revision(&opened).ok()? == revision;
            is_version.then(|| crate::preview_cache::hash_reader(&mut *opened).ok())?
        }
    }

    /// Keeps the opened bytes with the first stored edits: they tell a file another program only touched
    /// from one it changed, and after a crash the edits still have their pages. Where no copy can be, the
    /// directory describes the opened version instead. Copies or reads the whole file where the disk
    /// cannot share it: call it on a worker.
    pub fn keep_copy(mut self) {
        // The copy can take long: the next edit need not copy the history for it.
        self.history = Arc::default();
        let source = self.source.clone();
        self.keep_copy_with(store::leaves_room, recovery::pages(&source));
    }

    fn keep_copy_with(&self, room: fn(&Path, u64) -> bool, page: impl Fn(u32) -> Option<PageBox>) {
        let slot = &self.document;
        // The next start would take a file that nobody compared for the opened one.
        if slot.changed_since_crash {
            return;
        }
        let copied = || {
            let directory = slot.directory.lock().unwrap();
            directory
                .as_ref()
                .is_none_or(|directory| directory.snapshot().current.is_some())
        };
        if copied() || slot.copied.swap(true, Ordering::Relaxed) {
            return;
        }
        if let Err(error) = slot.keep_copy(room) {
            stderr_line!("evb-viewer-next: no private copy of the open file: {error}");
        }
        if copied() {
            return;
        }
        self.remember_content(u64::MAX);
        let Some(content) = slot.content.get() else {
            return;
        };
        // The pages are read from the path. Another file there, even of the same size and time, has other ones.
        let is_opened = || {
            slot.fact.is_some()
                && store::witness::path_fact(&self.source).ok().flatten() == slot.fact
        };
        let described = is_opened()
            .then(|| page_fingerprint(page, u32::MAX))
            .flatten()
            .map(|pages| (pages, page_marks(&self.source)))
            .filter(|_| is_opened());
        let (pages, marks) = described.unzip();
        if let Some(directory) = slot.directory.lock().unwrap().as_mut()
            && directory.snapshot().current.is_none()
            && let Err(error) =
                directory.describe_opened(content, pages.as_deref(), marks.flatten().as_deref())
        {
            stderr_line!("evb-viewer-next: cannot describe the open file: {error}");
        }
    }

    #[cfg(test)]
    pub(crate) fn set_fake_publish_for_test(&mut self) {
        self.fake_publish_as_for_test(|| Saved::Done);
    }

    #[cfg(test)]
    pub(crate) fn fake_publish_as_for_test(&mut self, saved: fn() -> Saved) {
        self.fake_publish = Some(saved);
    }

    /// Sets the author name stamped on annotations created through this snapshot (W25).
    pub fn set_author(&mut self, author: Option<String>) {
        self.author = author;
    }

    /// Reads the annotations the bytes at `path` hold; runs the engine, so call it on a worker.
    #[allow(dead_code)]
    pub fn read_annotations(path: &Path) -> Result<Vec<Entity>, Error> {
        kinds::read(path, &Stop::default())
    }

    /// Applying edits and page operations require the inventory of the original bytes.
    pub fn ready(&self) -> bool {
        self.baseline == Baseline::Ready
    }

    /// The working bytes can be published as they are if the reader failed, and annotations that are in no
    /// file yet are appended under names of their own. Any other edit names an object of the file, which only
    /// the read confirms.
    pub fn needs_import_for_save(&self) -> bool {
        !self.ready() && (self.recovering_drafts() || (self.history.pending() && !self.only_adds()))
    }

    fn only_adds(&self) -> bool {
        self.history.metadata().unsaved().is_empty()
            && self.history.pending_plan().expected.iter().all(|entity| {
                !entity.deleted
                    && entity.identity.pdf_ref.is_none()
                    && entity.saved_object().is_none()
            })
    }

    /// The file's annotations cannot be read. Recovered work that only adds some goes on without them, as new
    /// work does: it could not be saved at all otherwise.
    pub fn go_on_without_read(&mut self) {
        if self.recovering_drafts()
            && self.only_adds()
            && self.late.is_empty()
            && !self.is_partly_recovered
        {
            self.baseline = Baseline::Fresh;
        }
    }

    pub fn recovering_drafts(&self) -> bool {
        self.baseline == Baseline::Recovering
    }

    /// New annotations have their own identities and can join the history
    /// before the first read. A page operation replaces the current pages.
    pub fn can_annotate(&self) -> bool {
        !self.paging
    }

    /// Takes the read of the bytes at byte revision `revision`: their annotations become the saved baseline
    /// (only the working one while the working bytes hold unpublished edits). Recovered edits keep their
    /// fields and bind to the object the read reports for their identity.
    #[cfg(test)]
    pub fn import(&mut self, entities: Vec<Entity>, revision: &str) -> Result<(), Error> {
        self.import_with_pages(entities, revision, &[])
    }

    /// As `import`, using `pages` for PDF-rounding reconciliation at the file border (Borders 1 & 2).
    pub fn import_with_pages(
        &mut self,
        entities: Vec<Entity>,
        revision: &str,
        pages: &[PageBox],
    ) -> Result<(), Error> {
        let recovering = self.recovering_drafts();
        self.remember_labels(&entities);
        Arc::make_mut(&mut self.history)
            .read(
                entities,
                self.unpublished,
                Some(revision.to_owned()),
                pages,
                recovering,
            )
            .map_err(|error| Error::new("history", error))?;
        self.baseline = Baseline::Ready;
        self.content_kept();
        self.apply_late_edits();
        Ok(())
    }

    /// Border 2: reconciles one crash-recovered note draft against the live file read on `page`.
    pub(crate) fn reconcile_recovered_note(&self, draft: &mut NoteDraft, page: PageBox) {
        if !draft.is_recovered() {
            return;
        }
        if let Some(current) = self.get(draft.id()) {
            draft.reconcile_with_file(current, page);
        }
    }

    /// Border 2: reconciles every crash-recovered note draft against the live file read.
    pub(crate) fn reconcile_recovered_notes(&self, notes: &mut NoteDrafts, pages: &[PageBox]) {
        for draft in notes.values_mut() {
            if let Some(&page) = pages.get(draft.annotation().page_index as usize) {
                self.reconcile_recovered_note(draft, page);
            }
        }
    }

    /// A document reopened from its store directory after a crash: recovery has run, and its drafts come
    /// back into the history once (no double replay). The note being written, if any, is returned.
    pub fn recover(
        source: PathBuf,
        store: &Store,
        mut directory: DocumentDirectory,
        tab: &str,
        page: impl Fn(u32) -> Option<PageBox>,
    ) -> Result<(Self, NoteDrafts), Unrecovered> {
        let mut edits = if directory.snapshot().destination.is_some() {
            Self::new(source, Some(store.clone()))
        } else {
            // A generated document's proposed filename does not name its opened bytes.
            Self::with_opened(source, Some(store.clone()), None)
        };
        edits.unpublished = directory.snapshot().needs_publication();
        let slot = Arc::get_mut(&mut edits.document).expect("new edits have one owner");
        // Only what was known before the crash can tell that the file is still the one the edits were made
        // on. The bytes read now would always agree with themselves.
        let (now, lasting) = directory.judge_destination_to_show().map_or_else(
            |error| (Err(error), None),
            |(now, lasting)| (Ok(now), lasting),
        );
        let opened = match &now {
            Ok(Destination::Same(fact)) if slot.fact.as_ref() == Some(fact) => {
                let is_named =
                    store::witness::same(directory.snapshot().baseline.as_deref(), Some(fact));
                // Under a note, the next start need not read the file.
                (is_named && lasting.is_none())
                    || directory
                        .rebaseline_seen(fact.clone(), lasting)
                        .inspect_err(|error| log::warn!("Could not name a touched file: {error}"))
                        .is_ok()
                    || is_named
            }
            Ok(Destination::Other) => {
                *slot.disproved.get_mut() = true;
                false
            }
            Ok(_) => false,
            Err(error) => {
                log::warn!("Could not compare a recovered document's file: {error}");
                *slot.disproved.get_mut() = true;
                false
            }
        };
        let on_the_file = !opened
            && directory.snapshot().destination.is_some()
            && directory.snapshot().current.is_none();
        // Without a look at the file nothing tells which one a view opens later.
        let unseen = on_the_file && slot.fact.is_none();
        slot.changed_since_crash = on_the_file && !unseen;
        if !opened && !slot.changed_since_crash {
            // The store has the version the edits are on. What was opened now is not that one.
            slot.fact = None;
        }
        slot.on_earlier_version = directory.snapshot().current.is_some()
            && directory.snapshot().pending_publish.is_none()
            && matches!(now, Ok(Destination::Unproven | Destination::Other));
        // The edits stay on the version they were made on when the store has it; a failure here must not
        // lose them.
        if matches!(now, Ok(Destination::Other)) && !slot.changed_since_crash {
            // The file was read just now. What it holds can matter again only under the numbers it had.
            let manifest = directory.snapshot();
            let held = manifest
                .destination
                .as_deref()
                .zip(manifest.baseline.as_deref())
                .is_some_and(|(path, baseline)| {
                    store::witness::holds_version(Path::new(path), baseline)
                });
            *slot.disproved.get_mut() = held;
            *slot.replaced.get_mut() = true;
        } else {
            let _ = slot.destination(&mut directory);
        }
        if slot.changed_since_crash
            && let Some(opened) = directory.snapshot().opened_pages()
        {
            let count = opened
                .split(':')
                .next()
                .and_then(|count| count.parse::<u32>().ok())
                .unwrap_or_default();
            // One page more than it had tells a longer file.
            if page_fingerprint(&page, count + 1).as_deref() != Some(opened) {
                return Err(Unrecovered::OtherPages);
            }
        }
        let mut notes = NoteDrafts::new();
        if let Some(drafts) = directory.drafts().map_err(|error| error.to_string())? {
            if unseen {
                return Err("the file cannot be compared now".into());
            }
            edits.baseline = Baseline::Recovering;
            let recovered = recovery::decode(
                &drafts,
                &directory.path(""),
                directory.snapshot(),
                tab,
                &page,
            )?;
            if edits.document.changed_since_crash
                && !edits_fit(
                    directory.snapshot(),
                    matches!(now, Ok(Destination::Unproven)),
                    &edits.source,
                    &page,
                    &recovered,
                )
            {
                return Err(Unrecovered::OtherPages);
            }
            edits.generation = recovered.generation;
            Arc::make_mut(&mut edits.history).recover(recovered.entities, recovered.changed_fields);
            Arc::make_mut(&mut edits.history).recover_metadata(recovered.metadata);
            notes = recovered.notes;
            edits.late = recovered.late;
            edits.is_partly_recovered = recovered.unread;
            // The next edit replaces the stored draft.
            if recovered.unread {
                keep_draft_copy(store, &directory)?;
            }
        }
        Arc::make_mut(&mut edits.history).set_revision(history_revision(&directory));
        *edits.document.directory.lock().unwrap() = Some(directory);
        Ok((edits, notes))
    }

    /// Whether recovered edits show on a version of the file other than the one they were made on.
    pub fn changed_since_crash(&self) -> bool {
        self.document.changed_since_crash
    }

    /// Whether recovered edits show on the store's copy of their version because the file changed while the
    /// app was away.
    pub fn on_earlier_version(&self) -> bool {
        self.document.on_earlier_version
    }

    /// Generates the display previews recovered notes need; the engine runs, so call it on a worker.
    pub fn regenerate_previews(&mut self, page: impl Fn(u32) -> Option<PageBox>) {
        let notes: Vec<Entity> = self
            .pending()
            .filter(|entity| entity.kind == Kind::TextBox)
            // File-backed recovery labels need the original inventory and
            // reconciled paint fields before a display PDF can be trusted.
            .filter(|entity| !self.recovering_drafts() || entity.identity.pdf_ref.is_none())
            .filter(|entity| self.preview(entity).is_none())
            .filter(|entity| {
                !self
                    .shaped
                    .get(&entity.identity.id)
                    .is_some_and(|shaped| shaped.refused_for(entity))
            })
            .cloned()
            .collect();
        for note in notes {
            let Some(page) = page(note.page_index) else {
                continue;
            };
            let id = note.identity.id.clone();
            let asked = crate::history::semantic::Snapshot::from_entity(&note);
            match preview(&self.document, self.bytes, note, page, false) {
                Ok(prepared) => {
                    self.shaped.insert(id.clone(), Shaped::Ready(asked));
                    self.appearances.insert(id, prepared.appearance);
                }
                Err(error) if error.code == "too-large" => {
                    // Original paint can fit a save but exceed the display PDF limit.
                    self.appearances.remove(&id);
                    self.shaped.insert(id, Shaped::Refused(asked));
                }
                Err(_) => {}
            }
        }
    }

    /// Where the document's bytes are published: the store's destination once it has one.
    #[cfg(test)]
    pub fn source(&self) -> PathBuf {
        self.document
            .directory
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|document| document.state().destination)
            .map_or_else(|| self.source.clone(), PathBuf::from)
    }

    /// The document's store directory, once it has one.
    #[cfg(test)]
    pub fn directory_id(&self) -> Option<String> {
        self.document
            .directory
            .lock()
            .unwrap()
            .as_ref()
            .map(|document| document.id().to_owned())
    }

    pub(crate) fn projection(&self) -> DocumentProjection {
        self.document.projection(&self.source)
    }

    pub(crate) fn shares_store(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.document, &other.document)
    }

    /// Whether a plain Save must ask for a new name: a protected signed original, or no destination.
    #[cfg(test)]
    pub fn needs_save_as(&self) -> bool {
        self.projection().requires_save_as
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Changes only with what the document says: every edit, undo, page operation and OCR moves it, a
    /// Save or a finished read of the file does not.
    pub fn content(&self) -> u64 {
        self.generation - self.kept
    }

    fn content_kept(&mut self) {
        self.generation += 1;
        self.kept += 1;
    }

    /// The working revision, leased for a view, while its destination does not hold those bytes: after a
    /// refused publication, or when another program replaced the file. The view then shows what the next
    /// Save would publish.
    pub fn working(&self) -> Option<store::lease::ReadLease> {
        let document = self.document.directory.lock().unwrap();
        let document = document.as_ref()?;
        self.document.working_lease(document)
    }

    /// Zero-based page. Quads are in PDF user space, TL TR BL BR.
    #[cfg(test)]
    pub fn highlight(
        &mut self,
        page_index: u32,
        page: PageBox,
        quads: &[[f64; 8]],
    ) -> Result<(), Error> {
        self.markup("Highlight", page_index, page, quads, "#ffdf40", 0.5)
            .map(drop)
    }

    /// A text markup of `subtype` (Highlight, Underline, StrikeOut, Squiggly) over the selected `quads`.
    pub fn markup(
        &mut self,
        subtype: &str,
        page_index: u32,
        page: PageBox,
        quads: &[[f64; 8]],
        color: &str,
        opacity: f64,
    ) -> Result<String, Error> {
        if !matches!(
            subtype,
            "Highlight" | "Underline" | "StrikeOut" | "Squiggly"
        ) {
            return Err(Error::new("markup", "Unknown text markup"));
        }
        let (_, lines) = geometry::markers(page, quads)?;
        if lines.len() > kinds::limits::MARKUP_GEOMETRY_ITEMS {
            return Err(Error::new(
                "markup",
                format!(
                    "This highlight covers too many text fragments (maximum {}); split it into smaller highlights.",
                    kinds::limits::MARKUP_GEOMETRY_ITEMS
                ),
            ).with_reason(crate::engine::UserReason::MarkupFragments(kinds::limits::MARKUP_GEOMETRY_ITEMS)));
        }
        if subtype == "Highlight" {
            return self.merged_highlight(page_index, lines, color, opacity);
        }
        self.create(
            Kind::TextMarkup,
            page_index,
            json!({ "subtype": subtype, "quadPoints": lines, "contents": "",
                "color": color, "opacity": opacity }),
        )
    }

    /// One markup per page of a selection, all as one Undo step. A page of which no letter is inside its
    /// visible area gets none. Returns the identity of the first.
    pub fn markup_pages(
        &mut self,
        subtype: &str,
        pages: &[(u32, PageBox, &[[f64; 8]])],
        color: &str,
        opacity: f64,
    ) -> Result<String, Error> {
        let before = self.history.step_key();
        let mut first = None;
        let mut empty = Error::new("selection-empty", "");
        for &(index, page, quads) in pages {
            match self.markup(subtype, index, page, quads, color, opacity) {
                Ok(id) => _ = first.get_or_insert(id),
                Err(error) if error.code == "selection-empty" => empty = error,
                Err(error) => return Err(error),
            }
        }
        Arc::make_mut(&mut self.history).join_steps(before);
        first.ok_or(empty)
    }

    /// A new highlight joins the live highlights of the same page and colour its rectangles overlap,
    /// directly or through one another (`buildHighlightSelectionPlan`): the preferred one takes the
    /// union, which never overlaps itself so its alpha applies once, and the rest are deleted, all as
    /// one undoable command.
    fn merged_highlight(
        &mut self,
        page_index: u32,
        lines: Vec<geometry::Rect>,
        color: &str,
        opacity: f64,
    ) -> Result<String, Error> {
        let same_color = |value: Option<&Value>| {
            value
                .and_then(Value::as_str)
                .is_some_and(|other| other.eq_ignore_ascii_case(color))
        };
        let candidates: Vec<(&Entity, Vec<geometry::Rect>)> = self
            .live()
            .filter(|entity| {
                entity.kind == Kind::TextMarkup
                    && entity.page_index == page_index
                    && entity.fields.get("subtype").and_then(Value::as_str) == Some("Highlight")
                    && same_color(entity.fields.get("color"))
            })
            .filter_map(|entity| {
                let rects: Vec<geometry::Rect> =
                    serde_json::from_value(entity.fields.get("quadPoints")?.clone()).ok()?;
                Some((entity, rects))
            })
            .collect();
        let mut joined = vec![false; candidates.len()];
        let mut frontier = lines.clone();
        while let Some(rect) = frontier.pop() {
            for (index, (_, rects)) in candidates.iter().enumerate() {
                if !joined[index] && rects.iter().any(|other| geometry::overlaps(&rect, other)) {
                    joined[index] = true;
                    frontier.extend(rects.iter().copied());
                }
            }
        }
        let mut connected: Vec<&Entity> = candidates
            .iter()
            .zip(&joined)
            .filter(|(_, joined)| **joined)
            .map(|((entity, _), _)| *entity)
            .collect();
        let union = geometry::union(
            candidates
                .iter()
                .zip(&joined)
                .filter(|(_, joined)| **joined)
                .flat_map(|((_, rects), _)| rects.iter().copied())
                .chain(lines.iter().copied()),
        );
        if connected.is_empty() || union.len() > kinds::limits::MARKUP_GEOMETRY_ITEMS {
            let quad_points = if connected.is_empty() { union } else { lines };
            return self.create(
                Kind::TextMarkup,
                page_index,
                json!({ "subtype": "Highlight", "quadPoints": quad_points, "contents": "",
                    "color": color, "opacity": opacity }),
            );
        }
        // `preferredHighlightIdentity`: a saved one first, then the oldest, then by identity.
        connected.sort_by(|a, b| {
            let persisted = |e: &Entity| e.identity.pdf_ref.is_some() || e.persisted_revision >= 0;
            let created = |e: &Entity| {
                e.fields
                    .get("createdAt")
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::MAX)
            };
            persisted(b)
                .cmp(&persisted(a))
                .then(created(a).cmp(&created(b)))
                .then(a.identity.id.cmp(&b.identity.id))
        });
        // `firstAuthoredText`: the kept highlight takes every different comment, its own first.
        let mut comments: Vec<&str> = Vec::new();
        for entity in &connected {
            let text = entity.fields.get("contents").and_then(Value::as_str);
            comments.extend(text.filter(|text| !text.is_empty() && !comments.contains(text)));
        }
        let contents = comments.join("\n\n");
        let canonical = connected[0].identity.id.clone();
        let mut patch = serde_json::Map::new();
        patch.insert("color".into(), color.into());
        patch.insert("opacity".into(), opacity.into());
        patch.insert("contents".into(), contents.into());
        patch.insert("quadPoints".into(), json!(union));
        if connected.len() == 1 {
            // An unchanged highlight must not register a command and drop Redo.
            self.update(&canonical, patch)?;
            return Ok(canonical);
        }
        let mut edits = vec![(canonical.clone(), patch, false)];
        edits.extend(
            connected[1..]
                .iter()
                .map(|entity| (entity.identity.id.clone(), serde_json::Map::new(), true)),
        );
        Arc::make_mut(&mut self.history)
            .batch(edits, now())
            .map_err(|error| Error::new("history", error))?;
        self.generation += 1;
        Ok(canonical)
    }

    /// Creates an annotation of `kind` with its canonical `fields` and returns its identity. The entry
    /// point of every creation tool.
    pub fn create(&mut self, kind: Kind, page_index: u32, fields: Value) -> Result<String, Error> {
        if !fields.is_object() {
            return Err(Error::new("history", "Annotation fields must be an object"));
        }
        let entity = entity(kind, page_index, self.author.clone(), fields);
        let id = entity.identity.id.clone();
        self.push(entity)?;
        Ok(id)
    }

    /// Changes fields of a live annotation as one undoable command.
    pub fn update(&mut self, id: &str, patch: serde_json::Map<String, Value>) -> Result<(), Error> {
        self.update_session(id, patch, None).map(|_| ())
    }

    pub(crate) fn update_session(
        &mut self,
        id: &str,
        mut patch: serde_json::Map<String, Value>,
        session_key: Option<u64>,
    ) -> Result<Option<u64>, Error> {
        let entity = self.editable_entity(id)?;
        patch.retain(|key, value| {
            !crate::history::semantic::same_field(
                entity.kind,
                key,
                entity.fields.get(key),
                Some(value),
            )
        });
        if !patch.is_empty() {
            let key = Arc::make_mut(&mut self.history)
                .update_coalesced(id, patch, now(), session_key)
                .map_err(|error| Error::new("history", error))?;
            self.generation += 1;
            return Ok(key);
        }
        Ok(session_key)
    }

    /// Moves a live annotation by `dx`, `dy` of its page in marker space. Text markup stays with its text.
    #[cfg(test)]
    pub fn move_by(&mut self, id: &str, dx: f64, dy: f64) -> Result<bool, Error> {
        let entity = self.editable_entity(id)?;
        match kinds::moved(entity, dx, dy) {
            Some(patch) => self.update(id, patch).map(|()| true),
            None => Ok(false),
        }
    }

    /// Resize an annotation with its points as one command.
    #[cfg(test)]
    pub fn resize(&mut self, id: &str, rect: geometry::Rect) -> Result<bool, Error> {
        let entity = self.editable_entity(id)?;
        match kinds::resized(entity, rect) {
            Some(patch) => self.update(id, patch).map(|()| true),
            None => Ok(false),
        }
    }

    /// Recolours a live annotation: a shape's stroke, every other kind's colour.
    pub fn recolor(&mut self, id: &str, color: &str) -> Result<bool, Error> {
        self.change_selection([(id, AnnotationEdit::Color(color))])
    }

    #[cfg(test)]
    pub fn restyle(&mut self, id: &str, key: &str, value: Value) -> Result<bool, Error> {
        self.change_selection([(id, AnnotationEdit::Style(key, &value))])
    }

    /// Check the whole selection before touching history. A mixed set
    /// changes only the members that support the requested property.
    pub(crate) fn change_selection<'a>(
        &mut self,
        edits: impl IntoIterator<Item = (&'a str, AnnotationEdit<'a>)>,
    ) -> Result<bool, Error> {
        use AnnotationEdit::*;
        let mut batch = Vec::new();
        for (id, edit) in edits {
            let entity = self.editable_entity(id)?;
            let patch = match edit {
                Move(dx, dy) => kinds::translated(entity, dx, dy),
                Color(color) => {
                    let key = if entity.kind == Kind::Shape {
                        "strokeColor"
                    } else {
                        "color"
                    };
                    kinds::style_patch(entity, key, &json!(color))
                }
                Style(key, value) => kinds::style_patch(entity, key, value),
                Turn(pages, degrees) => {
                    let page = pages[entity.page_index as usize];
                    let Some(patch) = kinds::handles::Frame::of(entity, page)
                        .and_then(|frame| frame.turned(degrees))
                    else {
                        return Ok(false);
                    };
                    Some(patch)
                }
                Delete => Some(serde_json::Map::new()),
            };
            if let Some(patch) = patch {
                batch.push((id.to_owned(), patch, matches!(edit, Delete)));
            }
        }
        if batch.is_empty() {
            return Ok(false);
        }
        Arc::make_mut(&mut self.history)
            .batch(batch, now())
            .map_err(|error| Error::new("history", error))?;
        self.generation += 1;
        Ok(true)
    }

    /// Deletes a live annotation as one undoable command.
    pub fn remove(&mut self, id: &str) -> Result<(), Error> {
        self.editable_entity(id)?;
        Arc::make_mut(&mut self.history)
            .delete(id, now())
            .map_err(|error| Error::new("history", error))?;
        self.generation += 1;
        Ok(())
    }

    fn editable_entity(&self, id: &str) -> Result<&Entity, Error> {
        let entity = self
            .history
            .annotations()
            .get(id)
            .filter(|entity| !entity.deleted)
            .ok_or_else(|| {
                Error::new("history", "That annotation is no longer here")
                    .with_reason(crate::engine::UserReason::AnnotationGone)
            })?;
        if entity.kind == Kind::Note && locked(entity) {
            return Err(Error::new(
                "read-only",
                "This comment is locked in the file. It can be read here, but not changed.",
            )
            .with_reason(crate::engine::UserReason::LockedNote));
        }
        if locked(entity) {
            return Err(Error::new(
                "read-only",
                "This label's border style can't be edited here; it keeps its original look.",
            )
            .with_reason(crate::engine::UserReason::ReadOnlyLabel));
        }
        Ok(entity)
    }

    /// Saved sticky notes the bytes hold unchanged. A note's writer gives it no appearance, and the view
    /// engine draws none for it, so the view draws its icon (pdf.js does in the predecessor).
    pub fn note_icons(&self) -> impl Iterator<Item = &Entity> {
        self.live()
            .filter(|entity| entity.kind == Kind::Note && !entity.is_dirty())
    }

    /// The live annotations the bytes hold.
    pub fn saved_count(&self) -> usize {
        self.live()
            .filter(|entity| entity.identity.pdf_ref.is_some())
            .count()
    }

    /// A live annotation by identity.
    pub fn get(&self, id: &str) -> Option<&Entity> {
        self.history
            .annotations()
            .get(id)
            .filter(|entity| !entity.deleted)
    }

    /// The topmost live annotation of zero-based `page_index` at marker point `point`, within `slop` of
    /// its bounds (a thin line or a stroke's edge is hard to hit exactly).
    #[cfg(test)]
    pub fn entity_at(
        &self,
        page_index: u32,
        page: PageBox,
        point: [f64; 2],
        slop: f64,
    ) -> Option<&Entity> {
        self.live()
            .filter(|entity| entity.page_index == page_index)
            .filter(|entity| match entity.kind {
                Kind::TextMarkup => serde_json::from_value::<Vec<geometry::Rect>>(
                    entity.fields["quadPoints"].clone(),
                )
                .is_ok_and(|lines| lines.iter().any(|line| line.contains(point))),
                _ => kinds::handles::Frame::of(entity, page)
                    .is_some_and(|frame| frame.contains(point, slop)),
            })
            .last()
    }

    /// The pending annotations the view paints itself: every changed annotation but a FreeText note whose
    /// engine preview shows it. The engine's slice hides what they replace.
    pub fn overlays(&self) -> impl Iterator<Item = &Entity> {
        self.pending()
            .filter(|entity| entity.kind != Kind::TextBox || self.preview(entity).is_none())
    }

    /// Captures the source for this committed field value. Run the returned shaper on a worker.
    pub fn prepare_note(
        &self,
        draft: NoteDraft,
        page: PageBox,
    ) -> impl FnOnce() -> Result<PreparedNote, Error> + use<> {
        let document = self.document.clone();
        let byte_revision = self.bytes;
        move || {
            if draft.text.trim().is_empty() {
                return Err(Error::new("free-text", "Enter text for this FreeText note")
                    .with_reason(crate::engine::UserReason::FreeTextEmpty));
            }
            let mut note = Arc::unwrap_or_clone(draft.base);
            // Finishing a recovered editor writes the text again, also after its box was removed.
            note.deleted = false;
            let same = crate::history::semantic::same_field;
            let changed = !same(
                note.kind,
                "text",
                note.fields.get("text"),
                Some(&Value::String(draft.text.clone())),
            ) || draft
                .style
                .iter()
                .any(|(key, value)| !same(note.kind, key, note.fields.get(key), Some(value)));
            if changed {
                note.fields.remove("recoveryData");
            }
            note.fields.insert("text".into(), draft.text.into());
            let before = kinds::bounds(&note);
            note.fields.extend(draft.style.clone());
            let mut prepared = preview(&document, byte_revision, note, page, changed)?;
            prepared.style = draft.style;
            if prepared.style.remove("rect").is_some() {
                prepared.rect_before = before;
            }
            Ok(prepared)
        }
    }

    /// Adds a checked note to the history the document holds now, or changes the label it edits.
    pub fn accept_note(&mut self, note: PreparedNote) -> Result<(), Error> {
        self.accept_note_session(note, None).map(|_| ())
    }

    pub(crate) fn accept_note_session(
        &mut self,
        mut note: PreparedNote,
        session_key: Option<u64>,
    ) -> Result<Option<u64>, Error> {
        let id = note.entity.identity.id.clone();
        let (next_key, same_paint) = if let Some(current) = self.get(&id) {
            let mut patch = note.style;
            patch.insert("text".into(), note.entity.fields["text"].clone());
            if let Some(before) = note.rect_before {
                if kinds::bounds(current) != Some(before) {
                    return Err(
                        Error::new("changed", "The text box moved. Your draft was kept.")
                            .with_reason(crate::engine::UserReason::TextBoxMoved),
                    );
                }
                patch.insert("rect".into(), note.entity.fields["rect"].clone());
            }
            let key = self.update_session(&id, patch, session_key)?;
            let same = self
                .get(&id)
                .is_some_and(|current| same_label_paint(current, &note.entity));
            (key, same)
        } else {
            note.entity.revision = 0;
            note.entity.persisted_revision = -1;
            note.entity.deleted = false;
            note.entity.identity.pdf_ref = None;
            self.push(note.entity)?;
            (self.history.last_command_key(), true)
        };
        // A text commit can merge with another view's style edit. Only its paint
        // belongs to the document and page geometry that the worker shaped.
        if same_paint
            && Arc::ptr_eq(&self.document, &note.document)
            && self.bytes == note.byte_revision
            && let Some(entity) = self.get(&id)
        {
            let shaped = Shaped::Ready(crate::history::semantic::Snapshot::from_entity(entity));
            self.shaped.insert(id.clone(), shaped);
            self.appearances.insert(id, note.appearance);
        }
        Ok(next_key)
    }

    /// Write a sticky note or markup comment. Its host remains when a comment is cleared.
    pub fn accept_sticky(&mut self, draft: NoteDraft) -> Result<(), Error> {
        self.accept_sticky_session(draft, None).map(|_| ())
    }

    pub(crate) fn accept_sticky_session(
        &mut self,
        draft: NoteDraft,
        session_key: Option<u64>,
    ) -> Result<Option<u64>, Error> {
        let id = draft.base.identity.id.clone();
        if draft.markup_comment() || self.get(&id).is_some() {
            let mut patch = serde_json::Map::new();
            patch.insert("contents".into(), draft.text.into());
            return self.update_session(&id, patch, session_key);
        }
        let mut note = Arc::unwrap_or_clone(draft.base);
        note.fields.insert("contents".into(), draft.text.into());
        note.revision = 0;
        note.persisted_revision = -1;
        note.deleted = false;
        note.identity.pdf_ref = None;
        self.push(note)?;
        Ok(self.history.last_command_key())
    }

    /// An image placed on `page_index` from a prepared PNG or JPEG raster: centred at `at`
    /// (in PDF page coordinates, or the page centre when `None`), clamped inside the page,
    /// at its natural turned size (96 pixels to the inch) and at most half the page across,
    /// starting at its EXIF quarter-turn rotation while keeping original bytes for plain turns.
    pub(crate) fn image_draft_from_prepared(
        page_index: u32,
        page: PageBox,
        prepared: PreparedImage,
        at: Option<[f64; 2]>,
    ) -> Entity {
        let PreparedImage {
            raster,
            rotation,
            size: [w, h],
        } = prepared;
        let (_, pw, ph) =
            crate::layout::page_transform(page.view_box, page.user_unit, 1., page.rotation);
        // Points at 96 pixels to the inch. Fit the half-page limit to the turned
        // displayed footprint so quarter-turned portrait photos stay within half the page.
        let quarter_turned = matches!(rotation, 90 | 270);
        let (disp_w, disp_h) = if quarter_turned {
            (h * 0.75 / pw, w * 0.75 / ph)
        } else {
            (w * 0.75 / pw, h * 0.75 / ph)
        };
        let fit = (0.5 / disp_w).min(0.5 / disp_h).min(1.);
        let (fw, fh) = (w * 0.75 * fit / pw, h * 0.75 * fit / ph);
        let (vis_w, vis_h) = (disp_w * fit, disp_h * fit);
        let [mx, my] = at
            .map(|pdf_pt| geometry::marker_point(page, pdf_pt))
            .unwrap_or([0.5, 0.5]);
        let half_w = vis_w * 0.5;
        let half_h = vis_h * 0.5;
        let cx = mx.clamp(half_w, (1. - half_w).max(half_w));
        let cy = my.clamp(half_h, (1. - half_h).max(half_h));
        entity(
            Kind::PlacedImage,
            page_index,
            None,
            json!({"rect": {"left": cx - fw * 0.5, "top": cy - fh * 0.5, "width": fw, "height": fh},
                "rotation": rotation, "image": raster}),
        )
    }

    /// An image placed on `page_index` from the `bytes` of its file: centred at `at`
    /// (or the page centre when `None`), at its natural size (96 pixels to the inch) and at
    /// most half the page across, its bytes kept with it (Electron's draft raster).
    #[cfg(test)]
    pub fn image_draft(page_index: u32, page: PageBox, bytes: &[u8]) -> Result<Entity, Error> {
        Ok(Self::image_draft_from_prepared(
            page_index,
            page,
            prepare_image(bytes)?,
            None,
        ))
    }

    pub fn accept_image(&mut self, mut image: Entity) -> Result<String, Error> {
        image.author = self.author.clone();
        let id = image.identity.id.clone();
        self.push(image)?;
        Ok(id)
    }

    /// One freehand stroke on `page_index` as an ink annotation, in marker space: one `/InkList`
    /// path per entry of `paths`.
    pub fn ink(
        &mut self,
        page_index: u32,
        paths: &[Vec<[f64; 2]>],
        color: &str,
        width: f64,
        opacity: f64,
    ) -> Result<String, Error> {
        let count: usize = paths.iter().map(Vec::len).sum();
        if paths.is_empty() || paths.iter().any(|path| path.len() < 2) {
            return Err(Error::new("ink", "Draw a longer stroke")
                .with_reason(crate::engine::UserReason::InkTooShort));
        }
        if paths.len() > kinds::limits::SHAPE_STROKES || count > kinds::limits::SHAPE_POINTS {
            return Err(Error::new(
                "ink",
                "This ink drawing is too complex; split it into separate strokes.",
            )
            .with_reason(crate::engine::UserReason::InkTooComplex));
        }
        let (mut left, mut top, mut right, mut bottom) = (1f64, 1f64, 0f64, 0f64);
        for &[x, y] in paths.iter().flatten() {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        let strokes: Vec<Vec<Value>> = paths
            .iter()
            .map(|path| {
                path.iter()
                    .map(|&[x, y]| json!({"x": x.clamp(0., 1.), "y": y.clamp(0., 1.)}))
                    .collect()
            })
            .collect();
        self.create(
            Kind::Shape,
            page_index,
            json!({"tool": "draw", "strokes": strokes, "strokeColor": color, "strokeWidth": width,
                "fill": null, "opacity": opacity,
                "rect": {"left": left.max(0.), "top": top.max(0.),
                    "width": (right.min(1.) - left.max(0.)).max(0.), "height": (bottom.min(1.) - top.max(0.)).max(0.)}}),
        )
    }

    /// `prepare_note` then `accept_note`, for one owner of the history.
    #[cfg(test)]
    pub fn free_text(
        &mut self,
        page_index: u32,
        page: PageBox,
        rect: [f64; 4],
        font_size: f64,
        draft: &str,
    ) -> Result<Vec<u8>, Error> {
        let mut proposal =
            NoteDraft::new(page_index, page, rect, font_size)?.authored(self.author.clone());
        proposal.text = draft.into();
        let note = self.prepare_note(proposal, page)()?;
        let bytes = note.bytes.clone();
        self.accept_note(note)?;
        Ok(bytes)
    }

    /// Every annotation not deleted, in history order.
    pub fn live(&self) -> impl Iterator<Item = &Entity> {
        #[cfg(test)]
        LIVE_WALKS.set(LIVE_WALKS.get() + 1);
        self.history
            .annotations()
            .list()
            .filter(|entity| !entity.deleted)
    }

    fn push(&mut self, entity: Entity) -> Result<(), Error> {
        Arc::make_mut(&mut self.history)
            .create(entity)
            .map_err(|error| Error::new("history", error))?;
        self.generation += 1;
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub(crate) fn last_command_key(&self) -> Option<u64> {
        self.history.last_command_key()
    }

    #[cfg(test)]
    pub fn undo(&mut self) -> bool {
        self.step(crate::history::ledger::Direction::Undo, false)
            .unwrap()
    }

    #[cfg(test)]
    pub fn redo(&mut self) -> bool {
        self.step(crate::history::ledger::Direction::Redo, false)
            .unwrap()
    }

    pub fn dirty(&self) -> bool {
        self.unpublished || !self.late.is_empty() || self.unplaced() || self.history.dirty()
    }

    /// Whether the disk did not confirm the last change, so that nobody can call the document saved. It is
    /// not `dirty`: there is nothing a Save could write.
    pub fn uncertain(&self) -> bool {
        let known = &self.document.uncertain;
        if let Ok(slot) = self.document.directory.try_lock() {
            let uncertain = slot.as_ref().is_some_and(DocumentDirectory::uncertain);
            known.store(uncertain, Ordering::Relaxed);
        }
        known.load(Ordering::Relaxed)
    }

    /// Whether the document waits in the old app's own folder for a place of its own.
    pub fn unplaced(&self) -> bool {
        self.document.unplaced.load(Ordering::Relaxed)
    }

    /// Keeps a result of the old app unsaved while the store has no copy of it.
    pub fn set_unplaced(&self) {
        self.document.unplaced.store(true, Ordering::Relaxed);
    }

    /// Live annotations the working bytes do not hold yet.
    fn pending(&self) -> impl Iterator<Item = &Entity> {
        self.live().filter(|entity| entity.is_dirty())
    }

    /// Saved annotations a later undo removed, by page and compact reference.
    fn removed(&self) -> impl Iterator<Item = (u32, String)> + '_ {
        self.history
            .annotations()
            .list()
            .filter(|entity| entity.deleted)
            .filter_map(|entity| {
                let reference = compact_reference(entity.identity.pdf_ref.as_deref()?)?;
                Some((entity.page_index, reference))
            })
    }

    /// FreeText notes the history adds over the bytes, for the accessible page; saved ones it removed or
    /// changed are read from the edits, not the bytes.
    pub fn note_edits(&self, pages: &[PageBox]) -> NoteEdits {
        let changed = self
            .pending()
            .filter(|entity| entity.identity.pdf_ref.is_some())
            .filter_map(|entity| {
                let reference = compact_reference(entity.identity.pdf_ref.as_deref()?)?;
                Some((entity.page_index as usize + 1, reference))
            });
        let removed = self
            .removed()
            .map(|(page_index, reference)| (page_index as usize + 1, reference))
            .chain(changed)
            .collect();
        let added = self
            .pending()
            .filter(|entity| entity.kind == Kind::TextBox)
            .filter_map(|entity| {
                Some(Note {
                    name: entity.identity.id.clone(),
                    page: entity.page_index as usize + 1,
                    rect: note_rect(entity, pages)?,
                    text: entity.fields["text"].as_str()?.to_owned(),
                })
            })
            .collect();
        NoteEdits {
            added,
            removed,
            remarks: Vec::new(),
        }
    }

    /// Only the page that owns an annotation may receive its edit slice.
    /// The view engine resolves saved objects against this open revision. A saved annotation the view
    /// paints itself leaves the page only once `drawn` says the view can: until then the page shows it.
    pub fn displays<'a>(
        &'a self,
        hide: Option<&'a [String]>,
        drawn: &'a dyn Fn(&Entity) -> bool,
    ) -> impl Iterator<Item = (u32, Value)> + 'a {
        let hidden: HashSet<&str> = hide.into_iter().flatten().map(String::as_str).collect();
        // One pass over the document, not one per page: this runs on every edit in every view.
        let mut pages: BTreeMap<u32, (Vec<String>, Vec<&Entity>)> = BTreeMap::new();
        for (page_index, reference) in self.removed() {
            pages.entry(page_index).or_default().0.push(reference);
        }
        for entity in self.live() {
            if entity.is_dirty() || hidden.contains(entity.identity.id.as_str()) {
                pages.entry(entity.page_index).or_default().1.push(entity);
            }
        }
        pages
            .into_iter()
            .filter_map(move |(page_index, (removed, changed))| {
                let slice = self.display(removed, changed, &hidden, drawn)?;
                Some((page_index + 1, slice))
            })
    }

    /// Every FreeText preview the slices name. A view interns them all, whichever page it renders.
    pub fn appearances(&self) -> Vec<Arc<Appearance>> {
        let mut previews: Vec<Arc<Appearance>> = Vec::new();
        let mut known = HashSet::new();
        for entity in self.pending().filter(|entity| entity.kind == Kind::TextBox) {
            if let Some(pdf) = self.preview(entity)
                && known.insert(pdf.digest.as_str())
            {
                previews.push(pdf.clone());
            }
        }
        previews
    }

    /// A label's preview, while it shows the label as it is.
    fn preview(&self, entity: &Entity) -> Option<&Arc<Appearance>> {
        self.shaped
            .get(&entity.identity.id)?
            .ready_for(entity)
            .then(|| self.appearances.get(&entity.identity.id))
            .flatten()
    }

    /// Whether a pending label has no current preview, so a worker should shape one.
    pub fn stale_previews(&self) -> bool {
        self.pending().any(|entity| {
            entity.kind == Kind::TextBox
                && (!self.recovering_drafts() || entity.identity.pdf_ref.is_none())
                && self.preview(entity).is_none()
                && !self
                    .shaped
                    .get(&entity.identity.id)
                    .is_some_and(|shaped| shaped.refused_for(entity))
        })
    }

    /// Takes the previews `shaped` made, on a worker, for labels that still look as they did then.
    pub fn adopt_previews(&mut self, shaped: &PilotEdit) {
        if !Arc::ptr_eq(&self.document, &shaped.document) || self.bytes != shaped.bytes {
            return;
        }
        for (id, print) in &shaped.shaped {
            let (Some(entity), Some(worker)) = (self.get(id), shaped.get(id)) else {
                continue;
            };
            if !same_label_paint(entity, worker) {
                continue;
            }
            if print.refused_for(entity) && self.preview(entity).is_none() {
                self.appearances.remove(id);
                self.shaped.insert(id.clone(), print.clone());
            } else if print.ready_for(entity)
                && let Some(pdf) = shaped.appearances.get(id)
            {
                self.appearances.insert(id.clone(), pdf.clone());
                self.shaped.insert(id.clone(), print.clone());
            }
        }
    }

    /// The saved annotation is generated from its text, independently of
    /// the display PDF. Keep the command and its history on a preview failure.
    pub fn discard_preview(&mut self, rejected: &str) -> bool {
        let ids: Vec<String> = self
            .appearances
            .iter()
            .filter(|(_, pdf)| pdf.digest == rejected)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            self.appearances.remove(id);
            // Not shaped again until the label changes: the engine refused this one.
            if let Some(entity) = self.history.annotations().get(id) {
                self.shaped.insert(
                    id.clone(),
                    Shaped::Refused(crate::history::semantic::Snapshot::from_entity(entity)),
                );
            }
        }
        !ids.is_empty()
    }

    /// One page's edits for the view engine, from its `removed` references and its `changed` or hidden
    /// annotations in history order: a saved annotation removed or painted over by the view is
    /// deleted from the slice, a FreeText preview replaces its saved note or appends a new one.
    /// A drag hides the original and its preview in this view alone.
    fn display(
        &self,
        removed: Vec<String>,
        changed: Vec<&Entity>,
        hidden: &HashSet<&str>,
        drawn: &dyn Fn(&Entity) -> bool,
    ) -> Option<Value> {
        let mut entries: Vec<Value> = removed
            .into_iter()
            .map(|reference| json!({"action":"delete", "id":reference}))
            .collect();
        let mut documents: Vec<String> = Vec::new();
        for entity in changed {
            let hidden = hidden.contains(entity.identity.id.as_str());
            let saved = entity
                .identity
                .pdf_ref
                .as_deref()
                .and_then(compact_reference);
            let preview = (entity.kind == Kind::TextBox && !hidden)
                .then(|| self.preview(entity))
                .flatten();
            let Some(pdf) = preview else {
                if let Some(reference) = saved
                    && drawn(entity)
                {
                    entries.push(json!({"action":"delete", "id":reference}));
                }
                continue;
            };
            let name = format!("sha256:{}", pdf.digest);
            let index = documents
                .iter()
                .position(|known| *known == name)
                .unwrap_or_else(|| {
                    documents.push(name);
                    documents.len() - 1
                });
            let (action, id) = match saved {
                Some(reference) => ("replace", reference),
                None => ("append", entity.identity.id.clone()),
            };
            entries.push(json!({"action":action, "id":id,
                "appearanceDocument":index, "appearanceIndex":0}));
        }
        (!entries.is_empty()).then(|| {
            json!({"intent":"display",
            "edits":{"documents":documents,"entries":entries}})
        })
    }

    /// The direct test caller observes the same transaction and receipt as the UI.
    #[cfg(test)]
    pub fn store_drafts(
        self,
        revision: &str,
        notes: &NoteDrafts,
        permit: &std::sync::Weak<()>,
    ) -> Result<Option<String>, Error> {
        self.store_drafts_with_projection(revision, notes, permit).0
    }

    /// Bind the snapshot to the directory and its byte revision under the Save lock.
    pub(crate) fn store_drafts_with_projection(
        self,
        revision: &str,
        notes: &NoteDrafts,
        permit: &std::sync::Weak<()>,
    ) -> (Result<Option<String>, Error>, Option<DocumentProjection>) {
        self.on_directory(|edits, slot| edits.store_drafts_locked(slot, revision, notes, permit))
    }

    /// As `store_drafts_with_projection`, for a restart that asks nothing: the next start must find the
    /// unsaved work. `stored` says that the store wrote exactly these drafts before. What the disk no
    /// longer holds is written again, and only what is read back counts.
    pub(crate) fn prove_drafts_with_projection(
        self,
        stored: bool,
        revision: &str,
        notes: &NoteDrafts,
        permit: &std::sync::Weak<()>,
    ) -> (Result<Option<String>, Error>, Option<DocumentProjection>) {
        let unsaved = self.dirty() || !notes.is_empty();
        let held = |slot: &Option<DocumentDirectory>| {
            slot.as_ref()
                .is_some_and(DocumentDirectory::holds_unsaved_work)
        };
        self.on_directory(|edits, slot| {
            if !(stored && held(slot)) {
                edits.store_drafts_locked(slot, revision, notes, permit)?;
                if unsaved && !held(slot) {
                    return Err(Error::new(
                        "drafts-unproven",
                        "The unsaved work could not be read back",
                    ));
                }
            }
            Ok(slot.as_ref().map(|it| it.id().to_owned()))
        })
    }

    /// Drafts only change their own manifest pointer. Project the source authority
    /// only when this very transaction created a directory from the opened bytes.
    fn on_directory(
        self,
        change: impl FnOnce(Self, &mut Option<DocumentDirectory>) -> Result<Option<String>, Error>,
    ) -> (Result<Option<String>, Error>, Option<DocumentProjection>) {
        let document = self.document.clone();
        let source = self.source.clone();
        let mut slot = document.directory.lock().unwrap();
        let created_here = slot.is_none();
        let result = change(self, &mut slot);
        let projection =
            (created_here && slot.is_some()).then(|| document.projection_locked(&source, &slot));
        (result, projection)
    }

    /// Takes its own history handle so later edits need not copy it after encoding.
    fn store_drafts_locked(
        self,
        slot: &mut Option<DocumentDirectory>,
        revision: &str,
        notes: &NoteDrafts,
        permit: &std::sync::Weak<()>,
    ) -> Result<Option<String>, Error> {
        // Check under the same lock as Save and retire. A delayed snapshot
        // cannot put consumed edits back or recreate a discarded directory.
        // Before the bytes' read, a recovered change has no working baseline to
        // name its fields against: the drafts on disk stay until then.
        let named = |slot: &Option<DocumentDirectory>| slot.as_ref().map(|it| it.id().to_owned());
        if permit.strong_count() == 0 || self.recovering_drafts() {
            return Ok(named(slot));
        }
        // A real-app drill holds a draft write in flight while the system ends the session (W42).
        crate::store::drill::delay_at("drafts");
        let pending = self.history.pending() || !notes.is_empty();
        if slot.is_none() && !pending {
            return Ok(None);
        }
        let document = ensure_directory(slot, &self.document, &self.source, revision)?;
        // A page or OCR worker may have committed new bytes before the UI
        // has settled its history. Keep the drafts from that transaction.
        if history_revision(document) != self.history.revision() {
            return Err(Error::new("drafts-superseded", "the document changed"));
        }
        document
            .note_removed_by_assistant(self.removed_by_assistant)
            .map_err(store_error)?;
        if document.snapshot().drafts.is_none() && !document.has_meanwhile() && !pending {
            return Ok(named(slot));
        }
        let expected = document
            .snapshot()
            .current
            .as_ref()
            .map(|current| current.id);
        let drafts = if pending {
            recovery::encode(&self, notes, document.id(), expected.unwrap_or(1))?
        } else {
            None
        };
        drop(self.history);
        match document
            .set_drafts(expected, drafts, DraftGuard::default())
            .map_err(store_error)?
        {
            DraftResult::Stored(_) => Ok(named(slot)),
            DraftResult::Stale { .. } => {
                Err(Error::new("drafts-superseded", "the document changed"))
            }
        }
    }

    /// A change that adds `bytes` to the document and whose commit the disk does not confirm, as a page
    /// operation can end: the history does not follow it. See `lose_change` for `landed` and the answer.
    #[cfg(test)]
    pub fn lose_change_for_test(
        &self,
        bytes: &[u8],
        revision: &str,
        landed: bool,
    ) -> impl FnOnce() + use<> {
        use crate::store::drill::testing;
        let mut slot = self.document.directory.lock().unwrap();
        let directory =
            ensure_directory(&mut slot, &self.document, &self.source, revision).unwrap();
        let access = testing::lose_change(directory.path("manifest.json"), landed);
        let expected = directory.state().current.map(|current| current.id);
        let lost = directory.mutate(expected, Mutation::new(Change::Append(bytes)));
        testing::clear();
        assert!(matches!(lost, Err(StoreError::Uncertain(_))), "{lost:?}");
        access
    }

    /// Removes the document's directory when its last view closes: always after the reader discarded the
    /// unsaved work, otherwise only when the store holds nothing unsettled (an unacknowledged publish stays
    /// for the next start to settle, and so does a change the disk did not confirm). Answers the versions an unfinished Save left beside their files.
    pub fn retire(&self, discarded: bool) -> Result<Vec<KeptOriginal>, Error> {
        let mut slot = self.document.directory.lock().unwrap();
        if slot
            .as_mut()
            .is_some_and(|document| document.may_go(discarded))
            && let Some(document) = slot.take()
        {
            self.document.copied.store(false, Ordering::Relaxed);
            return document.remove().map_err(store_error);
        }
        Ok(Vec::new())
    }

    /// S1 for Save, or Save As to `save_as`, against the byte revision `revision` the view read, whose
    /// pages are `pages`; or of Repair PDF and Save (`repair`), which runs with no pending edit too.
    #[cfg(test)]
    pub fn begin_save(
        &mut self,
        save_as: Option<&Path>,
        revision: &str,
        pages: Arc<[PageBox]>,
        repair: bool,
    ) -> Result<SaveTicket, Error> {
        self.begin_save_with_options(save_as, Expected::Any, revision, pages, repair, false)
    }

    /// As `begin_save`, carrying the W25 `optimizePdfOnSaveAs` preference for Save As.
    pub fn begin_save_with_options(
        &mut self,
        save_as: Option<&Path>,
        save_as_expected: Expected,
        revision: &str,
        pages: Arc<[PageBox]>,
        repair: bool,
        optimize_lossless: bool,
    ) -> Result<SaveTicket, Error> {
        if !repair && save_as.is_none() && !self.dirty() {
            return Err(Error::new(
                "unchanged",
                "There are no pending edits to save",
            ));
        }
        if save_as.is_none() && self.unplaced() {
            return Err(Error::new(
                "save-as",
                "Choose a new file name to save a copy.",
            ));
        }
        let token = match self.document.directory.lock().unwrap().as_ref() {
            Some(document) => {
                let state = document.state();
                format!(
                    "{}:{}",
                    state.current.map_or(0, |current| current.id),
                    state.byte_revision
                )
            }
            None => "0:0".to_owned(),
        };
        let pending = Arc::make_mut(&mut self.history).begin_save(Some(token));
        // The plan holds what the working bytes lack: deletions of saved objects and every live change.
        let (deleted, written): (Vec<Entity>, Vec<Entity>) = pending
            .plan
            .expected
            .iter()
            .cloned()
            .partition(|entity| entity.deleted);
        let pictures = deleted
            .iter()
            .filter(|entity| entity.image_data.is_none())
            .filter_map(|entity| {
                Some(SavedPicture {
                    id: entity.identity.id.clone(),
                    object: entity.saved_object()?,
                })
            })
            .collect();
        let deletes = deleted
            .into_iter()
            .map(|entity| Removal {
                identity: Identity {
                    name: entity.identity.id,
                    page_index: entity.page_index,
                },
                pdf_ref: entity.identity.pdf_ref,
            })
            .collect();
        let metadata = self
            .history
            .metadata()
            .pending(pages.len() as u32, &self.untitled);
        Ok(SaveTicket {
            source: self.source.clone(),
            revision: revision.to_owned(),
            document: self.document.clone(),
            save_as: save_as.map(Path::to_owned),
            save_as_expected,
            pending,
            deletes,
            pictures,
            written,
            metadata,
            during: DuringSave::new(self.clone()),
            pages,
            repair,
            optimize_lossless,
            optimize_control: None,
            #[cfg(test)]
            fake_publish: self.fake_publish,
        })
    }

    /// Takes over the running Saves of `current`, the edits these replace.
    pub fn keep_saves_of(&mut self, current: &Self) {
        Arc::make_mut(&mut self.history).keep_saves_of(&current.history);
    }

    /// S5: records what the store did, on the history the document holds now.
    pub fn finish_save(&mut self, done: SaveDone) -> Result<Saved, Error> {
        let settled = match &done.outcome {
            Outcome::Published(bindings, _) => Settled::Published(bindings),
            Outcome::Working(bindings) => Settled::Working(bindings),
            Outcome::Unwritten => Settled::Unwritten,
        };
        let history = Arc::make_mut(&mut self.history);
        history
            .settle(done.pending, settled)
            .map_err(|error| Error::new("history", error))?;
        if let Some(revision) = done.history_revision {
            history.set_revision(revision);
        }
        if !matches!(done.outcome, Outcome::Unwritten) {
            history.keep_pictures(done.kept_pictures);
        }
        match done.outcome {
            Outcome::Published(..) => {
                self.unpublished = false;
                self.document.unplaced.store(false, Ordering::Relaxed);
            }
            Outcome::Working(_) => self.unpublished = true,
            Outcome::Unwritten => {}
        }
        self.content_kept();
        done.result
    }

    /// Save As `destination` through the store, as one owner: `begin_save`, `run`, `finish_save`.
    #[cfg(test)]
    pub fn save(
        &mut self,
        save_as: Option<&Path>,
        revision: &str,
        pages: &[PageBox],
    ) -> Result<Saved, Error> {
        let ticket = self.begin_save(save_as, revision, pages.into(), false)?;
        let done = ticket.run();
        self.finish_save(done)
    }
}

/// Line height and room for marks in em, shared by the field and the PDF preview.
pub(crate) fn label_height(lines: usize) -> f64 {
    1.35 * lines as f64 + 0.3
}

// The history fingerprint intentionally rounds geometry and excludes imported
// appearance data. Neither is interchangeable when adopting a display PDF.
fn same_label_paint(current: &Entity, prepared: &Entity) -> bool {
    current.page_index == prepared.page_index
        && current.author == prepared.author
        && [
            "rect",
            "rotation",
            "text",
            "fontSize",
            "color",
            "source",
            "recoveryData",
        ]
        .iter()
        .all(|&key| current.fields.get(key) == prepared.fields.get(key))
}

/// The same portable shaper that writes the PDF supplies the line count and
/// the actual type size. Its one-page PDF also serves as a display edit slice.
fn shape_label(slot: &Slot, note: &Entity, page: PageBox) -> Result<(Vec<u8>, Value), Error> {
    let scratch = Scratch::create()?;
    let mut editor = kinds::text_box(note, page)?;
    let original = slot.restore_labels(
        std::iter::once((&mut editor, note)),
        |_| Some(page),
        &scratch,
    )?;
    let mut input = json!({"textBox": editor});
    if let Some(source) = note.fields.get("source")
        && input["textBox"].get("originalAppearance").is_none()
    {
        input["source"] = source.clone();
    }
    let job = json!({"kind": "pdf-operation", "options": {
        "operation": "textBoxAppearance", "payload": {
            "page": {"view": page.view_box, "rotation": page.rotation, "userUnit": page.user_unit},
            "textBoxes": [input]
        }
    }});
    let inputs: Vec<_> = original.as_deref().into_iter().collect();
    let preview = engine::run(&inputs, &scratch, job).map_err(|mut error| {
        error.message.push_str(". The FreeText draft was kept.");
        error.with_reason(crate::engine::UserReason::FreeTextDraftKept)
    })?;
    let path = preview
        .output
        .ok_or_else(|| Error::new("protocol", "Missing FreeText preview"))?;
    Ok((
        std::fs::read(path)?,
        preview.report["data"]["textBoxes"][0].clone(),
    ))
}

fn preview(
    document: &Arc<Slot>,
    byte_revision: u64,
    mut note: Entity,
    page: PageBox,
    fit_text: bool,
) -> Result<PreparedNote, Error> {
    let (mut bytes, metrics) = shape_label(document, &note, page)?;
    let mut grew_from = None;
    // The field and the PDF may wrap at different glyphs. If the writer
    // shrank changed text, measure at its chosen width with the full page
    // height, then grow the box downwards in the label's reading direction.
    if fit_text
        && let Some(size) = note.fields["fontSize"].as_f64()
        && metrics["fittedFontSize"]
            .as_f64()
            .is_some_and(|fit| fit < size)
        && let Some(before) = kinds::bounds(&note)
    {
        let rotation = note.fields["rotation"].as_u64().unwrap_or(0) as u16;
        let upright = geometry::label_page(page, rotation);
        let rect = before.label_in(page, upright);
        note.fields["rect"] = json!(
            geometry::Rect {
                top: 0.,
                height: 1.,
                ..rect
            }
            .label_in(upright, page)
        );
        let (_, full) = shape_label(document, &note, page)?;
        let lines = full["lineCount"]
            .as_u64()
            .ok_or_else(|| Error::new("protocol", "Missing FreeText line count"))?;
        let (_, _, height) = crate::layout::page_transform(page.view_box, 1., 1., upright.rotation);
        let grown = rect.fit_label_height(lines as usize, size / height);
        if grown != rect {
            grew_from = Some(before);
            note.fields["rect"] = json!(grown.label_in(upright, page));
        } else {
            note.fields["rect"] = json!(before);
        }
        bytes = shape_label(document, &note, page)?.0;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let digest = Sha256::digest(encoded.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(PreparedNote {
        document: document.clone(),
        byte_revision,
        entity: note,
        style: Default::default(),
        rect_before: grew_from,
        appearance: Arc::new(Appearance {
            digest,
            document: encoded,
        }),
        bytes,
    })
}

impl SaveTicket {
    /// Where edits and notes go while the Save runs.
    pub fn during(&self) -> DuringSave {
        self.during.clone()
    }

    /// Whether this Save As ticket may run lossless optimization.
    pub fn optimize_lossless(&self) -> bool {
        self.save_as.is_some() && !self.repair && self.optimize_lossless
    }

    /// Attaches live progress/skip coordination for Save As optimization.
    pub fn with_optimize_control(mut self, control: Arc<SaveAsOptimize>) -> Self {
        self.optimize_control = Some(control);
        self
    }

    /// The engine writes the frozen edits onto the document's current bytes; the store commits them as
    /// the working revision (S2a) and publishes. Runs on a worker, holding the document's directory.
    pub fn run(self) -> SaveDone {
        let Self {
            source,
            revision,
            document,
            save_as,
            save_as_expected,
            pending,
            deletes,
            pictures,
            written,
            metadata,
            during,
            pages,
            repair,
            optimize_lossless,
            optimize_control,
            #[cfg(test)]
            fake_publish,
        } = self;
        #[cfg(test)]
        if let Some(saved) = fake_publish {
            let file = save_as.as_ref().unwrap_or(&source);
            let receipt = Receipt {
                witness: store::witness::path_fact(file)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
                sha256: crate::preview_cache::hash_file(file).ok(),
            };
            return SaveDone {
                pending,
                history_revision: None,
                outcome: Outcome::Published(Vec::new(), receipt),
                result: Ok(saved()),
                kept_pictures: Vec::new(),
                kept_originals: Vec::new(),
                left_out: None,
            };
        }
        if let Some(path) = &save_as
            && let Err(error) = DocumentDirectory::check_save_as_target("pdf", path)
        {
            return SaveDone {
                pending,
                history_revision: None,
                outcome: Outcome::Unwritten,
                result: Err(store_error(error)),
                kept_pictures: Vec::new(),
                kept_originals: Vec::new(),
                left_out: None,
            };
        }
        let mut slot = document.directory.lock().unwrap();
        crate::store::drill::delay_at("save-run");
        let mut kept_pictures = Vec::new();
        let (outcome, result, kept_originals) =
            match ensure_directory(&mut slot, &document, &source, &revision) {
                Ok(directory) => {
                    let (files, earlier) = directory.begin_meanwhile();
                    let revision = history_revision(directory);
                    during.begin(files.clone(), directory.id(), revision);
                    let removed = match earlier {
                        // A full disk may leave the earlier file as the only copy of the latest words.
                        Some(earlier) if during.write_anew() => earlier.remove(None),
                        Some(earlier) => earlier.remove(Some(revision)),
                        None => {
                            during.write();
                            Ok(())
                        }
                    };
                    if let Err(error) = removed {
                        log::warn!("Cannot remove what an earlier Save left: {error}");
                    }
                    let done = publish(
                        directory,
                        &document,
                        save_as.as_deref(),
                        save_as_expected,
                        &deletes,
                        (&pictures, &mut kept_pictures),
                        &written,
                        &metadata,
                        (&pending, &during),
                        &pages,
                        repair,
                        optimize_lossless,
                        optimize_control.as_deref(),
                    );
                    directory.leave_meanwhile(files);
                    done
                }
                Err(error) => (Outcome::Unwritten, Err(error), Vec::new()),
            };
        // A leased working copy can disappear before either the writer or
        // the store reads it. Check the file only on the refusal path.
        let result = result.map_err(|error| {
            if slot
                .as_ref()
                .and_then(DocumentDirectory::lease_current)
                .is_some_and(|copy| matches!(copy.path.try_exists(), Ok(false)))
            {
                Error::new("working-copy-missing", error.message)
            } else {
                error
            }
        });
        let history_revision = match outcome {
            Outcome::Published(..) | Outcome::Working(_) => slot.as_ref().map(history_revision),
            Outcome::Unwritten => None,
        };
        let left_out = match (&document.store, &*slot) {
            (Some(store), Some(directory)) if result.is_ok() => {
                store::installed::left_out::name_again(store.root(), directory.id()).unwrap_or_else(
                    |error| {
                        log::warn!("Cannot name the copy of unsaved changes: {error}");
                        None
                    },
                )
            }
            _ => None,
        };
        SaveDone {
            pending,
            history_revision,
            outcome,
            result,
            kept_pictures,
            kept_originals,
            left_out,
        }
    }
}

/// How long one Save reads the pictures it deletes.
const MAX_KEEPING: Duration = Duration::from_secs(10);

/// Reads the pictures a Save is about to delete from `input`, each whole or not at all: Undo may have to
/// write the copy in its place. One that cannot be read does not stop the Save: Undo restores it from
/// its image object, and a Save into a file without that object names it (`lost_picture`).
fn keep_pictures(input: &Path, pictures: &[SavedPicture]) -> Vec<(String, Arc<str>)> {
    if pictures.is_empty() {
        return Vec::new();
    }
    let started = Instant::now();
    let mut kept: Vec<(String, Arc<str>)> = Vec::new();
    let read = |picture: &SavedPicture| -> Result<Arc<str>, Error> {
        let (object, generation) = picture.object;
        let job = json!({"kind": "pdf-operation", "options": {"operation": "placedImageSource",
            "payload": {"objectNumber": object, "generationNumber": generation}}});
        let scratch = Scratch::create()?;
        let source = engine::run(&[input], &scratch, job)?
            .output
            .ok_or_else(|| Error::new("protocol", "No picture was produced"))?;
        let bytes = std::fs::read(source)?;
        // Read back now: a copy a later Save would refuse is not kept.
        stored_raster(&bytes)?;
        Ok(base64::engine::general_purpose::STANDARD
            .encode(bytes)
            .into())
    };
    for picture in pictures {
        if started.elapsed() > MAX_KEEPING
            || kept.iter().map(|(_, copy)| copy.len()).sum::<usize>() > MAX_KEPT_PICTURES
        {
            log::warn!(
                "Undo keeps {} of {} deleted pictures",
                kept.len(),
                pictures.len()
            );
            break;
        }
        match read(picture) {
            Ok(copy) => kept.push((picture.id.clone(), copy)),
            Err(error) => log::warn!(
                "deleted picture not kept: [{}] {}",
                error.code,
                error.message
            ),
        }
    }
    kept
}

/// The record of a picture that was in the file, from its bytes. A PDF does not heed the EXIF
/// orientation of a JPEG, so this does not either.
fn stored_raster(bytes: &[u8]) -> Result<Value, Error> {
    let refuse = |error: image::ImageError| Error::new("image", error);
    let format = image::guess_format(bytes).map_err(refuse)?;
    let (width, height) = image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(refuse)?;
    if bytes.len() > MAX_RASTER {
        return Err(Error::new(
            "image",
            "The picture is too large to place again",
        ));
    }
    Ok(raster_record(bytes, format.to_mime_type(), width, height))
}

/// Default minimum PDF byte size where slow (`HostTier::Low`) hosts skip
/// Save As lossless optimization (64 MiB, matching `PDF_LOSSLESS_OPTIMIZE_MIN_BYTES`).
const LARGE_PDF_SAVE_OPTIMIZE_MIN_BYTES: u64 = 64 * 1024 * 1024;

/// Free-space headroom kept on the temporary volume when writing a Save As
/// optimization candidate so optimization never crowds out the Save itself.
const SAVE_AS_OPTIMIZE_FREE_HEADROOM_BYTES: u64 = 256 * 1024 * 1024;

fn large_pdf_save_optimize_min_bytes() -> u64 {
    std::env::var("EVB_LARGE_PDF_SAVE_OPTIMIZE_MIN_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&bytes| bytes >= 1)
        .unwrap_or(LARGE_PDF_SAVE_OPTIMIZE_MIN_BYTES)
}

#[cfg(test)]
thread_local! {
    /// Lets tests override reported free bytes on the temporary volume.
    static SAVE_AS_OPTIMIZE_SPACE_OVERRIDE: std::cell::Cell<Option<Option<u64>>> =
        const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VolumeSpace {
    pub(crate) volume_id: Option<u64>,
    pub(crate) available_bytes: u64,
}

fn volume_space_for(path: &Path) -> Option<VolumeSpace> {
    let target = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    let existing = target.canonicalize().ok()?;
    let available_bytes = store::installed::available_space(&existing).ok()?;
    #[cfg(unix)]
    let volume_id = {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(existing).ok().map(|meta| meta.dev())
    };
    #[cfg(not(unix))]
    let volume_id = None;
    Some(VolumeSpace {
        volume_id,
        available_bytes,
    })
}

fn save_as_optimize_volume_spaces(
    store_dir: Option<&Path>,
    dest_dir: Option<&Path>,
) -> (
    Option<VolumeSpace>,
    Option<VolumeSpace>,
    Option<VolumeSpace>,
) {
    #[cfg(test)]
    if let Some(override_bytes) = SAVE_AS_OPTIMIZE_SPACE_OVERRIDE.get() {
        let space = override_bytes.map(|available_bytes| VolumeSpace {
            volume_id: None,
            available_bytes,
        });
        return (space, space, space);
    }
    let temp = volume_space_for(&std::env::temp_dir());
    let store = match store_dir {
        Some(dir) => volume_space_for(dir),
        None => temp,
    };
    let dest = match dest_dir {
        Some(dir) => volume_space_for(dir),
        None => temp,
    };
    (temp, store, dest)
}

/// Decides whether Save As runs lossless optimization:
/// - When `optimize_lossless` is `false`, never run (off really means off).
/// - When `optimize_lossless` is `true`, run for non-empty files except on
///   `HostTier::Low` hosts when `source_bytes >= large_min_bytes` (64 MiB by default).
pub(crate) fn should_optimize_save_as(
    optimize_lossless: bool,
    tier: crate::jobs::HostTier,
    source_bytes: u64,
    large_min_bytes: u64,
) -> bool {
    if !optimize_lossless || source_bytes == 0 {
        return false;
    }
    !(tier == crate::jobs::HostTier::Low && source_bytes >= large_min_bytes)
}

/// Whether the temporary, store, and destination volumes each have enough free
/// space for all simultaneously live Save As optimization copies landing on
/// that volume (`temp` candidate, `store` revision, and `dest` staging copy)
/// plus free headroom. Unknown volume IDs conservatively share space with all
/// other locations.
pub(crate) fn has_space_for_save_as_optimize_volumes(
    temp: Option<VolumeSpace>,
    store: Option<VolumeSpace>,
    dest: Option<VolumeSpace>,
    source_bytes: u64,
) -> bool {
    let (Some(temp), Some(store), Some(dest)) = (temp, store, dest) else {
        return false;
    };
    let volumes = [temp, store, dest];
    volumes.iter().all(|vol| {
        let copies = volumes
            .iter()
            .filter(|other| {
                vol.volume_id.is_none()
                    || other.volume_id.is_none()
                    || vol.volume_id == other.volume_id
            })
            .count() as u64;
        let needed = source_bytes
            .saturating_mul(copies)
            .saturating_add(SAVE_AS_OPTIMIZE_FREE_HEADROOM_BYTES);
        vol.available_bytes >= needed
    })
}

/// Convenience check when temp, store, and destination share one volume.
#[cfg(test)]
pub(crate) fn has_space_for_save_as_optimize(
    available_bytes: Option<u64>,
    source_bytes: u64,
) -> bool {
    let space = available_bytes.map(|available_bytes| VolumeSpace {
        volume_id: None,
        available_bytes,
    });
    has_space_for_save_as_optimize_volumes(space, space, space, source_bytes)
}

/// Whether a structure job report is clean (zero warnings and not missing pages).
pub(crate) fn structure_report_is_clean(report: &Value) -> bool {
    report["warnings"].as_array().is_some_and(Vec::is_empty)
        && matches!(
            report.get("pagesMissing"),
            None | Some(Value::Null) | Some(Value::Bool(false))
        )
}

/// Whether a document is excluded from automatic Save As optimization by the
/// store's decrypted, protected-original, incomplete-copy, or in-flight
/// repair/rebuild or unsettled publication state.
pub(crate) fn save_as_excluded_by_protection(document: &DocumentDirectory, rebuilt: bool) -> bool {
    let snapshot = document.snapshot();
    snapshot.opened_decrypted()
        || snapshot.is_unedited_prepared_open()
        || snapshot.pages_missing()
        || snapshot.pending_publish.is_some()
        || snapshot
            .unsettled
            .as_ref()
            .is_some_and(|left| !left.is_empty())
        || document.state().protected_original.is_some()
        || rebuilt
}

/// Whether conformance facts allow lossless Save As optimization.
/// Skips signed, encrypted, form (AcroForm or XFA), and archive (PDF/A or
/// unreadable XMP metadata) files, failing closed on missing facts.
pub(crate) fn conformance_allows_lossless_save_as(facts: &Value) -> bool {
    facts["isSigned"] == false
        && facts["isEncrypted"] == false
        && facts["hasXfa"] == false
        && facts["hasAcroForm"] == false
        && facts["hasAcroFormFields"] == false
        && facts.get("pdfaLevel") == Some(&Value::Null)
        && matches!(
            facts["pdfaMetadataReason"].as_str(),
            Some("absent" | "no-claim")
        )
}

/// Best-effort strict lossless rewrite for Save As: skips protected/decrypted,
/// incomplete, rebuilt, signed, encrypted, form (AcroForm/XFA), declared PDF profiles,
/// incremental-history, and damaged files; budgets all three live copies across
/// temp/store/destination volumes; requires clean rewrite and full semantic +
/// raw-stream equivalence proof; atomically arbitrates Skip vs adoption; and
/// never fails Save As if optimization cannot shrink or prove the file.
fn try_optimize_save_as(
    input: &Path,
    expected_pages: usize,
    optimize_lossless: bool,
    excluded: bool,
    store_dir: Option<&Path>,
    dest_dir: Option<&Path>,
    control: Option<&SaveAsOptimize>,
) -> Option<(Scratch, PathBuf)> {
    if excluded || control.is_some_and(SaveAsOptimize::is_skipped) {
        return None;
    }
    let original_bytes = std::fs::metadata(input).ok()?.len();
    if !should_optimize_save_as(
        optimize_lossless,
        crate::jobs::host_tier(),
        original_bytes,
        large_pdf_save_optimize_min_bytes(),
    ) {
        return None;
    }
    let (temp_space, store_space, dest_space) = save_as_optimize_volume_spaces(store_dir, dest_dir);
    if !has_space_for_save_as_optimize_volumes(temp_space, store_space, dest_space, original_bytes)
    {
        return None;
    }
    let _active = match control {
        Some(control) => {
            if !control.enter() {
                return None;
            }
            Some(SaveAsOptimizeGuard(control))
        }
        None => None,
    };
    let stopped = || control.is_some_and(SaveAsOptimize::is_skipped);
    let preflight_scratch = Scratch::create().ok()?;
    let facts = engine::run_cancellable(
        &[input],
        &preflight_scratch,
        json!({"kind": "pdf-operation", "options": {"operation": "conformance", "afterPage": 0}}),
        &stopped,
        |_, _| (),
    )
    .ok()?
    .report["data"]
        .clone();
    if stopped() || !conformance_allows_lossless_save_as(&facts) {
        return None;
    }
    let scratch = Scratch::create().ok()?;
    let rewritten = engine::run_cancellable(
        &[input],
        &scratch,
        json!({"kind": "pdf-structure", "options": {"kind": "strict-lossless-rewrite"}}),
        &stopped,
        |_, _| (),
    )
    .ok()?;
    if stopped() || !structure_report_is_clean(&rewritten.report) {
        return None;
    }
    let candidate = rewritten.output?;
    #[cfg(test)]
    store::drill::point("save-as-candidate-written").ok()?;
    let candidate_bytes = std::fs::metadata(&candidate).ok()?.len();
    if candidate_bytes == 0 || candidate_bytes >= original_bytes {
        return None;
    }
    let verify_scratch = Scratch::create().ok()?;
    let verified = engine::run_cancellable(
        &[input, &candidate],
        &verify_scratch,
        json!({"kind": "pdf-structure", "options": {"kind": "verify-lossless-equivalence"}}),
        &stopped,
        |_, _| (),
    )
    .ok()?;
    if stopped() || !structure_report_is_clean(&verified.report) {
        return None;
    }
    let page_count = usize::try_from(verified.report["pageCount"].as_u64()?).ok()?;
    if page_count == 0 || (expected_pages > 0 && page_count != expected_pages) {
        return None;
    }
    if let Some(control) = control
        && !control.try_adopt()
    {
        return None;
    }
    Some((scratch, candidate))
}

/// The repaired bytes of a Save may lack pages the destination still holds: from now on it stays as it
/// is. A plain Save ends here; the store refuses a Save As that names the same file.
fn keep_incomplete_original(
    document: &mut DocumentDirectory,
    save_as: Option<&Path>,
) -> Result<(), Error> {
    if let Some(destination) = document.state().destination {
        document
            .protect_incomplete_original(Path::new(&destination))
            .map_err(store_error)?;
    }
    if save_as.is_none() {
        return Err(Error::new(
            "save-as",
            "Choose a new file name to save a copy.",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn publish(
    document: &mut DocumentDirectory,
    slot: &Slot,
    save_as: Option<&Path>,
    save_as_expected: Expected,
    deletes: &[Removal],
    (pictures, kept_pictures): (&[SavedPicture], &mut Vec<(String, Arc<str>)>),
    written: &[Entity],
    metadata: &serde_json::Map<String, Value>,
    (pending, during): (&PendingSave, &DuringSave),
    pages: &[PageBox],
    repair: bool,
    optimize_lossless: bool,
    optimize_control: Option<&SaveAsOptimize>,
) -> (Outcome, Result<Saved, Error>, Vec<KeptOriginal>) {
    let base = match slot.base(document) {
        Ok(base) => base,
        Err(error) => return (Outcome::Unwritten, Err(error), Vec::new()),
    };
    // Before the engine writes, which can take long: what the reader approved is the file as it is now.
    let save_as_expected = match save_as {
        Some(target) => match document.approve(target, save_as_expected) {
            Ok(expected) => expected,
            Err(error) => return (Outcome::Unwritten, Err(error.into()), Vec::new()),
        },
        None => save_as_expected,
    };
    let state = document.state();
    let expected = state.current.as_ref().map(|current| current.id);
    let input = base.path.clone();
    // Before the bytes lose them.
    *kept_pictures = keep_pictures(&input, pictures);
    // After a refused publication the working revision already holds every edit: publish it as it is.
    let mut rebuilt = None;
    let output = if deletes.is_empty() && written.is_empty() && metadata.is_empty() {
        // The store would read the destination, which no longer holds the opened bytes.
        matches!(base.kept, Kept::Opened(_)).then(|| (None, input.clone(), Vec::new()))
    } else {
        match write(&input, deletes, written, metadata, pages, Some(slot), None) {
            Ok((scratch, output, bindings)) => Some((Some(scratch), output, bindings)),
            // Bytes that open but take no appended revision (a terminal startxref past where a strict
            // reader looks, `normalizePdfAppendBase`): the edits go on the repaired copy, as the open of a
            // file it cannot read does. A signed or unknown original is not rewritten in place.
            Err(error) if error.code == "corrupt-xref" => {
                if save_as.is_none() && protected::signed_or_inconclusive(&input) {
                    if let Some(destination) = &state.destination
                        && let Err(error) = document.protect_signed_original(Path::new(destination))
                    {
                        return (Outcome::Unwritten, Err(store_error(error)), Vec::new());
                    }
                    return (
                        Outcome::Unwritten,
                        Err(Error::new(
                            "save-as",
                            "Choose a new file name to save a copy.",
                        )),
                        Vec::new(),
                    );
                }
                let repaired = match protected::repaired_copy(&input, Some(pages.len()), &|| false)
                {
                    Ok(repaired) => repaired,
                    Err(error) => return (Outcome::Unwritten, Err(error), Vec::new()),
                };
                if repaired.pages_missing
                    && let Err(error) = keep_incomplete_original(document, save_as)
                {
                    return (Outcome::Unwritten, Err(error), Vec::new());
                }
                let written = write(
                    &repaired.path,
                    deletes,
                    written,
                    metadata,
                    pages,
                    Some(slot),
                    None,
                );
                rebuilt = Some(repaired);
                match written {
                    Ok((scratch, output, bindings)) => Some((Some(scratch), output, bindings)),
                    Err(error) => return (Outcome::Unwritten, Err(error), Vec::new()),
                }
            }
            Err(error) => return (Outcome::Unwritten, Err(error), Vec::new()),
        }
    };
    let (scratch, output, bindings) = match output {
        Some((scratch, output, bindings)) => (scratch, Some(output), bindings),
        None => (None, None, Vec::new()),
    };
    // Repair PDF and Save rebuilds what would publish, the edits included; the rebuild keeps object
    // numbers, so the bindings stand. A copy that fails validation writes nothing.
    let (repaired, output) = if repair && rebuilt.is_none() {
        match protected::repaired_copy(
            output.as_deref().unwrap_or(&input),
            Some(pages.len()),
            &|| false,
        ) {
            Ok(repaired) => {
                if repaired.pages_missing
                    && let Err(error) = keep_incomplete_original(document, save_as)
                {
                    return (Outcome::Unwritten, Err(error), Vec::new());
                }
                (Some(repaired.scratch), Some(repaired.path))
            }
            Err(error) => return (Outcome::Unwritten, Err(error), Vec::new()),
        }
    } else {
        (None, output)
    };
    // Save As runs strict lossless optimization when enabled, skipping protected,
    // decrypted, incomplete, rebuilt, signed, form, archive, incremental-history,
    // damaged, low-disk-space, slow-host large, and user-skipped saves.
    let mut optimized = if let Some(dest_path) = save_as
        && !repair
    {
        let candidate_source = output.as_deref().unwrap_or(&input);
        let excluded = save_as_excluded_by_protection(document, rebuilt.is_some());
        let store_dir = document.path("");
        let dest_dir = dest_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        try_optimize_save_as(
            candidate_source,
            pages.len(),
            optimize_lossless,
            excluded,
            Some(&store_dir),
            Some(dest_dir),
            optimize_control,
        )
    } else {
        None
    };
    if let Err(error) = base.check() {
        return (Outcome::Unwritten, Err(error), Vec::new());
    }
    let opened = match base.kept {
        Kept::Opened(scratch) => Some(scratch),
        Kept::Working(_) | Kept::Destination(_) => None,
    };
    let target_destination = save_as
        .map(Path::to_path_buf)
        .or_else(|| state.destination.as_ref().map(PathBuf::from));
    // Retry only an allocation failure with unchanged working bytes and no outstanding
    // publication. Materializing an unchanged baseline can give it an id without
    // changing byte_revision. Never retry a staged, uncertain or committed write.
    let saved = loop {
        let source = optimized
            .as_ref()
            .map(|(_, path)| path.as_path())
            .or(output.as_deref());
        let commit = if let Some(path) = source {
            let next = document.snapshot().next;
            let (drafts, outgrown) = match during.settle(pending.clone(), bindings.clone(), next) {
                Ok(settled) => settled,
                Err(error) => return (Outcome::Unwritten, Err(error), Vec::new()),
            };
            keep_outgrown(slot, document, &outgrown);
            Some(Mutation {
                drafts: DraftsAfter::Replace(drafts),
                ..Mutation::new(Change::Rewrite {
                    source: if optimized.is_some() {
                        Source::SaveAsCandidate(path)
                    } else {
                        Source::Path(path)
                    },
                    imported: false,
                    open_only: false,
                    destination: None,
                })
            })
        } else {
            None
        };
        let saved = document.save(SaveOptions {
            expected,
            byte_revision: Some(state.byte_revision),
            commit,
            save_as,
            save_as_expected: match &save_as_expected {
                Expected::Any => Expected::Any,
                Expected::Missing => Expected::Missing,
                Expected::New => Expected::New,
                Expected::Version(version) => Expected::Version(version.clone()),
            },
        });
        let allocation_failed = match &saved {
            Err(StoreError::Io(_)) => true,
            Err(StoreError::Publication(failure)) => {
                failure.external_write_committed == Some(false)
                    && failure.pending_publish.is_none()
                    && matches!(failure.cause, StoreError::Io(_))
            }
            _ => false,
        };
        if optimized.is_none()
            || !allocation_failed
            || document.uncertain()
            || document.snapshot().pending_publish.is_some()
            || document.state().byte_revision != state.byte_revision
        {
            break saved;
        }
        optimized = None;
    };
    drop((opened, scratch, repaired, rebuilt, optimized));
    let mut kept_originals = document.take_kept_originals();
    // S2a: once the working revision holds the edits, a failed publication leaves them there.
    let committed = document.state().byte_revision != state.byte_revision;
    let unsaved = |bindings: Vec<Binding>| {
        if committed {
            Outcome::Working(bindings)
        } else {
            Outcome::Unwritten
        }
    };
    match saved {
        Ok(SaveResult::Saved {
            revision,
            sha256,
            kept_original,
            lost_rights,
            acknowledgment_error,
            ..
        }) => {
            slot.replaced.store(false, Ordering::Relaxed);
            if let (Some(dest), Some(kept)) = (&target_destination, &kept_original) {
                kept_originals.push(KeptOriginal::new(
                    dest,
                    kept.clone(),
                    KeptCause::OtherProgram,
                ));
            }
            (
                Outcome::Published(
                    bindings,
                    Receipt {
                        witness: revision
                            .and_then(|revision| revision.witness)
                            .unwrap_or_default(),
                        sha256,
                    },
                ),
                // The window also shows `kept_originals`, so that notice is not lost.
                Ok(match (kept_original, acknowledgment_error) {
                    _ if lost_rights => Saved::LostRights,
                    (Some(kept), _) => Saved::KeptOriginal(kept),
                    (None, Some(_)) => Saved::Unacknowledged,
                    (None, None) => Saved::Done,
                }),
                kept_originals,
            )
        }
        Ok(SaveResult::Conflict { kept_original, .. }) => {
            if let (Some(dest), Some(kept)) = (&target_destination, &kept_original) {
                kept_originals.push(KeptOriginal::new(
                    dest,
                    kept.clone(),
                    KeptCause::OtherProgram,
                ));
            }
            (
                unsaved(bindings),
                Err(Error::new(
                    "conflict",
                    match kept_original {
                        Some(kept) => format!(
                            "The file changed in another program; its version was kept as {}. Use Save As.",
                            kept.file_name().unwrap_or_default().to_string_lossy()
                        ),
                        None => "The file changed in another program. Use Save As.".to_owned(),
                    },
                )),
                kept_originals,
            )
        }
        Ok(SaveResult::Stale { .. }) => (
            unsaved(bindings),
            Err(Error::new("revision", "The document changed.")),
            kept_originals,
        ),
        Ok(SaveResult::NeedsSaveAs) => (
            unsaved(bindings),
            Err(Error::new(
                "save-as",
                "Choose a new file name to save a copy.",
            )),
            kept_originals,
        ),
        Err(StoreError::Publication(failure)) if failure.external_write_committed == Some(true) => {
            (
                Outcome::Published(bindings, Receipt::default()),
                Ok(if save_as.is_some() {
                    Saved::Unadopted
                } else {
                    Saved::Unacknowledged
                }),
                kept_originals,
            )
        }
        Err(error) => {
            let baseline = if save_as.is_none() {
                state.baseline.as_deref()
            } else {
                None
            };
            let error = save_error(error, target_destination.as_deref(), baseline);
            (unsaved(bindings), Err(error), kept_originals)
        }
    }
}

/// Runs one engine job of a write. A copy for output can be stopped, a Save cannot.
fn run_engine(
    inputs: &[&Path],
    scratch: &Scratch,
    job: Value,
    stop: Option<&Stop>,
) -> Result<engine::Outcome, Error> {
    match stop {
        Some(stop) => engine::run_cancellable(inputs, scratch, job, &|| stop.stopped(), |_, _| ()),
        None => engine::run(inputs, scratch, job),
    }
}

/// The engine writes the frozen edits onto `input`; the result lives in the returned scratch. A picture
/// Undo brought back goes to its image object in the file, which an optimized or repaired file has lost:
/// then its own copy is written. Without a copy the refusal names the picture.
fn write(
    input: &Path,
    deletes: &[Removal],
    written: &[Entity],
    metadata: &serde_json::Map<String, Value>,
    pages: &[PageBox],
    slot: Option<&Slot>,
    stop: Option<&Stop>,
) -> Result<(Scratch, PathBuf, Vec<Binding>), Error> {
    let stopped = || stop.is_some_and(Stop::stopped);
    write_all(input, deletes, written, metadata, pages, slot, stop)
        .or_else(|error| {
            // A stopped copy says nothing about its pictures.
            if stopped() {
                return Err(error);
            }
            let error = match with_own_pictures(written) {
                Some(copies) => {
                    match write_all(input, deletes, &copies, metadata, pages, slot, stop) {
                        Ok(saved) => return Ok(saved),
                        Err(cancelled) if stopped() => return Err(cancelled),
                        Err(_) => error,
                    }
                }
                None => error,
            };
            Err(lost_picture(input, written, pages, &error, stop).unwrap_or(error))
        })
        .map_err(|error| match slot {
            // The engine writes a whole new copy there first.
            Some(_) if error.user_reason.is_none() && !stopped() => {
                let needed = std::fs::metadata(input).map_or(0, |file| file.len());
                name_full_disk(error, &std::env::temp_dir(), needed)
            }
            _ => error,
        })
}

/// Only the system's own refusal proves a full disk. Less room than the `needed` bytes is a hint beside
/// the real error.
fn name_full_disk(mut error: Error, folder: &Path, needed: u64) -> Error {
    if is_full_disk(&error.message) {
        return Error::new(
            "temporary-disk-full",
            format!(
                "Nothing was written. Your edits are still open. {}",
                error.message
            ),
        )
        .with_reason(crate::engine::UserReason::TemporaryDiskFull(
            folder.to_owned(),
        ));
    }
    if store::installed::available_space(folder).is_ok_and(|free| free < needed) {
        error.message = format!(
            "{} The disk with this folder may also be short of space: {}",
            error.message,
            folder.display()
        );
    }
    error
}

/// The engine is another process: of its I/O error only the text comes back, which ends with the number
/// the system gave.
fn is_full_disk(message: &str) -> bool {
    use std::io::{Error, ErrorKind::*};
    message
        .rsplit_once("(os error ")
        .and_then(|(_, number)| number.split_once(')')?.0.parse().ok())
        .is_some_and(|number| {
            matches!(
                Error::from_raw_os_error(number).kind(),
                StorageFull | QuotaExceeded
            )
        })
}

/// Whether Undo brought this picture back after a Save had deleted it.
fn is_restored_picture(entity: &Entity) -> bool {
    entity.kind == Kind::PlacedImage
        && entity.identity.pdf_ref.is_none()
        && entity.saved_object().is_some()
}

/// The first restored picture that is neither in the file nor kept. The engine's refusal does not say
/// which one it means, and a full disk refuses too: the file must take another picture in its place.
fn lost_picture(
    input: &Path,
    written: &[Entity],
    pages: &[PageBox],
    refusal: &Error,
    stop: Option<&Stop>,
) -> Option<Error> {
    let takes = |picture: &Entity| {
        let alone = std::slice::from_ref(picture);
        let metadata = serde_json::Map::new();
        write_all(input, &[], alone, &metadata, pages, None, stop).is_ok()
    };
    let lost = written.iter().find(|entity| {
        if !is_restored_picture(entity) || entity.image_data.is_some() || takes(entity) {
            return false;
        }
        let mut pixel = std::io::Cursor::new(Vec::new());
        let drawn = image::RgbaImage::new(1, 1).write_to(&mut pixel, image::ImageFormat::Png);
        let mut other = (*entity).clone();
        other.fields.insert(
            "image".into(),
            raster_record(pixel.get_ref(), "image/png", 1, 1),
        );
        other.detach_image_data();
        drawn.is_ok() && takes(&other)
    })?;
    let page = lost.page_index as usize + 1;
    Some(
        Error::new(
            "image",
            format!(
                "The restored picture on page {page} is not in the file any more: {}",
                refusal.message
            ),
        )
        .with_reason(crate::engine::UserReason::PictureLost(page)),
    )
}

/// A restored picture as a new one of its kept copy; `None` for any other annotation.
fn own_picture(entity: &Entity) -> Option<Entity> {
    if !is_restored_picture(entity) {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(entity.image_data_base64()?)
        .ok()?;
    let mut copy = entity.clone();
    copy.fields
        .insert("image".into(), stored_raster(&bytes).ok()?);
    copy.detach_image_data();
    Some(copy)
}

/// `written` with every restored picture as a new one of its kept copy; `None` without such a picture.
fn with_own_pictures(written: &[Entity]) -> Option<Vec<Entity>> {
    let own: Vec<Option<Entity>> = written.iter().map(own_picture).collect();
    own.iter().any(Option::is_some).then(|| {
        own.into_iter()
            .zip(written)
            .map(|(own, entity)| own.unwrap_or_else(|| entity.clone()))
            .collect()
    })
}

fn write_all(
    input: &Path,
    deletes: &[Removal],
    written: &[Entity],
    metadata: &serde_json::Map<String, Value>,
    pages: &[PageBox],
    slot: Option<&Slot>,
    stop: Option<&Stop>,
) -> Result<(Scratch, PathBuf, Vec<Binding>), Error> {
    let named = |error: Error, written: &[Entity]| match stop {
        Some(stop) if stop.stopped() => error,
        _ => unwritable_picture(written).unwrap_or(error),
    };
    let targets = resolve_targets(input, deletes, stop)?;
    let mut batches = kinds::batches(written, &targets, metadata).into_iter();
    let first = batches
        .next()
        .ok_or_else(|| Error::new("save", "There are no pending edits to save"))?;
    let mut payload = kinds::payload(first.written, first.deletes, pages)?;
    if let Value::Object(map) = &mut payload {
        map.extend(first.metadata);
    }
    let (mut scratch, mut output, mut bindings) =
        write_batch(input, first.written, payload, pages, slot, stop)
            .map_err(|error| named(error, first.written))?;
    // Each append reads its predecessor's private PDF. Only the last one reaches
    // the store, after every batch has returned its new object references.
    for batch in batches {
        let mut payload = kinds::payload(batch.written, batch.deletes, pages)?;
        if let Value::Object(map) = &mut payload {
            map.extend(batch.metadata);
        }
        let (next, path, created) = write_batch(&output, batch.written, payload, pages, slot, stop)
            .map_err(|error| named(error, batch.written))?;
        scratch = next;
        output = path;
        bindings.extend(created);
    }
    Ok((scratch, output, bindings))
}

/// Drafts can hold pictures that earlier versions placed without `save_writes`. The engine's refusal
/// does not say which one it means.
fn unwritable_picture(written: &[Entity]) -> Option<Error> {
    let picture = written.iter().find(|entity| {
        entity.kind == Kind::PlacedImage
            && entity.identity.pdf_ref.is_none()
            && entity.image_data_base64().is_some_and(|data| {
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_or(true, |bytes| {
                        !save_writes(&bytes, entity.fields["image"]["mimeType"] == "image/jpeg")
                    })
            })
    })?;
    let side = |name: &str| picture.fields["image"][name].as_u64().unwrap_or(0) as usize;
    let (page, width, height) = (
        picture.page_index as usize + 1,
        side("width"),
        side("height"),
    );
    Some(
        Error::new(
            "image",
            format!("The picture on page {page} ({width} x {height} pixels) cannot be saved."),
        )
        .with_reason(crate::engine::UserReason::PictureUnwritable {
            page,
            width,
            height,
        }),
    )
}

fn write_batch(
    input: &Path,
    written: &[Entity],
    mut payload: Value,
    pages: &[PageBox],
    slot: Option<&Slot>,
    stop: Option<&Stop>,
) -> Result<(Scratch, PathBuf, Vec<Binding>), Error> {
    let scratch = Scratch::create()?;
    let source = match (
        slot,
        payload.get_mut("textBoxes").and_then(Value::as_array_mut),
    ) {
        (Some(slot), Some(boxes)) => slot.restore_labels(
            boxes
                .iter_mut()
                .zip(written.iter().filter(|e| e.kind == Kind::TextBox)),
            |index| pages.get(index as usize).copied(),
            &scratch,
        )?,
        _ => None,
    };
    let mut inputs = vec![input];
    inputs.extend(source.as_deref());
    payload["modifiedAt"] = modified_at().into();
    let job = json!({"kind": "pdf-operation", "options": {
        "operation": "saveMutations", "payload": payload
    }});
    let result = run_engine(&inputs, &scratch, job, stop)?;
    let output = result
        .output
        .ok_or_else(|| Error::new("save", "No edited PDF was produced"))?;
    let bytes = File::open(&output)?.metadata()?.len();
    if bytes == 0 || result.report["bytes"] != bytes || result.report["appended"] != true {
        return Err(Error::new("protocol", "Incomplete PDF save result"));
    }
    let bindings = bindings(&result.report["data"], written)?;
    Ok((scratch, output, bindings))
}

/// The writer's identity report, checked before publication: every annotation it created is bound once,
/// and nothing else. An unbound creation must not advance the save frontier or lose the draft. Saved
/// annotations edited in place keep their object.
fn bindings(report: &Value, written: &[Entity]) -> Result<Vec<Binding>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Reported {
        annotation_id: String,
        pdf_ref: String,
    }
    let reported: Vec<Reported> = match report {
        Value::Null => Vec::new(),
        other => serde_json::from_value(other.clone())
            .map_err(|_| Error::new("protocol", "Malformed identity report"))?,
    };
    let mut bindings = Vec::new();
    for entity in written
        .iter()
        .filter(|entity| entity.identity.pdf_ref.is_none())
    {
        let id = &entity.identity.id;
        // The writer names a shape by its stable key, `evb-shape:` and the identity when that lacks it.
        let key = (entity.kind == crate::history::annotations::Kind::Shape)
            .then(|| kinds::stable_key(id));
        let mut found = reported
            .iter()
            .filter(|r| r.annotation_id == *id || Some(&r.annotation_id) == key.as_ref());
        let (Some(binding), None) = (found.next(), found.next()) else {
            return Err(Error::new(
                "revision",
                "Cannot identify the saved annotations",
            ));
        };
        let pdf_ref = crate::history::plan::normalize_object_ref(Some(&binding.pdf_ref))
            .ok_or_else(|| Error::new("protocol", "Malformed identity report"))?;
        bindings.push(Binding {
            annotation_id: id.clone(),
            pdf_ref,
        });
    }
    Ok(bindings)
}

fn write_error_code(error: &std::io::Error) -> &'static str {
    use std::io::ErrorKind::*;
    match error.kind() {
        _ if cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33)) => "file-busy",
        ResourceBusy | ExecutableFileBusy | WouldBlock => "file-busy",
        PermissionDenied | ReadOnlyFilesystem => "permission-denied",
        StorageFull | QuotaExceeded => "disk-full",
        _ => "publication",
    }
}

fn save_error(error: StoreError, target: Option<&Path>, baseline: Option<&str>) -> Error {
    // On Windows a reader may allow writing but deny rename. The store
    // keeps its journal after staging. Only name the lock when the file
    // still matches the original. Otherwise the outcome remains unknown.
    if let StoreError::Publication(failure) = &error
        && failure.external_write_committed.is_none()
        && let StoreError::Io(cause) = &failure.cause
        && write_error_code(cause) == "file-busy"
        && let (Some(path), Some(baseline)) = (target, baseline)
        && let Ok(found) = store::witness::path_fact(path)
        && store::witness::same(found.as_deref(), Some(baseline))
    {
        return Error::new("file-busy", cause);
    }
    let mut error = store_error(error);
    // As in Stable, distinguish an unwritable file from its folder only
    // after a denial. The store's probe never creates or truncates.
    if error.code == "permission-denied"
        && target.is_some_and(|path| {
            store::publication::assert_writable(path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
        })
    {
        error.code = "file-read-only".into();
    }
    error
}

/// `folder` is one of the app's own. Every Save goes through it, also one to another disk.
fn app_disk_full(folder: &Path, cause: &impl std::fmt::Display) -> Error {
    Error::new(
        "app-disk-full",
        format!("Nothing was written. Your edits are still open. {cause}"),
    )
    .with_reason(crate::engine::UserReason::AppDiskFull(folder.to_owned()))
}

/// The folder of the store that had no room.
fn full_store(error: &StoreError) -> Option<&Path> {
    match error {
        StoreError::Io(error) => store::fsio::folder_of(error),
        StoreError::Publication(failure) if failure.external_write_committed == Some(false) => {
            full_store(&failure.cause)
        }
        _ => None,
    }
}

pub(crate) fn store_error(error: StoreError) -> Error {
    if let Some(folder) = full_store(&error) {
        return app_disk_full(folder, &error);
    }
    match error {
        StoreError::SignedOriginal => Error::new(
            "signed-original",
            "That file is a signed original. Choose another name.",
        ),
        StoreError::IncompleteOriginal => Error::new(
            "incomplete-original",
            "The damaged original may hold more pages. Choose another name.",
        ),
        StoreError::NameTaken => Error::new(
            "name-taken",
            "A file with this name is already there. Choose another name.",
        ),
        StoreError::ReservedTarget(_) => Error::new(
            "reserved-target",
            "The file cannot be saved there. Choose another folder.",
        ),
        StoreError::Publication(failure) => match failure.external_write_committed {
            Some(false) => Error::new(
                match &failure.cause {
                    StoreError::Io(error) => write_error_code(error),
                    _ => "publication",
                },
                format!("Nothing was written. {}", failure.cause),
            ),
            _ => Error::new(
                "publication",
                format!("The save may not have completed. {}", failure.cause),
            )
            .with_reason(crate::engine::UserReason::PublicationUncertain),
        },
        StoreError::Uncertain(reason) => {
            Error::new("store", reason).with_reason(crate::engine::UserReason::ChangeUncertain)
        }
        other => Error::new("store", other),
    }
}

// Find each deletion by durable /NM on the actual latest copy; an annotation without a usable /NM by the
// object its identity is bound to, which must still be an annotation of its page there.
fn resolve_targets(
    source: &Path,
    removals: &[Removal],
    stop: Option<&Stop>,
) -> Result<Vec<Target>, Error> {
    if removals.is_empty() {
        return Ok(Vec::new());
    }
    let job = json!({"kind": "pdf-operation", "options": {"operation": "annotationNameIndex"}});
    let scratch = Scratch::create()?;
    let result = run_engine(&[source], &scratch, job, stop)?;
    let index = result
        .output
        .ok_or_else(|| Error::new("protocol", "Missing annotation index"))?;
    let mut lines = BufReader::new(File::open(index)?).lines();
    let header = lines
        .next()
        .transpose()?
        .ok_or_else(|| Error::new("protocol", "Empty annotation index"))?;
    let header: Value = serde_json::from_str(&header).map_err(|e| Error::new("protocol", e))?;
    if header["format"] != "evb-pdf-annotation-name-index" || header["schemaVersion"] != 1 {
        return Err(Error::new("protocol", "Unknown annotation index format"));
    }
    match_removals(lines, removals)
}

/// Finds each removal in the chunks of an annotation name index.
fn match_removals(
    chunks: impl Iterator<Item = std::io::Result<String>>,
    removals: &[Removal],
) -> Result<Vec<Target>, Error> {
    #[derive(Deserialize)]
    struct Chunk {
        entries: Vec<Entry>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        name: Option<String>,
        page_index: u32,
        object_number: u32,
        generation_number: u16,
    }
    #[derive(Clone, Default)]
    struct Found {
        named: Option<Target>,
        /// Another annotation of the page has the name too. Then only the bound object with that
        /// name is the right one.
        shared: bool,
        object: Option<Target>,
        named_object: Option<Target>,
    }
    let mut found = vec![Found::default(); removals.len()];
    for chunk in chunks {
        let chunk: Chunk = serde_json::from_str(&chunk?).map_err(|e| Error::new("protocol", e))?;
        for entry in chunk.entries {
            let target = Target {
                page_index: entry.page_index,
                object_number: entry.object_number,
                generation_number: entry.generation_number,
            };
            for (found, removal) in found.iter_mut().zip(removals) {
                if entry.page_index != removal.identity.page_index || entry.object_number == 0 {
                    continue;
                }
                let named = entry.name.as_ref() == Some(&removal.identity.name);
                if named {
                    found.shared = found.named.replace(target).is_some();
                }
                if kinds::object(removal.pdf_ref.as_deref())
                    == Some((entry.object_number, entry.generation_number))
                {
                    found.object = Some(target);
                    found.named_object = named.then_some(target);
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::with_capacity(found.len());
    let mut targets = Vec::with_capacity(found.len());
    for found in found {
        let target = if found.shared {
            found
                .named_object
                .ok_or_else(|| Error::new("revision", "Ambiguous saved annotation"))?
        } else {
            found
                .named
                .or(found.object)
                .ok_or_else(|| Error::new("revision", "Cannot identify the saved annotations"))?
        };
        if seen.insert(target) {
            targets.push(target);
        }
    }
    Ok(targets)
}

const ACCEPTED_IMAGES: &str = "Choose a PNG, JPEG, WebP, TIFF, GIF, BMP, ICO or SVG image.";
/// The largest image a placement takes (Electron's `ANNOTATION_RASTER_MAX_BYTES`).
const MAX_RASTER: usize = kinds::limits::PLACED_IMAGE_BYTES;
/// The largest image file read. A TIFF or BMP often holds bare pixels: as a PNG it is far smaller.
const MAX_IMAGE_FILE: usize = 4 * MAX_RASTER;
/// The most pixels a placed image may have: Save refuses a larger one (`placed_image_raster.rs`), and
/// with it every other change of the document.
const MAX_IMAGE_PIXELS: u64 = 80_000_000;

/// A validated PNG or JPEG prepared off the UI thread: keeps original bytes and starting
/// rotation (`0`, `90`, `180`, `270`) for upright and plain quarter-turn EXIF tags, and
/// bakes pixels to PNG only for the four mirrored EXIF orientations.
pub(crate) struct PreparedImage {
    pub raster: Value,
    pub rotation: u16,
    /// The picture's own width and height: the raster's, except for a drawn SVG.
    pub size: [f64; 2],
}

fn raster_record(bytes: &[u8], mime: &str, width: u32, height: u32) -> Value {
    let sha256: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    json!({"kind": "raster", "mimeType": mime,
        "dataBase64": base64::engine::general_purpose::STANDARD.encode(bytes),
        "byteLength": bytes.len(), "sha256": sha256, "width": width, "height": height})
}

/// File name endings of the formats `places_image` and `svg` take, for the picker.
pub(crate) const IMAGE_EXTENSIONS: [&str; 11] = [
    "png", "jpg", "jpeg", "webp", "tif", "tiff", "gif", "bmp", "ico", "svg", "svgz",
];

pub(crate) fn places_image(format: image::ImageFormat) -> bool {
    use image::ImageFormat::*;
    matches!(format, Png | Jpeg | WebP | Tiff | Gif | Bmp | Ico)
}

/// Whether a GIF block follows the header and its colour table. Any bytes after the signature read as
/// a picture size, so without this other data would be called too large.
fn gif_has_block(bytes: &[u8]) -> bool {
    let table: usize = match bytes.get(10) {
        Some(flags) if flags & 0x80 != 0 => 3 << ((flags & 7) + 1),
        _ => 0,
    };
    matches!(bytes.get(13 + table), Some(0x21 | 0x2C | 0x3B))
}

/// Whether Save writes a PNG or JPEG as it is (`build_placed_raster_streams` in `pdf-page-ops`). It
/// refuses the whole document for one it does not.
fn save_writes(bytes: &[u8], jpeg: bool) -> bool {
    if jpeg {
        return jpeg_components(bytes).is_some_and(|count| matches!(count, 1 | 3));
    }
    let whole = || -> Result<(), png::DecodingError> {
        let mut decoder = png::Decoder::new_with_limits(
            std::io::Cursor::new(bytes),
            png::Limits { bytes: MAX_RASTER },
        );
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info()?;
        while reader.next_row()?.is_some() {}
        reader.finish()
    };
    whole().is_ok()
}

/// The colour components of a JPEG with 8 bits each, from its frame header.
fn jpeg_components(bytes: &[u8]) -> Option<u8> {
    let mut at = 2;
    loop {
        at += bytes.get(at..)?.iter().position(|byte| *byte == 0xFF)?;
        at += bytes[at..].iter().position(|byte| *byte != 0xFF)?;
        let marker = bytes[at];
        at += 1;
        match marker {
            0xD9 => return None,
            0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]));
        let segment = bytes.get(at + 2..at + length.max(2))?;
        // Every start of a frame, but not the three tables among them.
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            return (*segment.first()? == 8).then(|| segment.get(5).copied())?;
        }
        at += length.max(2);
    }
}

enum IconPicture<'a> {
    Png(&'a [u8]),
    /// The icon with this picture as its only one.
    Alone(Vec<u8>),
}

/// The largest picture of an icon with several, of equal ones the one with the most colours, as Windows
/// and browsers choose it. The decoder would take the most colours first, so a small picture before a
/// large one. `None` when there is nothing to choose or the entry is damaged.
fn largest_icon(bytes: &[u8]) -> Option<IconPicture<'_>> {
    const HEADER: usize = 6;
    const ENTRY: usize = 16;
    let count = usize::from(u16::from_le_bytes([*bytes.get(4)?, *bytes.get(5)?]));
    let entries = bytes.get(HEADER..HEADER + count * ENTRY)?;
    let side = |byte: u8| if byte == 0 { 256 } else { u32::from(byte) };
    let entry = entries.as_chunks::<ENTRY>().0.iter().max_by_key(|entry| {
        (
            side(entry[0]) * side(entry[1]),
            u16::from_le_bytes([entry[6], entry[7]]),
        )
    })?;
    let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
    let (length, start) = (number(8), number(12));
    let picture = bytes.get(start..start.checked_add(length)?)?;
    if image::guess_format(picture).ok() == Some(image::ImageFormat::Png) {
        return Some(IconPicture::Png(picture));
    }
    (count > 1).then(|| {
        let mut icon = bytes.to_vec();
        icon[4..HEADER].copy_from_slice(&1_u16.to_le_bytes());
        icon[HEADER..HEADER + ENTRY].copy_from_slice(entry);
        IconPicture::Alone(icon)
    })
}

/// Reads the picture formats `ACCEPTED_IMAGES` names and resolves EXIF orientation; those a PDF does
/// not hold as they are become a PNG. Runs on a worker thread: conversion never blocks the UI thread.
pub(crate) fn prepare_image(bytes: &[u8]) -> Result<PreparedImage, Error> {
    use image::{ImageDecoder as _, metadata::Orientation};

    let refuse =
        || Error::new("image", ACCEPTED_IMAGES).with_reason(crate::engine::UserReason::ImageFormat);
    let too_large = || {
        Error::new("image", "This image is too large to place.")
            .with_reason(crate::engine::UserReason::ImageTooLarge)
    };
    if bytes.len() > MAX_IMAGE_FILE {
        return Err(too_large());
    }
    if crate::svg::is_svg(bytes) {
        use crate::svg::{Drawn, Refused, drawn};
        let Drawn { png, size } = drawn(bytes)?.map_err(|refused| match refused {
            Refused::Unreadable => refuse(),
            Refused::TooLarge => too_large(),
            Refused::Html => Error::new(
                "image",
                "This SVG contains HTML text that cannot be placed. Export it as a PNG image.",
            )
            .with_reason(crate::engine::UserReason::ImageHtml),
        })?;
        return Ok(PreparedImage {
            size: size.map(f64::from),
            ..prepare_image(&png)?
        });
    }
    let format = image::guess_format(bytes).map_err(|_| refuse())?;
    if !places_image(format) || (format == image::ImageFormat::Gif && !gif_has_block(bytes)) {
        return Err(refuse());
    }
    if format == image::ImageFormat::Ico
        && let Some(picture) = largest_icon(bytes)
    {
        // A PNG in an icon is a whole file of its own.
        return match picture {
            IconPicture::Png(png) => prepare_image(png),
            IconPicture::Alone(icon) => prepare_image(&icon),
        };
    }
    let direct_mime = match format {
        image::ImageFormat::Png => Some("image/png"),
        image::ImageFormat::Jpeg => Some("image/jpeg"),
        _ => None,
    };
    if direct_mime.is_some() && bytes.len() > MAX_RASTER {
        return Err(too_large());
    }
    let mut decoder = image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
        .into_decoder()
        .map_err(|_| refuse())?;
    let (width, height) = decoder.dimensions();
    if width == 0
        || height == 0
        || width > 32_768
        || height > 32_768
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
    {
        return Err(too_large());
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    // The others become a PNG, or are damaged.
    if let Some(mime) = direct_mime.filter(|mime| save_writes(bytes, *mime == "image/jpeg")) {
        match orientation {
            Orientation::NoTransforms => {
                return Ok(PreparedImage {
                    raster: raster_record(bytes, mime, width, height),
                    rotation: 0,
                    size: [width, height].map(f64::from),
                });
            }
            Orientation::Rotate90 => {
                return Ok(PreparedImage {
                    raster: raster_record(bytes, mime, width, height),
                    rotation: 90,
                    size: [width, height].map(f64::from),
                });
            }
            Orientation::Rotate180 => {
                return Ok(PreparedImage {
                    raster: raster_record(bytes, mime, width, height),
                    rotation: 180,
                    size: [width, height].map(f64::from),
                });
            }
            Orientation::Rotate270 => {
                return Ok(PreparedImage {
                    raster: raster_record(bytes, mime, width, height),
                    rotation: 270,
                    size: [width, height].map(f64::from),
                });
            }
            _ => {}
        }
    }
    let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(|_| {
        Error::new("image", "This image file is damaged and cannot be placed.")
            .with_reason(crate::engine::UserReason::ImageDamaged)
    })?;
    decoded.apply_orientation(orientation);
    let (out_w, out_h) = (decoded.width(), decoded.height());
    if out_w == 0 || out_h == 0 || out_w > 32_768 || out_h > 32_768 {
        return Err(refuse());
    }
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|_| refuse())?;
    if png.len() > MAX_RASTER {
        return Err(too_large());
    }
    Ok(PreparedImage {
        raster: raster_record(&png, "image/png", out_w, out_h),
        rotation: 0,
        size: [out_w, out_h].map(f64::from),
    })
}

/// A PNG or JPEG as the raster record drafts and Save carry: bytes, digest and pixel size.
#[cfg(test)]
pub(crate) fn raster(bytes: &[u8]) -> Result<Value, Error> {
    Ok(prepare_image(bytes)?.raster)
}

/// Reads and prepares an image file for placement, bounded; runs on a worker.
pub(crate) fn read_image(path: &Path) -> Result<PreparedImage, Error> {
    use std::io::Read;
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_IMAGE_FILE as u64 + 1)
        .read_to_end(&mut bytes)?;
    prepare_image(&bytes)
}

/// A FreeText note's PDF rectangle on its page.
fn note_rect(entity: &Entity, pages: &[PageBox]) -> Option<[f64; 4]> {
    let page = *pages.get(entity.page_index as usize)?;
    let rect = kinds::bounds(entity)?;
    let rotation = entity
        .fields
        .get("rotation")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let upright = geometry::label_page(page, rotation as u16);
    rect.label_in(page, upright).pdf(upright).ok()
}

fn unique_name() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("evb-{:016x}", RandomState::new().hash_one(()))
}

#[cfg(test)]
mod save_as_optimize_tests {
    use super::*;
    use crate::jobs::HostTier;

    #[test]
    fn save_as_optimization_policy_honors_off_and_low_tier_large_limit() {
        let min = LARGE_PDF_SAVE_OPTIMIZE_MIN_BYTES;
        // Off really means off across every host tier and file size.
        for tier in [HostTier::Low, HostTier::Medium, HostTier::High] {
            for size in [1024, min - 1, min, min * 4] {
                assert!(
                    !should_optimize_save_as(false, tier, size, min),
                    "off must never optimize ({tier:?}, {size} bytes)"
                );
            }
        }

        // Empty files are never optimized.
        assert!(!should_optimize_save_as(true, HostTier::High, 0, min));

        // On optimizes small/medium files on every tier, and large files on Medium/High only.
        assert!(should_optimize_save_as(true, HostTier::Low, 1024, min));
        assert!(should_optimize_save_as(true, HostTier::Low, min - 1, min));
        assert!(
            !should_optimize_save_as(true, HostTier::Low, min, min),
            "slow computers skip large files"
        );
        assert!(!should_optimize_save_as(true, HostTier::Low, min * 4, min));
        assert!(should_optimize_save_as(true, HostTier::Medium, 1024, min));
        assert!(should_optimize_save_as(true, HostTier::Medium, min, min));
        assert!(should_optimize_save_as(true, HostTier::High, min * 8, min));
    }

    #[test]
    fn save_as_optimization_requires_enough_free_disk_space_per_volume() {
        let headroom = SAVE_AS_OPTIMIZE_FREE_HEADROOM_BYTES;
        let gib = 1024 * 1024 * 1024u64;

        // Shared volume (unknown or matching volume ID) requires 3 live copies + headroom.
        assert!(!has_space_for_save_as_optimize(None, 1024));
        assert!(!has_space_for_save_as_optimize(Some(headroom), 1));
        assert!(!has_space_for_save_as_optimize(
            Some(headroom + 3 * 1024 - 1),
            1024
        ));
        assert!(has_space_for_save_as_optimize(
            Some(headroom + 3 * 1024),
            1024
        ));
        assert!(
            !has_space_for_save_as_optimize(Some(2 * gib + headroom), gib),
            "2.25 GiB free must NOT admit a 1 GiB Save As optimization on a shared volume"
        );
        assert!(
            !has_space_for_save_as_optimize(Some(3 * gib + headroom - 1), gib),
            "just below 3 copies + headroom must not admit"
        );
        assert!(has_space_for_save_as_optimize(
            Some(3 * gib + headroom),
            gib
        ));

        // Two copies on volume 1 (temp + store), one copy on volume 2 (dest).
        let v1_ok = Some(VolumeSpace {
            volume_id: Some(1),
            available_bytes: 2 * gib + headroom,
        });
        let v1_short = Some(VolumeSpace {
            volume_id: Some(1),
            available_bytes: 2 * gib + headroom - 1,
        });
        let v2_ok = Some(VolumeSpace {
            volume_id: Some(2),
            available_bytes: gib + headroom,
        });
        let v2_short = Some(VolumeSpace {
            volume_id: Some(2),
            available_bytes: gib + headroom - 1,
        });
        assert!(has_space_for_save_as_optimize_volumes(
            v1_ok, v1_ok, v2_ok, gib
        ));
        assert!(!has_space_for_save_as_optimize_volumes(
            v1_short, v1_ok, v2_ok, gib
        ));
        assert!(!has_space_for_save_as_optimize_volumes(
            v1_ok, v1_ok, v2_short, gib
        ));

        // Three distinct volumes require 1 copy + headroom on each.
        let v1_one = Some(VolumeSpace {
            volume_id: Some(1),
            available_bytes: gib + headroom,
        });
        let v2_one = Some(VolumeSpace {
            volume_id: Some(2),
            available_bytes: gib + headroom,
        });
        let v3_one = Some(VolumeSpace {
            volume_id: Some(3),
            available_bytes: gib + headroom,
        });
        assert!(has_space_for_save_as_optimize_volumes(
            v1_one, v2_one, v3_one, gib
        ));
        assert!(!has_space_for_save_as_optimize_volumes(
            v1_one, None, v3_one, gib
        ));
    }

    #[test]
    fn save_as_structure_report_cleanliness_and_protection_exclusion() {
        assert!(structure_report_is_clean(&json!({
            "pageCount": 1,
            "warnings": []
        })));
        assert!(structure_report_is_clean(&json!({
            "pageCount": 1,
            "warnings": [],
            "pagesMissing": false
        })));
        assert!(!structure_report_is_clean(&json!({"pageCount": 1})));
        assert!(!structure_report_is_clean(&json!({
            "pageCount": 1,
            "warnings": ["PDF file is damaged, recovered cross-reference table"]
        })));
        assert!(!structure_report_is_clean(&json!({
            "pageCount": 1,
            "warnings": [],
            "pagesMissing": true
        })));

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        let pdf = dir.path().join("orig.pdf");
        std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();

        let plain = DocumentDirectory::create(
            &store,
            Name::File("orig.pdf"),
            None,
            Init::Destination(&pdf),
        )
        .unwrap();
        assert!(!save_as_excluded_by_protection(&plain, false));
        assert!(save_as_excluded_by_protection(&plain, true));

        let decrypted = DocumentDirectory::create(
            &store,
            Name::File("dec.pdf"),
            None,
            Init::Prepared(&pdf, crate::store::manifest::PreparedOpen::Decrypted),
        )
        .unwrap();
        assert!(save_as_excluded_by_protection(&decrypted, false));

        let repaired = DocumentDirectory::create(
            &store,
            Name::File("repaired.pdf"),
            None,
            Init::Prepared(&pdf, crate::store::manifest::PreparedOpen::Repaired),
        )
        .unwrap();
        assert!(save_as_excluded_by_protection(&repaired, false));

        let incomplete = DocumentDirectory::create(
            &store,
            Name::File("inc.pdf"),
            None,
            Init::Prepared(&pdf, crate::store::manifest::PreparedOpen::Incomplete),
        )
        .unwrap();
        assert!(save_as_excluded_by_protection(&incomplete, false));

        let mut protected_signed = DocumentDirectory::create(
            &store,
            Name::File("signed.pdf"),
            None,
            Init::Destination(&pdf),
        )
        .unwrap();
        protected_signed.protect_signed_original(&pdf).unwrap();
        assert!(save_as_excluded_by_protection(&protected_signed, false));
    }

    #[test]
    fn save_as_conformance_preflight_skips_signed_encrypted_form_and_archive_files() {
        let plain = json!({
            "isSigned": false,
            "isEncrypted": false,
            "hasXfa": false,
            "hasAcroForm": false,
            "hasAcroFormFields": false,
            "pdfaLevel": null,
            "pdfaMetadataReason": "absent"
        });
        assert!(conformance_allows_lossless_save_as(&plain));

        // Fail closed when facts are missing.
        for key in plain.as_object().unwrap().keys() {
            let mut partial = plain.clone();
            partial.as_object_mut().unwrap().remove(key);
            assert!(
                !conformance_allows_lossless_save_as(&partial),
                "missing {key}"
            );
        }

        for (name, patch) in [
            ("signed", json!({"isSigned": true})),
            ("encrypted", json!({"isEncrypted": true})),
            ("xfa", json!({"hasXfa": true})),
            ("acroform", json!({"hasAcroForm": true})),
            (
                "acroform-null-fields",
                json!({"hasAcroForm": true, "hasAcroFormFields": null}),
            ),
            ("acroform-fields", json!({"hasAcroFormFields": true})),
            ("unknown-fields", json!({"hasAcroFormFields": null})),
            ("unknown-metadata", json!({"pdfaMetadataReason": "unknown"})),
            ("pdfa", json!({"pdfaLevel": "PDF/A-2b"})),
            ("pdfa-too-large", json!({"pdfaMetadataReason": "too-large"})),
            ("pdfa-malformed", json!({"pdfaMetadataReason": "malformed"})),
        ] {
            let mut facts = plain.clone();
            for (k, v) in patch.as_object().unwrap() {
                facts[k] = v.clone();
            }
            assert!(
                !conformance_allows_lossless_save_as(&facts),
                "{name} must be skipped by Save As optimization"
            );
        }
    }

    #[test]
    fn save_as_optimize_control_atomically_arbitrates_skip_and_adoption() {
        // Normal active -> finished lifecycle.
        let (control, mut rx) = SaveAsOptimize::new();
        assert!(!control.is_active());
        assert!(!control.is_skipped());
        assert!(!control.is_adopted());
        {
            assert!(control.enter());
            let _guard = SaveAsOptimizeGuard(&control);
            assert!(control.is_active());
            assert!(rx.try_recv().is_ok());
        }
        assert!(!control.is_active());
        assert!(rx.try_recv().is_ok());
        assert!(!control.skip(), "finished run cannot transition to skipped");

        // Skip before enter prevents activation and adoption.
        let (pre_skip, _rx) = SaveAsOptimize::new();
        assert!(pre_skip.skip());
        assert!(pre_skip.is_skipped());
        assert!(!pre_skip.enter(), "skipped control must not activate");
        assert!(!pre_skip.try_adopt());

        // Skip during active wins over subsequent try_adopt.
        let (mid_skip, mut rx) = SaveAsOptimize::new();
        assert!(mid_skip.enter());
        assert!(rx.try_recv().is_ok());
        assert!(mid_skip.skip());
        assert!(mid_skip.is_skipped());
        assert!(!mid_skip.is_active());
        assert!(rx.try_recv().is_ok());
        assert!(
            !mid_skip.try_adopt(),
            "once Skip wins, candidate adoption must fail"
        );
        assert!(mid_skip.is_skipped());

        // Adoption wins over subsequent Skip and hides active state immediately.
        let (adopted, mut rx) = SaveAsOptimize::new();
        assert!(adopted.enter());
        assert!(rx.try_recv().is_ok());
        {
            let _guard = SaveAsOptimizeGuard(&adopted);
            assert!(adopted.try_adopt());
            assert!(adopted.is_adopted());
            assert!(!adopted.is_active());
            assert!(rx.try_recv().is_ok());
            assert!(
                !adopted.skip(),
                "once candidate is adopted, Skip must return false"
            );
            assert!(adopted.is_adopted());
            assert!(!adopted.is_skipped());
        }
        assert!(adopted.is_adopted(), "Drop must preserve adopted state");
    }

    #[test]
    fn try_optimize_save_as_skips_early_for_protected_low_space_off_and_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("sample.pdf");
        std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();

        // Protected/excluded original skips before activating progress.
        let (control, mut rx) = SaveAsOptimize::new();
        assert!(try_optimize_save_as(&pdf, 1, true, true, None, None, Some(&control)).is_none());
        assert!(rx.try_recv().is_err());

        // Setting off skips before activating progress.
        let (control, mut rx) = SaveAsOptimize::new();
        assert!(try_optimize_save_as(&pdf, 1, false, false, None, None, Some(&control)).is_none());
        assert!(rx.try_recv().is_err());

        // Pre-skipped control skips before activating progress.
        let (control, mut rx) = SaveAsOptimize::new();
        assert!(control.skip());
        assert!(try_optimize_save_as(&pdf, 1, true, false, None, None, Some(&control)).is_none());
        assert!(rx.try_recv().is_err());

        // Low free disk space skips before activating progress.
        let (control, mut rx) = SaveAsOptimize::new();
        SAVE_AS_OPTIMIZE_SPACE_OVERRIDE.set(Some(Some(1024)));
        let result = try_optimize_save_as(&pdf, 1, true, false, None, None, Some(&control));
        SAVE_AS_OPTIMIZE_SPACE_OVERRIDE.set(None);
        assert!(result.is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_save_as_optimize_shrinks_plain_and_leaves_exempt_files_alone() {
        fn build_pdf(objects: &[&[u8]], root: usize, extra_trailer: &str) -> Vec<u8> {
            let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
            let mut offsets = vec![0usize];
            for (idx, body) in objects.iter().enumerate() {
                offsets.push(out.len());
                out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
                out.extend_from_slice(body);
                out.extend_from_slice(b"\nendobj\n");
            }
            let xref = out.len();
            out.extend_from_slice(
                format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
            );
            for off in &offsets[1..] {
                out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
            out.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root {root} 0 R {extra_trailer}>>\nstartxref\n{xref}\n%%EOF\n",
                    objects.len() + 1
                )
                .as_bytes(),
            );
            out
        }

        let dir = tempfile::tempdir().unwrap();
        let dead_padding = format!(
            "<< /Type /Annot /Subtype /Text /Contents ({}) >>",
            "orphan-data-".repeat(200)
        );

        // 1. Plain PDF with dead objects and private trailer keys shrinks cleanly,
        //    proves equivalence, preserves private trailer keys, and marks control adopted.
        let plain_path = dir.path().join("plain.pdf");
        let plain_bytes = build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
                b"<< /Length 0 >>\nstream\n\nendstream",
                b"<< /VendorKey (keep-me) /Ratio 0.1234567890123 >>",
                dead_padding.as_bytes(),
            ],
            1,
            "/VendorTag (direct-keep) /VendorObj 5 0 R ",
        );
        std::fs::write(&plain_path, &plain_bytes).unwrap();
        let (control, _rx) = SaveAsOptimize::new();
        let (_scratch, optimized) =
            try_optimize_save_as(&plain_path, 1, true, false, None, None, Some(&control))
                .expect("plain shrinkable PDF should optimize");
        let opt_bytes = std::fs::read(&optimized).unwrap();
        assert!(opt_bytes.len() < plain_bytes.len());
        assert!(
            !control.is_active() && control.is_adopted(),
            "control must transition atomically to adopted when candidate is selected"
        );
        assert!(!control.skip(), "Skip after adoption must return false");

        // 2. Already-packed PDF does not shrink, so returns None (saved as it is).
        let packed_path = dir.path().join("packed.pdf");
        std::fs::write(&packed_path, &opt_bytes).unwrap();
        assert!(
            try_optimize_save_as(&packed_path, 1, true, false, None, None, None).is_none(),
            "already compact PDF must stay as it is"
        );

        // 3. Setting off leaves shrinkable PDF alone.
        assert!(
            try_optimize_save_as(&plain_path, 1, false, false, None, None, None).is_none(),
            "off must leave shrinkable PDF alone"
        );

        // 4. Protected (excluded) PDF is left alone.
        assert!(
            try_optimize_save_as(&plain_path, 1, true, true, None, None, None).is_none(),
            "excluded protected PDF must stay as it is"
        );

        // 5. Low disk space leaves shrinkable PDF alone.
        SAVE_AS_OPTIMIZE_SPACE_OVERRIDE.set(Some(Some(1024)));
        let low_space = try_optimize_save_as(&plain_path, 1, true, false, None, None, None);
        SAVE_AS_OPTIMIZE_SPACE_OVERRIDE.set(None);
        assert!(low_space.is_none(), "low free space must save as it is");

        // 6. Skipped control leaves shrinkable PDF alone.
        let (skipped, _rx) = SaveAsOptimize::new();
        assert!(skipped.skip());
        assert!(
            try_optimize_save_as(&plain_path, 1, true, false, None, None, Some(&skipped)).is_none(),
            "Skip must leave file as it is"
        );

        // 7. Incremental PDF with /Prev history is left alone so history is never stripped.
        let marker = b"startxref\n";
        let at = plain_bytes
            .windows(marker.len())
            .rposition(|w| w == marker)
            .unwrap();
        let prev_xref: usize = std::str::from_utf8(&plain_bytes[at + marker.len()..])
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut incremental = plain_bytes.clone();
        let inc_obj_off = incremental.len();
        incremental.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Rotate 90 >>\nendobj\n",
        );
        let inc_xref_off = incremental.len();
        incremental.extend_from_slice(
            format!(
                "xref\n3 1\n{inc_obj_off:010} 00000 n \ntrailer\n<< /Size 7 /Root 1 0 R /Prev {prev_xref} >>\nstartxref\n{inc_xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let inc_path = dir.path().join("incremental.pdf");
        std::fs::write(&inc_path, &incremental).unwrap();
        assert!(
            try_optimize_save_as(&inc_path, 1, true, false, None, None, None).is_none(),
            "incremental PDF with /Prev history must stay as it is"
        );

        // 8. Damaged xref PDF is left alone (no silent repair fallback).
        let mut damaged = plain_bytes[..at].to_vec();
        damaged.extend_from_slice(b"startxref\n7\n%%EOF\n");
        let damaged_path = dir.path().join("damaged.pdf");
        std::fs::write(&damaged_path, &damaged).unwrap();
        assert!(
            try_optimize_save_as(&damaged_path, 1, true, false, None, None, None).is_none(),
            "damaged xref PDF must not silently repair during Save As optimization"
        );

        // 9. AcroForm PDF is left alone even with dead objects.
        let form_path = dir.path().join("form.pdf");
        let form_bytes = build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] >> >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [5 0 R] /Contents 4 0 R >>",
                b"<< /Length 0 >>\nstream\n\nendstream",
                b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (Name) /Rect [72 700 200 720] >>",
                dead_padding.as_bytes(),
            ],
            1,
            "",
        );
        std::fs::write(&form_path, &form_bytes).unwrap();
        assert!(
            try_optimize_save_as(&form_path, 1, true, false, None, None, None).is_none(),
            "form PDF must stay as it is"
        );

        // 10. PDF/A archive file is left alone even with dead objects.
        let xmp = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end="w"?>"#;
        let meta_obj = [
            format!(
                "<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n",
                xmp.len()
            )
            .into_bytes(),
            xmp.to_vec(),
            b"\nendstream".to_vec(),
        ]
        .concat();
        let pdfa_path = dir.path().join("pdfa.pdf");
        let pdfa_bytes = build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R /Metadata 5 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
                b"<< /Length 0 >>\nstream\n\nendstream",
                meta_obj.as_slice(),
                dead_padding.as_bytes(),
            ],
            1,
            "",
        );
        std::fs::write(&pdfa_path, &pdfa_bytes).unwrap();
        assert!(
            try_optimize_save_as(&pdfa_path, 1, true, false, None, None, None).is_none(),
            "archive PDF/A file must stay as it is"
        );

        // 11. Signed PDF is left alone even with dead objects.
        let signed_path = dir.path().join("signed.pdf");
        let signed_bytes = build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [5 0 R] /Contents 4 0 R >>",
                b"<< /Length 0 >>\nstream\n\nendstream",
                b"<< /Type /Annot /Subtype /Widget /FT /Sig /Rect [0 0 0 0] /V 6 0 R >>",
                b"<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange [0 10 20 10] /Contents <00> >>",
                dead_padding.as_bytes(),
            ],
            1,
            "",
        );
        std::fs::write(&signed_path, &signed_bytes).unwrap();
        assert!(
            try_optimize_save_as(&signed_path, 1, true, false, None, None, None).is_none(),
            "signed PDF must stay as it is"
        );

        // 12. Full Save As path (`publish`) leaves decrypted and repaired copies
        //     untouched even when optimize_lossless is true.
        let store = Store::open(&dir.path().join("store")).unwrap();
        let one_page: Arc<[PageBox]> = Arc::from([PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        }]);
        for (name, kind) in [
            ("locked", crate::store::manifest::PreparedOpen::Decrypted),
            ("repaired", crate::store::manifest::PreparedOpen::Repaired),
            (
                "incomplete",
                crate::store::manifest::PreparedOpen::Incomplete,
            ),
        ] {
            let orig = dir.path().join(format!("{name}.pdf"));
            std::fs::write(&orig, &plain_bytes).unwrap();
            let version = crate::store::witness::path_fact(&orig).unwrap();
            let mut prepared =
                PilotEdit::from_prepared(&orig, version, &store, &plain_path, kind).unwrap();
            let copy = dir.path().join(format!("{name}-copy.pdf"));
            let ticket = prepared
                .begin_save_with_options(
                    Some(&copy),
                    Expected::Missing,
                    "",
                    one_page.clone(),
                    false,
                    true,
                )
                .unwrap();
            prepared.finish_save(ticket.run()).unwrap();
            assert_eq!(
                std::fs::read(&copy).unwrap(),
                plain_bytes,
                "Save As on a {name} prepared PDF must write the bytes as they are"
            );
        }

        // 13. Full Save As path (`publish`) on a plain shrinkable PDF shrinks when
        //     optimize_lossless is true and preserves exact bytes when false.
        let rev = crate::engine::file_revision(&plain_path).unwrap();
        let mut plain_on = PilotEdit::new(plain_path.clone(), Some(store.clone()));
        plain_on.import(vec![], &rev).unwrap();
        let copy_on = dir.path().join("plain-copy-on.pdf");
        let (control, _rx) = SaveAsOptimize::new();
        let ticket_on = plain_on
            .begin_save_with_options(
                Some(&copy_on),
                Expected::Missing,
                &rev,
                one_page.clone(),
                false,
                true,
            )
            .unwrap()
            .with_optimize_control(control.clone());
        plain_on.finish_save(ticket_on.run()).unwrap();
        let copy_on_bytes = std::fs::read(&copy_on).unwrap();
        assert!(
            copy_on_bytes.len() < plain_bytes.len(),
            "Save As with optimization on must write a smaller PDF"
        );
        assert!(!control.is_active() && control.is_adopted());

        // Free space is not a quota guarantee. Refuse each allocation in turn.
        // Once committed, even an I/O error must never publish the other bytes.
        for (point, before_commit) in [
            ("save-as-candidate-written", true),
            ("revision-directory-sync", true),
            ("s3-copied", true),
            ("s3-reserved", true),
            ("s2-revision-written", true),
            ("s2a-committed", false),
            ("s3-staged", false),
            ("s4-replaced", false),
        ] {
            let mut edit = PilotEdit::new(plain_path.clone(), Some(store.clone()));
            edit.import(vec![], &rev).unwrap();
            let copy = dir.path().join(format!("{point}.pdf"));
            let (control, _rx) = SaveAsOptimize::new();
            let ticket = edit
                .begin_save_with_options(
                    Some(&copy),
                    Expected::Missing,
                    &rev,
                    one_page.clone(),
                    false,
                    true,
                )
                .unwrap()
                .with_optimize_control(control.clone());
            let hit = Arc::new(AtomicBool::new(false));
            let flag = hit.clone();
            let run = control.clone();
            crate::store::drill::testing::on(point, move || {
                if (point != "save-as-candidate-written" && !run.is_adopted())
                    || flag.swap(true, Ordering::SeqCst)
                {
                    return Ok(());
                }
                Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
            });
            crate::store::fsio::NO_CLONE.set(point == "s3-copied");
            let done = ticket.run();
            crate::store::fsio::NO_CLONE.set(false);
            crate::store::drill::testing::clear();
            assert!(hit.load(Ordering::SeqCst), "{point}");
            assert_eq!(control.is_adopted(), point != "save-as-candidate-written");
            let result = edit.finish_save(done);
            if before_commit {
                result.unwrap_or_else(|error| panic!("{point}: {error:?}"));
                assert_eq!(std::fs::read(&copy).unwrap(), plain_bytes, "{point}");
            } else {
                assert!(result.is_err());
                if point == "s4-replaced" {
                    assert_eq!(std::fs::read(&copy).unwrap(), copy_on_bytes);
                } else {
                    assert!(!copy.exists());
                }
            }
        }

        let print = dir.path().join("print.pdf");
        let mut print_bytes = build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R /OutputIntents [5 0 R] >>",
                b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /TrimBox [0 0 612 792] >>",
                b"<< /GTS_PDFXVersion (PDF/X-1:2001) /GTS_PDFXConformance (PDF/X-1a:2001) /Trapped /False >>",
                b"<< /Type /OutputIntent /S /GTS_PDFX /OutputConditionIdentifier (CGATS TR 001) >>",
                dead_padding.as_bytes(),
            ],
            1,
            "/Info 4 0 R ",
        );
        print_bytes[7] = b'3';
        std::fs::write(&print, &print_bytes).unwrap();
        let print_revision = crate::engine::file_revision(&print).unwrap();
        let mut edit = PilotEdit::new(print, Some(store.clone()));
        edit.import(vec![], &print_revision).unwrap();
        let copy = dir.path().join("print-copy.pdf");
        let ticket = edit
            .begin_save_with_options(
                Some(&copy),
                Expected::Missing,
                &print_revision,
                one_page.clone(),
                false,
                true,
            )
            .unwrap();
        edit.finish_save(ticket.run()).unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), print_bytes);

        let mut plain_off = PilotEdit::new(plain_path.clone(), Some(store));
        plain_off.import(vec![], &rev).unwrap();
        let copy_off = dir.path().join("plain-copy-off.pdf");
        let ticket_off = plain_off
            .begin_save_with_options(
                Some(&copy_off),
                Expected::Missing,
                &rev,
                one_page,
                false,
                false,
            )
            .unwrap();
        plain_off.finish_save(ticket_off.run()).unwrap();
        assert_eq!(
            std::fs::read(&copy_off).unwrap(),
            plain_bytes,
            "Save As with optimization off must write the original bytes as they are"
        );
    }

    #[test]
    fn ink_enforces_save_point_ceiling_with_clear_message() {
        let mut edit = PilotEdit::new(PathBuf::from("/tmp/ink-limit.pdf"), None);
        let ok_stroke = vec![[0.1, 0.2]; 50_000];
        edit.ink(0, &[ok_stroke], "#111111", 2.0, 1.0)
            .expect("50,000-point stroke fits within save admission ceiling");

        let too_many_points = vec![[0.1, 0.2]; kinds::limits::SHAPE_POINTS + 1];
        let err = edit
            .ink(0, &[too_many_points], "#111111", 2.0, 1.0)
            .expect_err("oversized ink stroke must fail before save");
        assert!(
            err.message.contains("too complex"),
            "expected complexity error, got: {}",
            err.message
        );
    }
}
