//! One open document, shared by every view of it (linked views, section 7.1 "Splits"): the single owner
//! of its edit history, its store directory and the bytes its views read. A view keeps its own page,
//! zoom and presentation tiles; the edits are this entity's, so an Undo in one view replays once for
//! all, and a Save started in one view settles against what the history holds when it ends (row 3 of
//! section 3.6).
//!
//! Unsaved work is kept for a crash as drafts in the document's directory, written on a worker after
//! each change and coalesced while one write runs.
use super::session;
use crate::{
    application::grant::Grant,
    engine::Error,
    jobs::Stop,
    pilot_edit::{AnnotationInventory, NoteDraft, NoteDrafts, PilotEdit, SaveDone, SaveTicket},
    store::{fsio, lease::ReadLease},
};
use gpui::{App, AppContext, Context, Entity, Task};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Interval between lightweight `stat(2)` polls for external disk modifications
/// while at least one view of a saved document is open.
const DISK_WATCH_INTERVAL: Duration = Duration::from_secs(2);
/// Stability window before surfacing the reload banner so a file still being
/// written (truncated or streaming bytes) settles before prompting the reader.
const DISK_STABLE_DELAY: Duration = Duration::from_millis(350);
/// Maximum file size hashed on a worker to suppress equal-length `touch`/sync-tool
/// false alarms; larger files surface the banner directly without full-file hashing.
const DISK_HASH_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Lightweight on-disk identity (`stat(2)` only, never reads file bytes) used to
/// detect external modifications to an open document without breaking across
/// atomic renames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
    #[cfg(unix)]
    pub ino: u64,
}

impl DiskStamp {
    pub fn read(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let ino = {
            use std::os::unix::fs::MetadataExt;
            meta.ino()
        };
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            ino,
        })
    }

    /// Streams a content hash on a worker when `len` is within `DISK_HASH_MAX_BYTES`.
    pub fn hash_if_small(path: &Path, len: u64) -> Option<String> {
        if len == 0 || len > DISK_HASH_MAX_BYTES {
            return None;
        }
        crate::store::witness::content_of_path(path, len).ok()
    }
}

#[path = "document_ocr.rs"]
mod ocr;
#[path = "document_pages.rs"]
mod pages;
#[path = "document_protected.rs"]
mod protected;
pub use pages::Forgotten;
pub use protected::{find_prepared, prepared};
#[path = "document_scan.rs"]
mod scan;

/// Which save command failed, so retrying Save never substitutes the original for a failed Save As.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailedSave {
    Save,
    SaveAs(Option<PathBuf>),
    Repair,
}

pub struct SharedDocument {
    /// Unique for the process; the key of each view's navigation history.
    pub key: u64,
    grant: Option<Grant>,
    /// The file as opened.
    path: PathBuf,
    // UI projections of the store. Painting a tab, serializing a window
    // and switching views must not wait for a publication's directory lock.
    destination: PathBuf,
    directory: Option<String>,
    /// The revision its first view read: the first drafts or Save checks the file still has it.
    revision: String,
    pub edits: Option<PilotEdit>,
    /// Bumped when the bytes the views read change: each view reopens at `view_path`.
    pub generation: u64,
    /// The working revision a view reads while it holds edits the destination lacks.
    working: Option<std::sync::Arc<ReadLease>>,
    pub saving: bool,
    saving_intent: Option<FailedSave>,
    /// Set while the most recent save attempt on this document failed (C5).
    pub failed_save: Option<FailedSave>,
    pub requires_save_as: bool,
    views: usize,
    notes: NoteDrafts,
    drafts: Drafts,
    persist: bool,
    /// The read of the bytes' annotations is running.
    importing: Option<Stop>,
    /// Page count already available when the reader opens the PDF.
    total_pages: usize,
    /// Completeness of the background annotation inventory once settled (ED-36).
    inventory: Option<AnnotationInventory>,
    /// The document's OCR settings and run (M20).
    pub ocr: crate::ocr::session::Session,
    /// The working revision's search index is shared by its linked panes.
    pub search: crate::search::Pool,
    /// The text review's drafts, by page (A25).
    pub review: crate::ocr::review::Drafts,
    /// A review's corrections are being written.
    pub correcting: bool,
    /// The scan cleanup review and its detection (M21).
    pub scan: crate::scan::review::Review,
    /// A page operation runs (M18): editing, Save and OCR wait.
    pub paging: bool,
    /// The page maps of the latest changes of the bytes, by the generation each made current (M18).
    moves: Vec<(u64, std::sync::Arc<crate::history::pages::PageMap>)>,
    /// The newest generation whose page map is no longer kept: pages chosen before it cannot be followed.
    forgotten: u64,
    /// A protected PDF opened decrypted (M18), and whether this session's saves may drop the protection.
    pub protected: bool,
    unprotected_ok: bool,
    /// On-disk identity captured when opened, saved, or reloaded.
    disk_stamp: Option<DiskStamp>,
    /// Content hash for `disk_stamp` when `len <= DISK_HASH_MAX_BYTES`, used to suppress
    /// equal-length `touch`/sync-tool false alarms without weakening Save's conflict guard.
    disk_hash: Option<String>,
    /// Changed on-disk identity waiting for one stability probe before surfacing the banner.
    disk_pending: Option<DiskStamp>,
    /// One-shot stability timer verifying a freshly written file stopped changing.
    disk_settle: Option<Task<()>>,
    /// Newer on-disk identity observed externally since `disk_stamp` and confirmed stable.
    disk_changed: Option<DiskStamp>,
    /// External change stamp the reader explicitly dismissed (a later change re-shows the banner).
    disk_change_dismissed: Option<DiskStamp>,
    /// Coalesces in-flight background `stat(2)` probes.
    disk_check_inflight: bool,
    /// True while a validated worker `Opened::open` reload is running before swap.
    pub reloading: bool,
    /// Periodic disk watcher kept alive only while `views > 0`.
    disk_watch: Option<Task<()>>,
    /// Most recent generation produced by an explicit external disk reload.
    reloaded_generation: u64,
}

#[derive(Default)]
struct Drafts {
    /// Invalidated when Save or final close takes ownership of the directory.
    permit: std::sync::Arc<()>,
    writing: bool,
    again: bool,
    failure: Option<String>,
    /// What the directory holds: the history generation and the note.
    stored: Option<(u64, NoteDrafts)>,
    /// Shutdown waits for the drafts to reach the directory (W42).
    flushes: Vec<futures::channel::oneshot::Sender<bool>>,
}

impl Drafts {
    /// A fresh state for a new owner of the directory, keeping the waiting flushes.
    fn reset(&mut self) {
        let flushes = std::mem::take(&mut self.flushes);
        *self = Self {
            flushes,
            ..Self::default()
        };
    }
}

impl SharedDocument {
    pub fn new(path: PathBuf, revision: String, edits: Option<PilotEdit>, cx: &mut App) -> Self {
        let destination = edits
            .as_ref()
            .map_or_else(|| path.clone(), PilotEdit::source);
        let requires_save_as = edits.as_ref().is_some_and(PilotEdit::needs_save_as);
        let disk_stamp = (!requires_save_as)
            .then(|| DiskStamp::read(&destination))
            .flatten();
        Self {
            key: session::next_key(cx),
            grant: None,
            destination,
            directory: edits.as_ref().and_then(PilotEdit::directory_id),
            path,
            revision,
            working: edits
                .as_ref()
                .and_then(PilotEdit::working)
                .map(std::sync::Arc::new),
            requires_save_as,
            protected: edits.as_ref().is_some_and(PilotEdit::opened_decrypted),
            edits,
            generation: 0,
            saving: false,
            saving_intent: None,
            failed_save: None,
            views: 0,
            notes: NoteDrafts::new(),
            drafts: Drafts::default(),
            persist: session::persists(cx),
            importing: None,
            total_pages: 0,
            inventory: None,
            ocr: Default::default(),
            search: Default::default(),
            review: Default::default(),
            correcting: false,
            scan: Default::default(),
            paging: false,
            moves: Vec::new(),
            forgotten: 0,
            unprotected_ok: false,
            disk_stamp,
            disk_hash: None,
            disk_pending: None,
            disk_settle: None,
            disk_changed: None,
            disk_change_dismissed: None,
            disk_check_inflight: false,
            reloading: false,
            disk_watch: None,
            reloaded_generation: 0,
        }
    }

    pub fn save_failed(&self) -> bool {
        self.failed_save.is_some()
    }

    /// The catalog and inventory use the page count the reader opened.
    pub fn set_total_pages(&mut self, pages: usize) {
        self.total_pages = pages;
    }

    #[cfg(test)]
    pub(crate) fn set_test_inventory(&mut self, inventory: AnnotationInventory) {
        self.inventory = Some(inventory);
    }

    /// Completeness of the background annotation inventory, once settled (ED-36).
    pub fn inventory(&self) -> Option<&AnnotationInventory> {
        self.inventory.as_ref()
    }

    pub fn importing_annotations(&self) -> bool {
        self.importing.is_some()
    }

    pub fn cancel_import(&mut self, cx: &mut Context<Self>) {
        if let Some(stop) = self.importing.take() {
            stop.stop();
            self.inventory = Some(AnnotationInventory::interrupted(
                self.total_pages,
                crate::pilot_edit::InventoryOmission::Cancelled,
            ));
            self.settle_flushes();
            cx.notify();
        }
    }

    /// One whole-document read, shared by the linked views. Apply it to the
    /// live history so creations and undo during the read remain in it.
    pub fn import(&mut self, cx: &mut Context<Self>) {
        if self.importing.is_some() || self.edits.as_ref().is_none_or(PilotEdit::ready) {
            return;
        }
        let stop = Stop::default();
        self.importing = Some(stop.clone());
        self.inventory = None;
        let path = self.view_path();
        let lease = self.lease();
        let generation = self.generation;
        let total_pages = self.total_pages;
        let owner = self.key;
        let worker = stop.clone();
        let task = cx.background_executor().spawn(async move {
            let _lease = lease;
            crate::pilot_edit::kinds::read_inventory(
                &path,
                total_pages,
                owner,
                &worker,
                crate::pilot_edit::MAX_ANNOTATION_RECORDS,
            )
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let read = task.await;
            if stop.stopped() {
                return;
            }
            let _ = this.update(cx, |document, cx| {
                document.importing = None;
                // A Save changed the bytes meanwhile: read the new ones.
                if document.generation != generation {
                    document.import(cx);
                    return;
                }
                let revision = document.revision.clone();
                let Some(edits) = document.edits.as_mut() else {
                    return;
                };
                let result = read.and_then(|(entities, inventory, metadata)| {
                    let count = entities.len();
                    edits.import(entities, &revision)?;
                    edits.set_untitled(cx.global::<crate::shell::settings::Settings>()
                        .active.strings.text("bookmarks.untitled"));
                    edits.import_metadata(metadata);
                    Ok((count, inventory))
                });
                let (count, inventory) = match result {
                    Ok(applied) => applied,
                    Err(error) => {
                        document.inventory = Some(AnnotationInventory::interrupted(
                            document.total_pages, crate::pilot_edit::InventoryOmission::DocumentParseFailure,
                        ));
                        session::log(
                            serde_json::json!({"event": "annotations-unreadable", "code": error.code}),
                            cx,
                        );
                        document.settle_flushes();
                        cx.notify();
                        return;
                    }
                };
                let inv_json = inventory.to_json();
                document.inventory = Some(inventory);
                session::log(
                    serde_json::json!({
                        "event": "annotations-read",
                        "count": count,
                        "inventory": inv_json,
                    }),
                    cx,
                );
                document.persist_drafts(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether `grant` names this document: the same file, or its destination after a Save As or a
    /// recovery that reads a working revision.
    pub fn shows(&self, grant: &Grant) -> bool {
        if self
            .grant
            .as_ref()
            .is_some_and(|own| own.same_document(grant))
        {
            return true;
        }
        let destination = self.destination();
        fsio::same_file(&destination, &grant.path) || fsio::same_file(&self.path, &grant.path)
    }

    pub fn adopt_grant(&mut self, grant: &Grant) {
        if self.grant.is_none() {
            self.grant = Some(grant.clone());
        }
    }

    /// Where Save publishes: the destination once the store has one, else the file as opened.
    pub fn destination(&self) -> PathBuf {
        self.destination.clone()
    }

    /// A newly combined PDF only has a private working copy until its first Save As.
    pub fn saved_path(&self) -> Option<&Path> {
        (!self.requires_save_as).then_some(&self.destination)
    }

    pub fn lease(&self) -> Option<std::sync::Arc<ReadLease>> {
        self.working.clone()
    }

    /// The bytes a view opens.
    pub fn view_path(&self) -> PathBuf {
        self.working
            .as_ref()
            .map_or_else(|| self.destination(), |lease| lease.path.clone())
    }

    pub fn name(&self) -> String {
        self.destination()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    pub fn dirty(&self) -> bool {
        self.edits.as_ref().is_some_and(PilotEdit::dirty)
    }

    pub fn directory(&self) -> Option<String> {
        self.directory.clone()
    }

    pub fn views(&self) -> usize {
        self.views
    }

    pub fn attach(&mut self, cx: &mut Context<Self>) {
        self.views += 1;
        self.start_disk_watch(cx);
    }

    /// Whether an external modification on disk should show the reload banner.
    pub fn external_change_pending(&self) -> bool {
        self.disk_changed.is_some() && self.disk_changed != self.disk_change_dismissed
    }

    /// Whether a generation jump from `from` to the current generation crossed an
    /// explicit external disk reload (so views discard stale tiles and open editors).
    pub fn reloaded_since(&self, from: u64) -> bool {
        self.reloaded_generation > from && self.reloaded_generation <= self.generation
    }

    /// Hides the reload banner for the currently observed on-disk version;
    /// a subsequent external write surfaces it again.
    pub fn dismiss_external_change(&mut self, cx: &mut Context<Self>) {
        if self.disk_changed.is_some() {
            self.disk_change_dismissed = self.disk_changed.clone();
            cx.notify();
        }
    }

    fn schedule_disk_settle(&mut self, cx: &mut Context<Self>) {
        self.disk_settle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DISK_STABLE_DELAY).await;
            let _ = this.update(cx, |doc, cx| {
                doc.disk_settle = None;
                doc.check_disk_change(cx);
            });
        }));
    }

    /// Snapshot of currently staged note drafts across all linked views.
    pub fn notes_snapshot(&self) -> NoteDrafts {
        self.notes.clone()
    }

    /// The baseline on-disk stamp currently tracked by the watcher.
    #[cfg(all(test, unix))]
    pub fn disk_stamp(&self) -> Option<&DiskStamp> {
        self.disk_stamp.as_ref()
    }

    fn seed_disk_hash(&mut self, cx: &mut Context<Self>) {
        if self.disk_hash.is_some() {
            return;
        }
        let Some(path) = self.saved_path().map(Path::to_path_buf) else {
            return;
        };
        let Some(expected) = self.disk_stamp.clone() else {
            return;
        };
        if expected.len == 0 || expected.len > DISK_HASH_MAX_BYTES {
            return;
        }
        let task = cx
            .background_executor()
            .spawn(async move { DiskStamp::hash_if_small(&path, expected.len) });
        cx.spawn(async move |this, cx| {
            let hash = task.await;
            let _ = this.update(cx, |doc, _| {
                if doc.disk_stamp.as_ref() == Some(&expected) && doc.disk_hash.is_none() {
                    doc.disk_hash = hash;
                }
            });
        })
        .detach();
    }

    fn start_disk_watch(&mut self, cx: &mut Context<Self>) {
        self.seed_disk_hash(cx);
        if self.disk_watch.is_some() || self.saved_path().is_none() || self.disk_stamp.is_none() {
            return;
        }
        self.disk_watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DISK_WATCH_INTERVAL).await;
                if this
                    .update(cx, |doc, cx| doc.check_disk_change(cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// Runs a lightweight background `stat(2)` check for external modifications.
    /// Files truncated to 0 bytes or still being modified within `DISK_STABLE_DELAY`
    /// wait for one matching follow-up probe before surfacing the banner. When the byte
    /// length is unchanged and within `DISK_HASH_MAX_BYTES`, compares content hashes on
    /// the worker so `touch`/sync-tool metadata updates refresh `disk_stamp` quietly
    /// without showing a false-alarm banner (while keeping Save's own conflict revision intact).
    pub fn check_disk_change(&mut self, cx: &mut Context<Self>) {
        if self.disk_check_inflight
            || self.reloading
            || self.saving
            || self.paging
            || self.ocr.applying()
            || self.correcting
        {
            return;
        }
        let Some(path) = self.saved_path().map(Path::to_path_buf) else {
            return;
        };
        let Some(expected) = self.disk_stamp.clone() else {
            return;
        };
        let expected_hash = self.disk_hash.clone();
        self.disk_check_inflight = true;
        let probe_expected = expected.clone();
        let probe = cx.background_executor().spawn(async move {
            let observed = DiskStamp::read(&path);
            let same_content = match (&observed, &expected_hash) {
                (Some(stamp), Some(base_hash))
                    if *stamp != probe_expected
                        && stamp.len > 0
                        && stamp.len == probe_expected.len
                        && stamp.len <= DISK_HASH_MAX_BYTES =>
                {
                    DiskStamp::hash_if_small(&path, stamp.len).as_deref()
                        == Some(base_hash.as_str())
                }
                _ => false,
            };
            (observed, same_content)
        });
        cx.spawn(async move |this, cx| {
            let (observed, same_content) = probe.await;
            let _ = this.update(cx, |doc, cx| {
                doc.disk_check_inflight = false;
                if doc.reloading
                    || doc.saving
                    || doc.paging
                    || doc.ocr.applying()
                    || doc.correcting
                    || doc.disk_stamp.as_ref() != Some(&expected)
                {
                    return;
                }
                match observed {
                    Some(stamp) if same_content => {
                        // Content is byte-identical (`touch` or sync-tool metadata update):
                        // update `disk_stamp` quietly without touching `revision` or PilotEdit.
                        doc.disk_stamp = Some(stamp);
                        doc.disk_pending = None;
                        doc.disk_settle = None;
                        if doc.disk_changed.take().is_some() {
                            cx.notify();
                        }
                    }
                    Some(stamp) if stamp != expected => {
                        if stamp.len == 0 {
                            // Truncated mid-write: wait for the writer to finish.
                            doc.disk_pending = None;
                            doc.schedule_disk_settle(cx);
                            return;
                        }
                        let aged = stamp
                            .modified
                            .and_then(|t| t.elapsed().ok())
                            .is_some_and(|age| age >= DISK_STABLE_DELAY);
                        let confirmed = aged || doc.disk_pending.as_ref() == Some(&stamp);
                        if !confirmed {
                            doc.disk_pending = Some(stamp);
                            doc.schedule_disk_settle(cx);
                            return;
                        }
                        doc.disk_pending = None;
                        doc.disk_settle = None;
                        if doc.disk_changed.as_ref() != Some(&stamp) {
                            doc.disk_changed = Some(stamp);
                            cx.notify();
                        }
                    }
                    Some(_) | None => {
                        // Unchanged, or deleted on disk (or mid-unlink before rename):
                        // keep the open document in memory and hide any dead Reload banner.
                        doc.disk_pending = None;
                        doc.disk_settle = None;
                        if doc.disk_changed.take().is_some() {
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Commits a reload ONLY AFTER `Opened::open` has already validated the new bytes
    /// on a worker and verified no new edits or typing arrived meanwhile.
    /// Returns the new document generation.
    pub fn commit_reloaded_disk(
        &mut self,
        stamp: DiskStamp,
        hash: Option<String>,
        revision: String,
        cx: &mut Context<Self>,
    ) -> u64 {
        let path = self.destination();
        self.reloading = false;
        self.cancel_import(cx);
        self.ocr.cancel();
        self.scan.stop_all();
        self.drafts.reset();
        self.settle_flushes();
        self.notes.clear();
        self.failed_save = None;
        self.inventory = None;
        self.moves.clear();
        self.disk_stamp = Some(stamp);
        self.disk_hash = hash;
        self.disk_pending = None;
        self.disk_settle = None;
        self.disk_changed = None;
        self.disk_change_dismissed = None;
        self.revision = revision;
        if let Some(old_edits) = self.edits.take() {
            self.working = None;
            self.directory = None;
            if let Err(error) = old_edits.retire(true) {
                eprintln!(
                    "evb-viewer-next: cannot remove replaced document recovery data on reload: {error}"
                );
            }
            let store = cx
                .try_global::<session::Session>()
                .and_then(|s| s.store.clone());
            self.edits = Some(PilotEdit::new(path, store));
        }
        self.search = Default::default();
        self.generation += 1;
        self.reloaded_generation = self.generation;
        self.import(cx);
        cx.notify();
        self.generation
    }

    /// A view closed. The last one retires the directory when nothing is unsaved, or when the reader
    /// discarded the changes, so no later start offers them again.
    pub fn detach(&mut self, discarded: bool, cx: &mut Context<Self>) {
        self.views = self.views.saturating_sub(1);
        if self.views == 0 {
            self.disk_watch = None;
            self.disk_settle = None;
            self.disk_pending = None;
            self.cancel_import(cx);
            self.ocr.cancel();
            self.scan.stop_all();
            self.flush_scan_preferences_sync(cx);
        }
        // An OCR result being committed settles like a Save: its directory stays for the next start.
        if self.views > 0 || self.saving || self.paging || self.ocr.applying() || self.correcting {
            return;
        }
        if !discarded && (self.dirty() || !self.notes.is_empty()) {
            return;
        }
        // Now, not on a worker: a quit that follows must not leave discarded work to come back.
        self.drafts.reset();
        self.settle_flushes();
        if let Some(edits) = &self.edits {
            self.working = None;
            if let Err(error) = edits.retire(discarded) {
                eprintln!(
                    "evb-viewer-next: cannot remove a closed document's recovery data: {error}"
                );
            }
        }
        session::forget(cx.entity_id(), cx);
    }

    /// Retires explicitly discarded unsaved edits right before an irrevocable
    /// update restart so the reopened tab comes back clean from disk.
    pub fn discard_for_restart(&mut self, cx: &mut Context<Self>) {
        self.cancel_import(cx);
        self.ocr.cancel();
        self.scan.stop_all();
        self.drafts.reset();
        self.settle_flushes();
        self.notes.clear();
        if let Some(edits) = self.edits.take() {
            self.working = None;
            self.directory = None;
            if let Err(error) = edits.retire(true) {
                eprintln!(
                    "evb-viewer-next: cannot remove discarded recovery data before update restart: {error}"
                );
            }
        }
        cx.notify();
    }

    /// Replaces the history after a change made in one view; every view projects it.
    pub fn set_edits(&mut self, tab: &str, edits: PilotEdit, cx: &mut Context<Self>) {
        // Editing waits while a page operation runs; its result replaces the live state.
        if self.paging {
            session::log(
                serde_json::json!({"event": "edit-held", "reason": "page-operation"}),
                cx,
            );
            cx.notify();
            return;
        }
        // Commit an admitted composition and its edit in one draft write.
        self.notes.remove(tab);
        // An Undo or Redo of a file entry changed the current bytes: every view reads them again.
        if self.edits.as_ref().map(PilotEdit::bytes) != Some(edits.bytes()) {
            self.working = edits.working().map(std::sync::Arc::new);
            self.generation += 1;
            self.moved(edits.moved());
        }
        self.edits = Some(edits);
        self.persist_drafts(cx);
        cx.notify();
    }

    /// Takes FreeText previews a view shaped on a worker; the labels they show have not changed since.
    pub fn adopt_previews(&mut self, shaped: &PilotEdit, cx: &mut Context<Self>) {
        if let Some(edits) = &mut self.edits {
            edits.adopt_previews(shaped);
            cx.notify();
        }
    }

    /// A view can only change its own composition. An idle linked view,
    /// including a view in another window, cannot erase a different draft.
    pub fn set_note(&mut self, tab: &str, note: Option<NoteDraft>, cx: &mut Context<Self>) {
        if self.notes.get(tab) == note.as_ref() {
            return;
        }
        if let Some(note) = note {
            self.notes.insert(tab.to_owned(), note);
        } else {
            self.notes.remove(tab);
        }
        self.persist_drafts(cx);
    }

    pub fn note(&self, tab: &str) -> Option<&NoteDraft> {
        self.notes.get(tab)
    }

    pub fn note_owner(&self, id: &str) -> Option<&str> {
        self.notes
            .iter()
            .find_map(|(tab, draft)| (draft.id() == id).then_some(tab.as_str()))
    }

    /// Keep the live composition when another view opens the same annotation.
    /// The move and the next recovery snapshot must include the same text.
    pub fn edit_note(&mut self, tab: &str, note: NoteDraft, cx: &mut Context<Self>) -> NoteDraft {
        let owner = self.note_owner(note.id()).map(str::to_owned);
        let note = owner
            .and_then(|owner| self.notes.remove(&owner))
            .unwrap_or(note);
        self.set_note(tab, Some(note.clone()), cx);
        cx.notify();
        note
    }

    pub fn recovery_failure(&self) -> Option<&str> {
        self.drafts.failure.as_deref()
    }

    /// Unsaved edits or an open note, which a crash checkpoint keeps.
    pub fn unsaved(&self) -> bool {
        self.dirty() || !self.notes.is_empty()
    }

    /// Writes the drafts now, if they changed, and resolves once the directory holds the latest
    /// edits and notes: true when they were written, false when the write failed (W42).
    pub fn flush_drafts(
        &mut self,
        cx: &mut Context<Self>,
    ) -> futures::channel::oneshot::Receiver<bool> {
        let (sender, receiver) = futures::channel::oneshot::channel();
        self.drafts.flushes.push(sender);
        self.persist_drafts(cx);
        receiver
    }

    /// Answers the waiting flushes once no draft write runs or waits for a Save to settle.
    fn settle_flushes(&mut self) {
        if self.drafts.writing || (self.persist && (self.saving || self.paging)) {
            return;
        }
        // The old crash checkpoint stays intact until its working baseline
        // arrives. Never acknowledge a newer composition as already stored.
        let deferred = self.persist
            && self.edits.as_ref().is_some_and(|edits| {
                edits.recovering_drafts()
                    && self
                        .drafts
                        .stored
                        .as_ref()
                        .is_none_or(|(generation, notes)| {
                            *generation != edits.generation() || *notes != self.notes
                        })
            });
        if deferred && self.importing.is_some() {
            return;
        }
        let written = !deferred && self.drafts.failure.is_none();
        for flush in self.drafts.flushes.drain(..) {
            let _ = flush.send(written);
        }
    }

    fn persist_drafts(&mut self, cx: &mut Context<Self>) {
        self.write_drafts(cx);
        self.settle_flushes();
    }

    fn write_drafts(&mut self, cx: &mut Context<Self>) {
        let Some(edits) = &self.edits else {
            return;
        };
        // A save writes a frozen revision. Only its settlement knows the
        // working revision the next set of drafts belongs to.
        if !self.persist || self.saving || self.paging || edits.recovering_drafts() {
            return;
        }
        // Even a return to the previous text needs a follow-up when an
        // intervening write is still about to replace it.
        if self.drafts.writing {
            self.drafts.again = true;
            return;
        }
        let wanted = (edits.generation(), self.notes.clone());
        if self.drafts.stored.as_ref() == Some(&wanted) {
            if self.drafts.failure.take().is_some() {
                cx.notify();
            }
            return;
        }
        self.drafts.writing = true;
        let edits = edits.clone();
        let revision = self.revision.clone();
        let notes = self.notes.clone();
        let permit = std::sync::Arc::downgrade(&self.drafts.permit);
        let writer = permit.clone();
        let task = cx.background_executor().spawn(async move {
            edits.store_drafts(&revision, &notes, &writer)?;
            Ok::<_, Error>(edits.directory_id())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if permit.strong_count() == 0 {
                return;
            }
            let _ = this.update(cx, |document, cx| {
                document.drafts.writing = false;
                match result {
                    Ok(directory) => {
                        document.directory = directory;
                        document.drafts.stored = Some(wanted);
                        document.drafts.failure = None;
                    }
                    Err(error) => {
                        document.drafts.failure = Some(error.message);
                        session::log(
                            serde_json::json!({"event": "drafts-refused", "code": error.code}),
                            cx,
                        );
                    }
                }
                if std::mem::take(&mut document.drafts.again) {
                    document.write_drafts(cx);
                }
                document.settle_flushes();
                // The directory may be new: the window checkpoints name it.
                cx.notify();
            });
        })
        .detach();
    }

    /// S1 of a Save from any view, or of Repair PDF and Save (`repair`, M18). `None` when one is
    /// already running.
    pub fn begin_save(
        &mut self,
        save_as: Option<&Path>,
        revision: &str,
        pages: std::sync::Arc<[crate::layout::PageBox]>,
        repair: bool,
        cx: &mut Context<Self>,
    ) -> Option<Result<SaveTicket, Error>> {
        if self.saving {
            return None;
        }
        // M18: a Save of a protected PDF's decrypted copy writes it unprotected; the reader says so first.
        if self.asks_before_save(cx) {
            return Some(Err(Error::new(
                "unprotected",
                "Saving removes this PDF's password protection.",
            )));
        }
        if self.importing.is_some()
            || (self.inventory.is_some()
                && self
                    .edits
                    .as_ref()
                    .is_some_and(PilotEdit::needs_import_for_save))
        {
            return Some(Err(Error::new(
                "busy",
                "Finish reading the annotations before saving.",
            )));
        }
        if self.ocr.applying() || self.correcting || self.paging {
            return Some(Err(Error::new(
                "busy",
                "OCR is applying its result. Save again in a moment.",
            )));
        }
        let optimize_lossless = save_as.is_some()
            && cx
                .try_global::<crate::shell::settings::Settings>()
                .is_some_and(|settings| settings.active.optimize_pdf_on_save_as);
        let ticket = self.edits.as_mut()?.begin_save_with_options(
            save_as,
            revision,
            pages,
            repair,
            optimize_lossless,
        );
        self.saving = ticket.is_ok();
        if self.saving {
            self.saving_intent = Some(if repair {
                FailedSave::Repair
            } else if let Some(path) = save_as {
                FailedSave::SaveAs(Some(path.to_path_buf()))
            } else {
                FailedSave::Save
            });
            self.failed_save = None;
            self.drafts.reset();
        }
        cx.notify();
        Some(ticket)
    }

    /// S5: settles the Save on the history as it is now. Views reopen at the bytes that hold the edits.
    pub fn finish_save(
        &mut self,
        mut done: SaveDone,
        cx: &mut Context<Self>,
    ) -> Result<String, Error> {
        self.saving = false;
        let intent = self.saving_intent.take();
        let kept_originals = std::mem::take(&mut done.kept_originals);
        let edits = self.edits.as_mut().expect("a Save ran on edits");
        let result = edits.finish_save(done);
        self.failed_save = if result.is_err() {
            intent.or(Some(FailedSave::Save))
        } else {
            None
        };
        self.destination = edits.source();
        self.directory = edits.directory_id();
        let working = edits.working();
        // A Save that wrote nothing (refused before any commit, such as `save-as` for a document with no
        // file) leaves the bytes as they were: the views keep them, and a Save As it led to still finds
        // the same document when its dialog returns.
        let same_working = working.as_ref().map(|lease| &lease.path)
            == self.working.as_ref().map(|lease| &lease.path);
        let changed_bytes = result.is_ok() || (working.is_some() && !same_working);
        self.working = working.map(std::sync::Arc::new);
        self.requires_save_as = edits.needs_save_as();
        if result.is_ok() {
            self.disk_stamp = self.saved_path().and_then(DiskStamp::read);
            self.disk_hash = None;
            self.disk_pending = None;
            self.disk_settle = None;
            self.disk_changed = None;
            self.disk_change_dismissed = None;
            if self.views > 0 {
                self.start_disk_watch(cx);
            }
        }
        if changed_bytes {
            self.generation += 1;
        }
        self.drafts.stored = None;
        self.persist_drafts(cx);
        // ED-24: persist kept-original notices and surface them until dismissed.
        for (original, kept) in kept_originals {
            if let Some(profile) = session::profile(cx)
                && let Err(error) = crate::store::kept_notices::remember(&profile, &original, &kept)
            {
                eprintln!(
                    "evb-viewer-next: could not persist kept-original notice for {}: {error}",
                    original.display()
                );
            }
            session::add_kept_notice(original, kept, cx);
        }
        cx.notify();
        result.map(|saved| match saved {
            crate::pilot_edit::Saved::Done => "Saved".to_owned(),
            crate::pilot_edit::Saved::KeptOriginal(kept) => format!(
                "Saved. Another program changed the file meanwhile; its version was kept as {}",
                kept.file_name().unwrap_or_default().to_string_lossy()
            ),
            crate::pilot_edit::Saved::Unacknowledged => {
                "Saved. Recording the save failed; it is checked again on the next start."
                    .to_owned()
            }
        })
    }
}

/// A disk view skips recovered edits but can still join another clean view
/// of the same file, even when the edited copy registered first.
pub fn find(grant: &Grant, from_disk: bool, cx: &App) -> Option<Entity<SharedDocument>> {
    session::documents(cx).find(|document| {
        let document = document.read(cx);
        (!from_disk || !document.dirty()) && document.shows(grant)
    })
}

/// A recovered document: its directory reopened after a crash, its drafts in the history.
pub fn recovered(
    source: PathBuf,
    edits: PilotEdit,
    notes: NoteDrafts,
    cx: &mut App,
) -> Entity<SharedDocument> {
    let revision = String::new();
    let entity = cx.new(|cx| {
        let mut document = SharedDocument::new(source, revision, Some(edits), cx);
        document.notes = notes.clone();
        let generation = document.edits.as_ref().map_or(0, PilotEdit::generation);
        document.drafts.stored = Some((generation, notes));
        document
    });
    session::register(&entity, cx);
    entity
}
