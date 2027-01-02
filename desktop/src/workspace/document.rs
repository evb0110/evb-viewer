//! One open document, shared by every view of it (linked views, section 7.1 "Splits"): the single owner
//! of its edit history, its store directory and the bytes its views read. A view keeps its own page,
//! zoom and presentation tiles; the edits are this entity's, so an Undo in one view replays once for
//! all, and a Save started in one view settles against what the history holds when it ends (row 3 of
//! section 3.6).
//!
//! Unsaved work is kept for a crash as drafts in the document's directory, written on a worker after
//! each change and coalesced while one write runs.
use super::{
    close::{Job, JobKind},
    session,
};
use crate::{
    application::grant::Grant,
    engine::Error,
    history::annotations::Entity as Annotation,
    history::ledger::Direction,
    history::pages::PageMap,
    jobs::{Stop, files},
    pilot_edit::{
        AnnotationInventory, DocumentProjection, DuringSave, NoteDraft, NoteDrafts, PilotEdit,
        SaveDone, SaveTicket,
    },
    scan::{
        preferences::FileId,
        review::{Carried, OnDisk, Review},
    },
    shell::settings::Settings,
    store::lease::ReadLease,
};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AppContext, Context, Entity};
use std::path::{Path, PathBuf};

#[path = "document_ocr.rs"]
mod ocr;
#[path = "document_pages.rs"]
mod pages;
#[path = "document_protected.rs"]
mod protected;
pub(crate) use pages::EXTRACTION_WAIT;
pub use pages::Forgotten;
pub use protected::{Original, find_prepared, prepared};
#[path = "document_scan.rs"]
mod scan;

/// The first applicable response across linked views wins.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Reopen {
    Conflict,
    Busy { saving: bool },
    Reload,
    Same,
}

/// Up to this size a PDF is read whole when it opens, to know a touched file from a rewritten one. Larger
/// local files also get a whole read when their change time is too recent to trust.
const CONTENT_AT_OPEN_BYTES: u64 = 64 << 20;

/// A failure remembers the command, never a destination or a replacement approval.
/// Save As can fail before the picker even returns a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    Save,
    SaveAs,
    /// Save a copy, under a name that the app makes up.
    NewCopy,
    Repair,
}

/// Two refusals of the same command still belong to different attempts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveFailure {
    pub kind: SaveKind,
    pub owner: Option<(gpui::EntityId, u64)>,
    attempt: u64,
}

impl SaveFailure {
    pub fn new(kind: SaveKind, owner: Option<(gpui::EntityId, u64)>, cx: &mut App) -> Self {
        Self {
            kind,
            owner,
            attempt: session::next_key(cx),
        }
    }

    /// Also once a chooser has ended the authority of its Retry.
    pub fn is_attempt(&self, other: &Self) -> bool {
        self.attempt == other.attempt
    }
}

/// The target and approval belong only to the publication currently being requested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveIntent {
    Save,
    /// `fact`: the `approval` or `file_witness` of the file the reader chose to replace.
    SaveAs {
        path: PathBuf,
        fact: Option<String>,
    },
    /// Under a name made from this one, which the store makes up (`publication::Expected::Fresh`).
    NewCopy(PathBuf),
    Repair,
}

/// Scan detection or cleanup progress moved forward without changing document bytes, edits, or
/// job lifecycle state. Views that display scan progress subscribe to this event directly instead
/// of running `Viewer::shared_changed` on every progress tick.
pub struct ScanProgressChanged;

impl gpui::EventEmitter<ScanProgressChanged> for SharedDocument {}

/// A receipt updates protection, never the annotations shown in a pane.
/// Close and stalled-save prompts also depend on ordinary writes completing.
pub struct DraftReceiptChanged {
    pub refresh: bool,
}

impl gpui::EventEmitter<DraftReceiptChanged> for SharedDocument {}

impl SaveIntent {
    /// The file the reader chose, or the one whose name and folder a new copy gets.
    pub fn chosen(&self) -> Option<&Path> {
        match self {
            Self::SaveAs { path, .. } | Self::NewCopy(path) => Some(path),
            Self::Save | Self::Repair => None,
        }
    }

    pub fn kind(&self) -> SaveKind {
        match self {
            Self::Save => SaveKind::Save,
            Self::SaveAs { .. } => SaveKind::SaveAs,
            Self::NewCopy(_) => SaveKind::NewCopy,
            Self::Repair => SaveKind::Repair,
        }
    }
}

struct CardOwner {
    tab: String,
    view: gpui::EntityId,
    pending: Option<usize>,
    composing: bool,
}

type ReopenTask = futures::future::LocalBoxFuture<
    'static,
    Result<std::rc::Rc<std::cell::RefCell<crate::viewport::Opened>>, Error>,
>;

pub struct SharedDocument {
    /// Unique for the process; the key of each view's navigation history.
    pub key: u64,
    /// The file as opened, until a save writes another one.
    grant: Option<Grant>,
    /// Only panes reopening this generation together can join. No pane keeps a
    /// failed open alive or holds the reader after the last view lets go.
    pub(crate) reopening: Option<futures::future::WeakShared<ReopenTask>>,
    // UI projections of the store. Painting a tab, serializing a window
    // and switching views must not wait for a publication's directory lock.
    destination: PathBuf,
    /// False while destination is only the suggested name of an unpublished document.
    published_destination: bool,
    /// A confirmed write replaced the file while this document still showed its old pages.
    pub(crate) earlier_version: bool,
    picture: Option<Original>,
    directory: Option<String>,
    /// The revision its first view read: the first drafts or Save checks the file still has it.
    revision: String,
    pub edits: Option<PilotEdit>,
    /// Bumped when the bytes the views read change: each view reopens at `view_path`.
    pub generation: u64,
    /// The working revision a view reads while it holds edits the destination lacks.
    working: Option<std::sync::Arc<ReadLease>>,
    /// The version of the destination's file the edits were made on.
    version: Option<String>,
    published: Option<crate::pilot_edit::Receipt>,
    pub saving: bool,
    saving_since: std::time::Instant,
    saving_intent: Option<SaveKind>,
    /// The chosen target for this recognition run. Its tab handles any further questions.
    pub ocr_save: Option<(String, SaveIntent)>,
    /// Where edits and notes go meanwhile.
    during_save: Option<DuringSave>,
    /// The last Save could not write recovered metadata that waits for a read of the PDF, and the reader
    /// was told so.
    saved_without_waiting: bool,
    /// Set while the most recent save attempt on this document failed (C5).
    pub failed_save: Option<SaveFailure>,
    /// A failed copy still needs a decision on close, even if an explicit Save also failed.
    pub unresolved_copy: bool,
    /// How often a reader has chosen where a copy goes, in any view.
    copy_choices: u64,
    /// `chooser_turns` when the Save that runs began.
    chooser_at_save: u64,
    /// Whether another view opened a chooser, chose a copy, or was refused while the last Save ran.
    was_overtaken: bool,
    /// Monotonic number of chooser, choice, Save, and refusal attempts on this document.
    chooser_turns: u64,
    pub requires_save_as: bool,
    /// The document is a repaired copy that may lack pages of its damaged file.
    pub pages_missing: bool,
    /// The reader was told that this form cannot be filled in here.
    pub form_told: bool,
    // Attachment order across windows. A transfer briefly has two views with the same tab id.
    views: Vec<String>,
    /// The views whose Scan Cleanup workspace shows this document's review.
    pub(super) scan_views: Vec<gpui::WeakEntity<crate::viewport::Viewer>>,
    owners: std::collections::HashMap<String, CardOwner>,
    notes: NoteDrafts,
    pictures: Vec<Picture>,
    drafts: Drafts,
    persist: bool,
    /// The read of the bytes' annotations is running.
    importing: Option<Stop>,
    opening_witness: Option<futures::future::Shared<futures::channel::oneshot::Receiver<()>>>,
    shaping_previews: bool,
    previews_again: bool,
    /// Page count already available when the reader opens the PDF.
    total_pages: usize,
    /// Page boxes of the open PDF, for file-border rounding during annotation import.
    pages: std::sync::Arc<[crate::layout::PageBox]>,
    preview_pages_generation: u64,
    /// Interrupted reads have no live annotation history yet.
    inventory: Option<AnnotationInventory>,
    /// The document's OCR settings and run (M20).
    pub ocr: crate::ocr::session::Session,
    /// The working revision's search index is shared by its linked panes.
    pub search: crate::search::Pool,
    /// The text review's drafts, by page (A25).
    pub review: crate::ocr::review::Drafts,
    /// A review's corrections are being written.
    pub correcting: bool,
    pub(super) correction: Option<(u64, files::Cancel)>,
    pub(super) correction_seq: u64,
    /// The scan cleanup review and its detection (M21).
    pub scan: Review,
    pub scan_review: String,
    pending_scan: Option<super::checkpoint::ScanCheckpoint>,
    pub(super) scan_run: Option<(files::Cancel, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    /// Throttles scan progress notifications so rapid per-page updates do not force full-window repaints.
    scan_progress: scan::ProgressThrottle,
    /// A page operation runs (M18): editing, Save and OCR wait.
    pub(super) paging_work: Option<files::Cancel>,
    /// The latest Undo or Redo of a page operation, and the generation that shows it.
    pub(super) step: Option<(Direction, u64)>,
    /// The page maps of the latest changes of the bytes, by the generation each made current (M18), and
    /// what Scan Cleanup choices that arrive later need to follow them. Last, its history entry.
    moves: Vec<(u64, std::sync::Arc<PageMap>, Carried, Option<u64>)>,
    /// The newest generation whose page map is no longer kept: pages chosen before it cannot be followed.
    forgotten: u64,
    /// The page changes since the last Save, without the ones taken back.
    unsaved_pages: Vec<pages::Unsaved>,
    /// The Assistant asked for the step that runs now; its change goes here.
    agent_step: Option<crate::pilot_edit::Commit>,
    /// A protected PDF opened decrypted (M18), and whether this session's saves may drop the protection.
    pub protected: bool,
    unprotected_ok: bool,
    unprotected_copy_ok: bool,
}

/// A picture a view is placing. The view owns the lease; the document keeps the picture as it is
/// placed now, so that the recovery record holds it.
struct Picture {
    lease: std::sync::Weak<()>,
    placed: Option<Annotation>,
}

/// What a recovery record is written from.
#[derive(Clone, PartialEq)]
struct Drafting {
    generation: u64,
    review: Option<u64>,
    notes: NoteDrafts,
    pictures: Vec<Annotation>,
    /// How many pages the Assistant took out, so that the next start asks before a Save too.
    removed_by_agent: u32,
}

/// A state on its way to the disk while a Save runs.
struct Queued {
    number: u64,
    content: Drafting,
    /// Becomes `Drafts::partial` once it is written.
    partial: Option<Error>,
}

#[derive(Default)]
struct Drafts {
    /// Invalidated when a new byte generation, Save or final close takes ownership of the directory.
    permit: std::sync::Arc<()>,
    writing: bool,
    again: bool,
    failure: Option<Error>,
    /// Tries a failed write again, so that protection comes back without another edit.
    retry: Option<gpui::Task<()>>,
    /// One copy per draft generation. Reset drops its timer or queued file job.
    copy: Option<gpui::Task<()>>,
    /// What the directory holds.
    stored: Option<Drafting>,
    /// The latest state on its way to the disk while a Save runs.
    queued: Option<Queued>,
    /// Takes the answers to those writes, until the Save is over.
    receipts: Option<gpui::Task<()>>,
    /// The last write left out a picture being placed that no page can take. The rest is in `stored`.
    partial: Option<Error>,
    /// The next write must read the unsaved work back, even if `stored` is the latest.
    prove: bool,
    /// The last write read `stored` back from the disk.
    proven: bool,
    /// Shutdown waits for the drafts to reach the directory (W42).
    flushes: Vec<futures::channel::oneshot::Sender<bool>>,
}

/// `edits` as a recovery record holds them: a picture being placed is an image already on its page.
fn with_drafts(
    edits: &PilotEdit,
    pictures: &[Annotation],
    review: &crate::ocr::review::Drafts,
    cx: &App,
) -> (PilotEdit, Option<Error>) {
    let mut edits = edits.clone();
    edits.review = review.snapshot();
    let mut partial = None;
    if !pictures.is_empty() {
        edits.set_author(crate::shell::settings::Settings::author_name(cx));
        for picture in pictures {
            if let Err(error) = edits.accept_image(picture.clone()) {
                partial = Some(error);
            }
        }
    }
    (edits, partial)
}

/// A Save that takes longer may wait for a drive that never answers.
pub const LONG_SAVE: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a refused draft write waits: a full disk may have room again.
const DRAFTS_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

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
    pub fn new(
        path: PathBuf,
        revision: String,
        mut edits: Option<PilotEdit>,
        cx: &mut App,
    ) -> Self {
        let projection = edits.as_ref().map_or_else(
            || DocumentProjection {
                destination: path,
                published_destination: true,
                picture: None,
                directory: None,
                requires_save_as: false,
                pages_missing: false,
                working: None,
                version: None,
            },
            PilotEdit::projection,
        );
        // Without a working copy the views read the file itself.
        let on_disk = (projection.working.is_none() && !revision.is_empty()).then(|| {
            let revision = revision.clone();
            OnDisk::new(
                0,
                FileId {
                    revision,
                    version: None,
                },
            )
        });
        Self {
            key: session::next_key(cx),
            grant: None,
            reopening: None,
            destination: projection.destination,
            published_destination: projection.published_destination,
            earlier_version: false,
            picture: projection.picture,
            directory: projection.directory,
            revision,
            working: projection.working.map(std::sync::Arc::new),
            version: projection.version,
            published: None,
            requires_save_as: projection.requires_save_as,
            pages_missing: projection.pages_missing,
            form_told: false,
            protected: edits.as_ref().is_some_and(PilotEdit::opened_decrypted),
            unsaved_pages: Self::recovered_removals(edits.as_ref()),
            review: edits
                .as_mut()
                .map(|edits| std::mem::take(&mut edits.review))
                .unwrap_or_default(),
            edits,
            generation: 0,
            saving: false,
            saving_since: std::time::Instant::now(),
            saving_intent: None,
            ocr_save: None,
            during_save: None,
            saved_without_waiting: false,
            failed_save: None,
            unresolved_copy: false,
            copy_choices: 0,
            chooser_at_save: 0,
            was_overtaken: false,
            chooser_turns: 0,
            views: Vec::new(),
            scan_views: Vec::new(),
            owners: Default::default(),
            notes: NoteDrafts::new(),
            pictures: Vec::new(),
            drafts: Drafts::default(),
            persist: session::persists(cx),
            importing: None,
            opening_witness: None,
            shaping_previews: false,
            previews_again: false,
            total_pages: 0,
            pages: std::sync::Arc::from([]),
            preview_pages_generation: 0,
            inventory: None,
            ocr: Default::default(),
            search: Default::default(),
            correcting: false,
            correction: None,
            correction_seq: 0,
            scan: Review::of_file(on_disk),
            scan_review: super::model::new_id("review"),
            pending_scan: None,
            scan_run: None,
            scan_progress: Default::default(),
            paging_work: None,
            step: None,
            moves: Vec::new(),
            forgotten: 0,
            agent_step: None,
            unprotected_ok: false,
            unprotected_copy_ok: false,
        }
    }

    /// The place of work on this document's own store: what hangs in the folder of its file does not hold it.
    fn lane(&self) -> files::Lane {
        files::Lane::Local(PathBuf::from(format!("document-{}/store", self.key)))
    }

    pub(super) fn work_lane(&self, local: bool) -> files::Lane {
        if local {
            self.lane()
        } else {
            files::Lane::Folder(self.destination())
        }
    }

    /// Whether a Save has run for so long that its drive may never answer. A Quit can leave it behind once
    /// `DuringSave` keeps the complete unsaved work, and the next start finds out what became of the file.
    pub fn save_hangs(&self) -> bool {
        self.saving && self.saving_since.elapsed() >= LONG_SAVE
    }

    /// Whether the complete unsaved work as it is now, not a partial draft or an earlier `flush_drafts`, is
    /// on the disk beside the Save.
    pub fn is_kept_beside_save(&self) -> bool {
        self.drafts.partial.is_none()
            && self.drafts.failure.is_none()
            && self.drafts.queued.is_none()
            && self.edits.as_ref().is_some_and(|edits| {
                !edits.recovering_drafts()
                    && self.drafts.stored.as_ref() == Some(&self.drafting(edits))
            })
            && self
                .during_save
                .as_ref()
                .is_some_and(DuringSave::is_written)
    }

    #[cfg(test)]
    pub fn age_save_for_test(&mut self) {
        let long_ago = std::time::Duration::from_secs(11);
        self.saving_since = self.saving_since.checked_sub(long_ago).unwrap();
    }

    pub fn save_failed(&self) -> bool {
        self.failed_save.is_some()
    }

    /// Keep the diagnosis visible, but a new chooser ends the earlier retry's authority.
    pub fn disarm_retry(&mut self, cx: &mut Context<Self>) {
        if let Some(failure) = &mut self.failed_save
            && failure.owner.take().is_some()
        {
            cx.notify();
        }
    }

    /// The number of a chooser that just opened, in any view. Earlier retries lose their authority.
    pub fn open_chooser(&mut self, tab: &str, cx: &mut Context<Self>) -> u64 {
        // Suspend a prior choice behind this picker, including when another pane opened it.
        if let Some((owner, _)) = &mut self.ocr_save {
            tab.clone_into(owner);
        }
        self.chooser_turns += 1;
        self.disarm_retry(cx);
        self.chooser_turns
    }

    /// The current chooser number, after a choice or Save was admitted.
    pub fn current_chooser(&self) -> u64 {
        self.chooser_turns
    }

    /// Whether no newer chooser, choice, Save, or refusal has started since `chooser`.
    pub fn is_newest_chooser(&self, chooser: u64) -> bool {
        self.chooser_turns == chooser
    }

    /// The serial of a choice where a copy goes, made just now. An older one no longer publishes, and any
    /// earlier Save failure loses its Retry authority.
    pub fn admit_copy(&mut self, cx: &mut Context<Self>) -> u64 {
        self.copy_choices += 1;
        self.chooser_turns += 1;
        self.disarm_retry(cx);
        self.copy_choices
    }

    pub fn is_newest_copy(&self, serial: u64) -> bool {
        self.copy_choices == serial
    }

    /// Whether the reader has gone on in another view since the Save that has just ended began. Its failure is told
    /// by its own view then, and neither replaces what is known since nor asks for anything.
    pub fn was_overtaken(&self) -> bool {
        self.was_overtaken
    }

    pub fn refuse_save(
        &mut self,
        kind: SaveKind,
        owner: Option<(gpui::EntityId, u64)>,
        cx: &mut Context<Self>,
    ) {
        self.chooser_turns += 1;
        self.unresolved_copy |= matches!(kind, SaveKind::SaveAs | SaveKind::NewCopy);
        self.failed_save = Some(SaveFailure::new(kind, owner, cx));
        cx.notify();
    }

    pub fn clear_save_failure(&mut self, cx: &mut Context<Self>) {
        self.chooser_turns += 1;
        self.unresolved_copy = false;
        self.failed_save = None;
        cx.notify();
    }

    /// The catalog and inventory use the page count the reader opened.
    #[cfg(test)]
    pub fn set_total_pages(&mut self, pages: usize) {
        self.total_pages = pages;
    }

    #[cfg(test)]
    pub(crate) fn page_count_for_test(&self) -> usize {
        self.pages.len()
    }

    /// Supplies the opened document's page boxes for PDF-rounding reconciliation at file borders.
    pub fn set_pages(&mut self, pages: std::sync::Arc<[crate::layout::PageBox]>) {
        self.total_pages = pages.len();
        self.pages = pages;
        self.preview_pages_generation = self.generation;
    }

    /// Reopening may change page geometry or order. Only pages read from the
    /// current generation can shape its pending labels.
    pub(crate) fn reopened_pages(
        &mut self,
        generation: u64,
        pages: std::sync::Arc<[crate::layout::PageBox]>,
        cx: &mut Context<Self>,
    ) {
        if self.generation != generation {
            return;
        }
        self.set_pages(pages);
        self.import(cx);
    }

    #[cfg(test)]
    pub(crate) fn set_test_destination(&mut self, destination: PathBuf) {
        self.destination = destination;
    }

    #[cfg(test)]
    pub(crate) fn set_test_inventory(&mut self, inventory: AnnotationInventory) {
        self.inventory = Some(inventory);
    }

    /// Completeness of the background annotation inventory, once settled (ED-36).
    pub fn inventory(&self) -> Option<&AnnotationInventory> {
        self.inventory
            .as_ref()
            .or_else(|| self.edits.as_ref()?.inventory())
    }

    /// Whether the last read of the file's annotations failed.
    pub fn annotations_unreadable(&self) -> bool {
        self.inventory().is_some_and(|inventory| {
            inventory
                .omissions
                .contains(&crate::pilot_edit::InventoryOmission::DocumentParseFailure)
        })
    }

    pub fn saving_intent(&self) -> Option<SaveKind> {
        self.saving_intent
    }

    pub fn paging(&self) -> bool {
        self.edits.as_ref().is_some_and(PilotEdit::paging)
    }

    pub fn changing_bytes(&self) -> bool {
        self.saving || self.paging() || self.correcting || self.ocr.applying()
    }

    pub fn blocks_close(&self, leaves_save: bool) -> bool {
        (self.saving && !leaves_save)
            || (self.paging() && !self.paging_queued())
            || (self.correcting && !self.correction_queued())
            || (self.ocr.applying() && self.ocr_save.is_none())
    }

    pub fn busy(&self) -> bool {
        self.changing_bytes() || self.ocr.active() || self.ocr_save.is_some()
    }

    /// A job of the user's works on this document, so the machine has no time for guesses.
    pub fn runs_a_job(&self) -> bool {
        self.busy() || self.scan.detecting.is_some() || self.scan.run.is_some()
    }

    /// The long jobs that closing the document would stop, and the pages each has done of how many
    /// once it counts them. Guesses made in advance, such as box detection, are not among them.
    pub fn running_jobs(&self) -> Vec<(Job, Option<(u32, u32)>)> {
        use crate::ocr::{run::Phase, session::Status};
        let job = |kind, run| Job {
            document: self.key,
            kind,
            run,
        };
        let ocr =
            (self.ocr.active() && (!self.ocr.stopping || self.ocr_save.is_some())).then(|| {
                let pages = match self.ocr.status {
                    Status::Running(Phase::Processing { done, total }) => Some((done, total)),
                    _ => None,
                };
                (job(JobKind::Ocr, self.ocr.generation), pages)
            });
        let cleanup = match self.scan.run.as_ref().filter(|run| !run.stop.stopped()) {
            Some(run) => Some((
                job(JobKind::Cleanup, run.serial),
                run.converts().then_some((run.done, run.total)),
            )),
            None => self
                .scan
                .queued_run
                .as_ref()
                .map(|queued| (job(JobKind::Cleanup, queued.serial), None)),
        };
        ocr.into_iter().chain(cleanup).collect()
    }

    /// The OCR run of this document now.
    pub fn ocr_job(&self) -> Option<Job> {
        let jobs = self.running_jobs().into_iter();
        jobs.map(|(job, _)| job)
            .find(|job| job.kind == JobKind::Ocr)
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
        if self.importing.is_some() {
            return;
        }
        let ready = self.edits.as_ref().is_none_or(PilotEdit::ready);
        // A restored draft may already have annotations before its first scan review.
        if self.opening_witness.is_none()
            && (!ready || self.scan.on_disk.is_some())
            && let Some(edits) = self.edits.clone()
        {
            let (done, witness) = futures::channel::oneshot::channel();
            self.opening_witness = Some(witness.shared());
            files::run_detached(self.destination(), cx.background_executor(), move || {
                edits.remember_opening(CONTENT_AT_OPEN_BYTES);
                let _ = done.send(());
            });
        }
        if ready {
            self.refresh_previews(cx);
            return;
        }
        let (path, lease) = self.view_source();
        // The application wrote this page itself. Reading it back would only show a new
        // whiteboard with its editing controls disabled first.
        if crate::whiteboard::is_untouched(&path) {
            self.imported(
                Ok(crate::pilot_edit::kinds::blank_inventory(self.total_pages)),
                cx,
            );
            return;
        }
        let stop = Stop::default();
        self.importing = Some(stop.clone());
        self.inventory = None;
        let generation = self.generation;
        let total_pages = self.total_pages;
        let owner = self.key;
        let worker = stop.clone();
        let task = files::run(path.clone(), cx.background_executor(), move || {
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
                document.imported(read, cx);
            });
        })
        .detach();
    }

    /// Takes the read of the whole document into the live history.
    fn imported(
        &mut self,
        read: Result<crate::pilot_edit::kinds::Inventoried, Error>,
        cx: &mut Context<Self>,
    ) {
        let revision = self.revision.clone();
        let pages = self.pages.clone();
        let Some(edits) = self.edits.as_mut() else {
            return;
        };
        let was_recovering = edits.recovering_drafts();
        let result = read.and_then(|(entities, locked_reply_refs, inventory, metadata)| {
            let count = entities.len();
            edits.set_locked_reply_refs(locked_reply_refs);
            let withdrawn = edits.import_with_pages(entities, &revision, &pages)?;
            let strings = &cx.global::<Settings>().active.strings;
            edits.set_untitled(strings.text("bookmarks.untitled"));
            let unmatched = withdrawn
                .unmatched
                .then(|| strings.text("errors.annotation.unmatchedNote").to_owned());
            let locked = withdrawn
                .locked
                .then(|| strings.text("errors.annotation.keptThread").to_owned());
            for notice in [unmatched, locked].into_iter().flatten() {
                session::add_lasting_notice(notice, cx);
            }
            edits.import_metadata(metadata);
            let report = inventory.to_json();
            edits.set_inventory(inventory);
            Ok((count, report))
        });
        if was_recovering
            && result.is_ok()
            && let Some(edits) = self.edits.as_ref()
        {
            edits.reconcile_recovered_notes(&mut self.notes, &pages);
        }
        let (count, inventory) = match result {
            Ok(applied) => applied,
            Err(error) => {
                self.inventory = Some(AnnotationInventory::interrupted(
                    self.total_pages,
                    crate::pilot_edit::InventoryOmission::DocumentParseFailure,
                ));
                session::log(
                    serde_json::json!({"event": "annotations-unreadable", "code": error.code}),
                    cx,
                );
                if let Some(edits) = self.edits.as_mut() {
                    edits.go_on_without_read();
                }
                self.persist_drafts(cx);
                cx.notify();
                return;
            }
        };
        let inv_json = inventory;
        self.inventory = None;
        session::log(
            serde_json::json!({
                "event": "annotations-read",
                "count": count,
                "inventory": inv_json,
            }),
            cx,
        );
        self.persist_drafts(cx);
        // The PDF read may change a recovered pending label's exact
        // paint fields (e.g. geometry/font rounding). Shape the
        // reconciled history, not the pre-import envelope.
        self.refresh_previews(cx);
        cx.notify();
    }

    /// Whether `grant` names this document: the file it opened, even if renamed since, or the one it
    /// saves to. A file this app has just written is a new document.
    pub fn shows(&self, grant: &Grant) -> bool {
        if !self.published_destination || grant.written().is_some() {
            return false;
        }
        match &self.grant {
            Some(own) => own.same_document(grant),
            None => self.joins(grant),
        }
    }

    // Save retires the old grant and installs the published version instead. Recovered edits never had one:
    // what they opened on tells, while that is still this document's version.
    pub(crate) fn changed_on_disk(&self, grant: &Grant) -> bool {
        if let Some(old) = &self.grant {
            return !old.may_reuse(grant);
        }
        let is_opened = crate::store::witness::same(self.version(), Some(&grant.fact()))
            && (self.edits.as_ref()).is_some_and(|edits| edits.opened_as(grant.version()));
        !grant.is_djvu() && !is_opened
    }

    pub(crate) fn matches_opening(
        &self,
        grant: &Grant,
        digests: Option<&session::Digests>,
    ) -> bool {
        self.shows(grant) && (!self.changed_on_disk(grant) || self.matches_content(digests))
    }

    pub(super) fn reopen(
        &self,
        view: &crate::viewport::Viewer,
        digests: Option<&session::Digests>,
        cx: &App,
    ) -> Reopen {
        if self.matches_content(digests) {
            Reopen::Same
        } else if view.shows_unsaved(cx) {
            Reopen::Conflict
        } else if view.is_busy_for_reload(cx) {
            Reopen::Busy {
                saving: self.saving,
            }
        } else {
            Reopen::Reload
        }
    }

    pub(crate) fn matches_content(&self, digests: Option<&session::Digests>) -> bool {
        let version = self
            .version()
            .or_else(|| self.grant.as_ref().map(Grant::version));
        digests.is_some_and(|(_, hits)| {
            version.is_some_and(|v| hits.iter().any(|(k, w)| *k == self.key && w == v))
        })
    }

    pub(super) fn reopen_check(
        &self,
        grant: &Grant,
    ) -> Option<(u64, String, Result<String, crate::pilot_edit::Opening>)> {
        if !self.shows(grant) || !self.changed_on_disk(grant) {
            return None;
        }
        let version = self
            .version()
            .or_else(|| self.grant.as_ref().map(Grant::version))?;
        if !crate::store::witness::same_length(Some(version), Some(grant.version())) {
            return None;
        }
        let check = if let Some(content) = crate::store::witness::content_fact(version) {
            Ok(content.to_owned())
        } else if let Some(receipt) = &self.published {
            // A Save replaces the opened bytes, even if the metadata happens to match.
            Ok((receipt.witness == version)
                .then(|| receipt.sha256.clone())
                .flatten()?)
        } else {
            Err(self
                .edits
                .as_ref()?
                .opening(version)
                .filter(crate::pilot_edit::Opening::has_whole)?)
        };
        Some((self.key, version.to_owned(), check))
    }

    pub(super) fn touched(&mut self, grant: &Grant, content: &str) {
        self.earlier_version = false;
        self.version = Some(format!("{} {content}", grant.fact()));
        self.grant = Some(grant.clone());
        if let Some(revision) = crate::engine::witness_revision(grant.version()) {
            self.scan
                .retime_file(self.generation, revision, Some(grant.version().to_owned()));
        }
    }

    /// Whether `grant` is the file this document saved. A reader that began before the Save can come late: it has
    /// the replaced file under the same name.
    fn joins(&self, grant: &Grant) -> bool {
        let version = self.version.as_deref();
        grant.names(&self.destination, version) && !grant.is_another_file(version)
    }

    /// A view that attaches late can still hold the file a Save As left behind.
    pub fn adopt_grant(&mut self, grant: &Grant) {
        if self.published_destination && self.grant.is_none() && self.joins(grant) {
            self.grant = Some(grant.clone());
            if let Some(on_disk) = &mut self.scan.on_disk {
                on_disk
                    .file
                    .version
                    .get_or_insert_with(|| grant.version().to_owned());
            }
        }
    }

    /// Where Save publishes: the destination once the store has one, else the file as opened.
    pub fn destination(&self) -> PathBuf {
        self.destination.clone()
    }

    /// As a Save leaves the document: no view has opened the file it wrote.
    #[cfg(test)]
    pub(crate) fn saved_for_test(&mut self) {
        self.version = crate::store::witness::path_fact(&self.destination).unwrap();
        self.grant = None;
    }

    /// The on-disk source, including a protected original that needs Save As.
    pub fn published_path(&self) -> Option<&Path> {
        self.published_destination.then_some(&self.destination)
    }

    /// The original reader revision only describes the pages before the first change.
    pub(crate) fn opening_revision(&self) -> Option<&str> {
        (self.generation == 0).then_some(&self.revision)
    }

    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    pub(super) fn expected_file_revision(&self) -> Option<String> {
        if let Some(on_disk) = self
            .scan
            .on_disk
            .as_ref()
            .filter(|d| d.generation == self.generation && d.sha256.is_some())
        {
            return Some(on_disk.file.revision.clone());
        }
        let witness = self
            .version
            .as_deref()
            .or_else(|| self.grant.as_ref().map(Grant::version));
        witness
            .and_then(crate::engine::witness_revision)
            .or_else(|| self.scan.on_disk.as_ref().map(|d| d.file.revision.clone()))
            .or_else(|| (!self.revision.is_empty()).then(|| self.revision.clone()))
    }

    /// What a reading place needs to mean the same after a restart. A document without a file is its directory.
    pub(crate) fn pages_version(&self) -> Option<super::navigation::Pages> {
        let edits = self.edits.as_ref();
        if edits.is_some_and(PilotEdit::changed_since_crash) {
            return None;
        }
        let version = (self.version.clone())
            .or_else(|| self.grant.as_ref().map(Grant::fact))
            .or_else(|| self.directory.clone())?;
        Some((version, edits.map_or(1, PilotEdit::file_revision)))
    }

    /// A newly combined PDF only has a private working copy until its first Save As.
    pub fn saved_path(&self) -> Option<&Path> {
        (!self.requires_save_as).then_some(&self.destination)
    }

    /// Whether a plain Save of this document must open Save As rather than writing in place.
    /// Documents without a published PDF on disk (unplaced documents and opened pictures) always
    /// need a file name; a signed PDF already on disk needs one only when there is something to save.
    pub fn save_needs_name(&self) -> bool {
        self.published_path().is_none()
            || self.edits.as_ref().is_some_and(PilotEdit::unplaced)
            || (self.requires_save_as && (self.dirty() || self.save_failed() || self.ocr.active()))
    }

    /// Adopt the exact store authority at the existing edit, draft and publication settlement points.
    /// Returns whether the working revision path changed.
    pub(super) fn adopt_projection(&mut self, projection: DocumentProjection) -> bool {
        let working_changed = projection.working.as_ref().map(|lease| &lease.path)
            != self.working.as_ref().map(|lease| &lease.path);
        if !projection.published_destination || self.destination != projection.destination {
            self.grant = None;
        }
        self.picture = projection.picture;
        self.destination = projection.destination;
        self.published_destination = projection.published_destination;
        self.directory = projection.directory;
        self.requires_save_as = projection.requires_save_as;
        self.pages_missing = projection.pages_missing;
        self.working = projection.working.map(std::sync::Arc::new);
        self.version = projection.version;
        working_changed
    }

    pub fn lease(&self) -> Option<std::sync::Arc<ReadLease>> {
        self.working.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_working_for_test(&mut self, working: Option<std::sync::Arc<ReadLease>>) {
        self.working = working;
    }

    #[cfg(test)]
    pub(crate) fn enable_draft_persistence_for_test(&mut self) {
        self.persist = true;
    }

    /// The working read lease only when it owns `path`.
    pub fn lease_for(&self, path: &Path) -> Option<std::sync::Arc<ReadLease>> {
        self.working
            .as_ref()
            .filter(|lease| lease.path == path)
            .cloned()
    }

    /// The bytes a view opens, paired with their working read lease when the store owns them.
    pub fn view_source(&self) -> (PathBuf, Option<std::sync::Arc<ReadLease>>) {
        match &self.working {
            Some(lease) => (lease.path.clone(), Some(lease.clone())),
            None => (self.destination(), None),
        }
    }

    /// The bytes a view opens.
    pub fn view_path(&self) -> PathBuf {
        self.view_source().0
    }

    pub(crate) fn clean_picture(&self) -> Option<&Path> {
        self.picture
            .as_ref()
            .map(|image| image.path.as_path())
            .filter(|_| !self.published_destination && !self.unsaved())
    }

    pub fn name(&self) -> String {
        self.clean_picture()
            .unwrap_or(&self.destination)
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
        self.views.len()
    }

    pub fn first_tab(&self) -> Option<&str> {
        self.views.first().map(String::as_str)
    }

    pub fn attach_tab(&mut self, tab: &str) {
        self.views.push(tab.to_owned());
    }

    #[cfg(test)]
    pub fn attach(&mut self) {
        self.attach_tab("");
    }

    #[cfg(test)]
    pub fn detach(&mut self, discarded: bool, cx: &mut Context<Self>) {
        let tab = self.views.last().cloned().unwrap_or_default();
        self.detach_tab(&tab, discarded, cx);
    }

    /// A view closed. The last one retires the directory when nothing is unsaved, or when the reader
    /// discarded the changes, so no later start offers them again.
    pub fn detach_tab(&mut self, tab: &str, discarded: bool, cx: &mut Context<Self>) {
        if let Some(index) = self.views.iter().position(|id| id == tab) {
            self.views.remove(index);
            if let Some((owner, _)) = &mut self.ocr_save
                && owner == tab
                && let Some(next) = self.views.first()
            {
                owner.clone_from(next);
                cx.notify();
            }
            if index == 0 && !self.views.is_empty() {
                // The surviving windows now checkpoint against a new root.
                cx.notify();
            }
        }
        if self.views.is_empty() {
            self.cancel_import(cx);
            self.ocr.cancel();
            self.cancel_correction(cx);
            self.cancel_paging(cx);
            self.stop_scan_run(cx);
            self.drafts.copy = None;
            self.scan.stop_all();
            self.search.clear();
            self.flush_scan_preferences_sync(cx);
        }
        // An OCR result being committed settles like a Save: its directory stays for the next start.
        if !self.views.is_empty() || self.changing_bytes() {
            return;
        }
        let discarded = discarded && !self.leaves_waiting();
        if !discarded && self.unsaved() {
            return;
        }
        // Now, not on a worker: a quit that follows must not leave discarded work to come back.
        self.drafts.reset();
        self.settle_flushes();
        if let Some(edits) = &self.edits {
            self.working = None;
            close_edits(edits, discarded, cx);
        }
        session::forget(cx.entity_id(), cx);
    }

    /// Whether the last Save left out recovered metadata, whatever else was edited since.
    pub fn saved_without_waiting(&self) -> bool {
        self.saved_without_waiting
    }

    /// Whether all that is unsaved is recovered metadata the last Save could not write. A close asks
    /// nothing more about it and leaves it for the next start.
    pub fn leaves_waiting(&self) -> bool {
        self.saved_without_waiting
            && self
                .edits
                .as_ref()
                .is_some_and(PilotEdit::only_metadata_waits)
    }

    /// Retires explicitly discarded unsaved edits right before an irrevocable
    /// update restart so the reopened tab comes back clean from disk.
    pub fn discard_for_restart(&mut self, cx: &mut Context<Self>) {
        if self.leaves_waiting() {
            return;
        }
        self.cancel_import(cx);
        self.ocr.cancel();
        self.scan.stop_all();
        self.drafts.reset();
        self.settle_flushes();
        self.notes = NoteDrafts::new();
        self.owners.clear();
        if let Some(edits) = self.edits.take() {
            self.working = None;
            self.directory = None;
            // No checkpoint names the discarded result again.
            self.published_destination &= !edits.unplaced();
            close_edits(&edits, true, cx);
        }
        cx.notify();
    }

    /// Advances the document's byte generation and drops any queued scan run whose admitted basis
    /// is now stale so its working read lease is released immediately. `edits` hold the new bytes
    /// already; `map` says where the change moved pages.
    pub(super) fn advance_generation(&mut self, map: Option<&PageMap>) {
        // A draft receipt still naming the previous bytes cannot change the new
        // revision's directory, lease, or flush acknowledgement.
        self.drafts.reset();
        self.generation += 1;
        self.reopening = None;
        self.ocr.revised();
        self.scan.expire_queued_run(self.generation);
        if let Some(edits) = &self.edits {
            self.ocr.moved(edits.file_revision(), map);
            if let Some(offer) = &mut self.scan.ocr_offer {
                offer.revised(edits.file_revision(), map);
            }
        }
    }

    /// Replaces the history after a change made in one view; every view projects it.
    pub fn set_edits(&mut self, _tab: &str, edits: PilotEdit, cx: &mut Context<Self>) -> bool {
        self.apply_edits(edits, &[], cx)
    }
    pub fn apply_edits(
        &mut self,
        mut edits: PilotEdit,
        committed: &[String],
        cx: &mut Context<Self>,
    ) -> bool {
        if crate::application::update::sealed(cx) {
            session::log(
                serde_json::json!({"event": "edit-held", "reason": "update-restart"}),
                cx,
            );
            cx.notify();
            return false;
        }
        // Editing waits while a page operation runs; its result replaces the live state.
        if self.paging() {
            session::log(
                serde_json::json!({"event": "edit-held", "reason": "page-operation"}),
                cx,
            );
            cx.notify();
            return false;
        }
        // Commit an admitted composition and its edit in one draft write.
        self.notes
            .retain(|_, n| !committed.iter().any(|id| id == n.id()));
        // An Undo or Redo of a file entry changed the current bytes: every view reads them again.
        let changed_bytes = self.edits.as_ref().map(PilotEdit::bytes) != Some(edits.bytes());
        let changed_store = self
            .edits
            .as_ref()
            .is_none_or(|old| !edits.shares_store(old));
        if changed_store && !changed_bytes {
            self.drafts.reset();
        }
        let mut switched_working = false;
        if changed_bytes || changed_store {
            if changed_store {
                self.grant = None;
            }
            switched_working = self.adopt_projection(edits.projection());
        }
        let movement = (changed_bytes && !edits.same_page_order())
            .then(|| (edits.moved(), edits.moved_checkpoint()));
        if self.saving
            && let Some(current) = &self.edits
        {
            edits.keep_saves_of(current);
        }
        self.edits = Some(edits);
        if changed_bytes || switched_working {
            let map = movement.as_ref().and_then(|(moved, _)| moved.as_deref());
            self.advance_generation(map);
        }
        if let Some((moved, checkpoint)) = movement {
            self.moved(moved, checkpoint);
        }
        self.persist_drafts(cx);
        if !changed_bytes && !switched_working {
            self.refresh_previews(cx);
        }
        cx.notify();
        true
    }

    /// One shaping worker for the current shared history, not one per linked
    /// pane. Queue another pass only when an owner mutation asks while the
    /// worker is active; a refused or failed preview never spins on notify.
    fn refresh_previews(&mut self, cx: &mut Context<Self>) {
        if self.pages.is_empty() || self.preview_pages_generation != self.generation {
            return;
        }
        let Some(mut shaped) = self.edits.clone().filter(PilotEdit::stale_previews) else {
            return;
        };
        if self.shaping_previews {
            self.previews_again = true;
            return;
        }
        self.shaping_previews = true;
        let pages = self.pages.clone();
        let generation = self.generation;
        let task = files::run(self.lane(), cx.background_executor(), move || {
            shaped.regenerate_previews(|index| pages.get(index as usize).copied());
            shaped
        });
        cx.spawn(async move |this, cx| {
            let shaped = task.await;
            let _ = this.update(cx, |doc, cx| {
                doc.shaping_previews = false;
                let again = std::mem::take(&mut doc.previews_again);
                if doc.generation == generation {
                    doc.adopt_previews(&shaped, cx);
                }
                if again {
                    doc.refresh_previews(cx);
                }
            });
        })
        .detach();
    }

    /// Takes FreeText previews shaped on a worker; the labels they show have not changed since.
    pub fn adopt_previews(&mut self, shaped: &PilotEdit, cx: &mut Context<Self>) {
        if let Some(edits) = &mut self.edits {
            edits.adopt_previews(shaped);
            cx.notify();
        }
    }

    /// A view can only change its own composition. An idle linked view,
    /// including a view in another window, cannot erase a different draft.
    #[cfg(test)]
    pub fn set_note(&mut self, tab: &str, note: Option<NoteDraft>, cx: &mut Context<Self>) {
        self.replace_notes(tab, note.into_iter().collect(), cx);
    }

    pub fn release_cards(&mut self, view: gpui::EntityId) {
        self.owners.retain(|_, owner| owner.view != view);
    }

    pub fn sync_cards(
        &mut self,
        tab: &str,
        view: gpui::EntityId,
        mut notes: Vec<(NoteDraft, bool)>,
        cx: &mut Context<Self>,
    ) {
        if self.owners.values().any(|o| o.tab == tab && o.view != view) {
            return;
        }
        notes.retain(|(n, _)| self.note_owner(n.id()).is_none_or(|owner| owner == tab));
        self.release_cards(view);
        for (n, composing) in &notes {
            let pending = (*composing || n.has_local_changes()).then_some(n.page());
            self.owners.insert(
                n.id().to_owned(),
                CardOwner {
                    tab: tab.to_owned(),
                    view,
                    pending,
                    composing: *composing,
                },
            );
        }
        self.replace_notes(tab, notes.into_iter().map(|(n, _)| n).collect(), cx);
    }

    fn replace_notes(&mut self, tab: &str, mut notes: Vec<NoteDraft>, cx: &mut Context<Self>) {
        notes.retain(NoteDraft::worth_recovering);
        if (!notes.is_empty() && crate::application::update::sealed(cx))
            || self.notes.for_tab(tab).eq(&notes)
        {
            return;
        }
        let had_changes = self.has_open_note();
        let added = self.notes.replace_tab(tab, notes);
        self.persist_drafts(cx);
        if added || had_changes != self.has_open_note() {
            cx.notify();
        }
    }

    /// A note or label whose text is not saved yet. An emptied label is only kept for recovery.
    pub fn has_open_note(&self) -> bool {
        self.notes.values().any(NoteDraft::has_local_changes)
    }

    /// A picture's target is fixed before the picker or decoder starts. The view owns
    /// the strong lease until Apply or Cancel; a dropped view cannot strand a lease.
    pub fn reserve_picture(
        &mut self,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> Result<std::sync::Arc<()>, Error> {
        if crate::application::update::sealed(cx) {
            return Err(Error::new("busy", "updates.restartingStatus"));
        }
        self.current(generation)?;
        if self.paging() {
            return Err(Error::new(
                "busy",
                "Finish the page operation before placing a picture.",
            )
            .with_reason(crate::engine::UserReason::FinishPageOperation));
        }
        self.pictures
            .retain(|picture| picture.lease.strong_count() != 0);
        let lease = std::sync::Arc::new(());
        self.pictures.push(Picture {
            lease: std::sync::Arc::downgrade(&lease),
            placed: None,
        });
        cx.notify();
        Ok(lease)
    }

    pub fn has_open_picture(&self) -> bool {
        self.pictures
            .iter()
            .any(|picture| picture.lease.strong_count() != 0)
    }

    /// The picture of `lease` is placed like this now; `None` once the view let it go.
    pub fn set_picture(
        &mut self,
        lease: &std::sync::Arc<()>,
        placed: Option<Annotation>,
        cx: &mut Context<Self>,
    ) {
        if placed.is_some() && crate::application::update::sealed(cx) {
            return;
        }
        let weak = std::sync::Arc::downgrade(lease);
        let Some(index) = self
            .pictures
            .iter()
            .position(|picture| picture.lease.ptr_eq(&weak))
        else {
            return;
        };
        if placed.is_some() {
            self.pictures[index].placed = placed;
        } else {
            self.pictures.remove(index);
        }
        cx.notify();
        self.persist_drafts(cx);
    }

    /// The pictures being placed, without those still picked or read from their file.
    fn placed_pictures(&self) -> impl Iterator<Item = &Annotation> {
        self.pictures
            .iter()
            .filter(|picture| picture.lease.strong_count() != 0)
            .filter_map(|picture| picture.placed.as_ref())
    }

    fn drafting(&self, edits: &PilotEdit) -> Drafting {
        Drafting {
            generation: edits.generation(),
            review: self.review.pending(),
            notes: self.notes.clone(),
            pictures: self.placed_pictures().cloned().collect(),
            removed_by_agent: self.agent_removed_count(),
        }
    }

    /// Apply against the live shared history, never a stale pane projection.
    /// Refusal leaves the view's picture draft intact.
    pub fn accept_picture(
        &mut self,
        tab: &str,
        lease: &std::sync::Arc<()>,
        image: Annotation,
        author: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<PilotEdit, Error> {
        if crate::application::update::sealed(cx) {
            return Err(Error::new("busy", "updates.restartingStatus"));
        }
        if self.paging() {
            return Err(Error::new(
                "busy",
                "Finish the page operation before placing a picture.",
            )
            .with_reason(crate::engine::UserReason::FinishPageOperation));
        }
        let weak = std::sync::Arc::downgrade(lease);
        let Some(index) = self
            .pictures
            .iter()
            .position(|picture| picture.lease.ptr_eq(&weak))
        else {
            return Err(
                Error::new("image", "The document changed. Your picture was kept.")
                    .with_reason(crate::engine::UserReason::PictureKept),
            );
        };
        let mut edits = self.edits.clone().ok_or_else(|| {
            Error::new("image", "The document is not editable.")
                .with_reason(crate::engine::UserReason::DocumentNotEditable)
        })?;
        edits.set_author(author);
        edits.accept_image(image)?;
        // From here on the history holds it.
        self.pictures.remove(index);
        self.set_edits(tab, edits, cx);
        Ok(self.edits.as_ref().expect("the edit was admitted").clone())
    }

    #[cfg(test)]
    pub fn note<'a>(&'a self, tab: &'a str) -> Option<&'a NoteDraft> {
        self.notes.for_tab(tab).next()
    }
    pub fn notes_for(&self, tab: &str) -> Vec<NoteDraft> {
        self.notes.for_tab(tab).cloned().collect()
    }

    pub fn unfinished_note(&self) -> Option<(&str, usize)> {
        self.owners
            .iter()
            .find_map(|(id, owner)| owner.pending.map(|p| (id.as_str(), p)))
    }

    pub fn note_pending(&self, id: &str) -> bool {
        self.owners.get(id).is_some_and(|o| o.pending.is_some())
            || self
                .notes
                .values()
                .any(|n| n.id() == id && n.has_local_changes())
    }

    pub fn note_owner(&self, id: &str) -> Option<&str> {
        self.owners
            .get(id)
            .map(|owner| owner.tab.as_str())
            .or_else(|| {
                self.notes
                    .iter()
                    .find_map(|(t, n)| (n.id() == id).then_some(t.as_str()))
            })
    }

    pub fn edit_note(
        &mut self,
        tab: &str,
        view: gpui::EntityId,
        note: NoteDraft,
        cx: &mut Context<Self>,
    ) -> Result<NoteDraft, (String, String)> {
        if let Some(owner) = self.owners.get(note.id()).filter(|o| o.composing) {
            return Err((owner.tab.clone(), note.id().to_owned()));
        }
        self.owners.insert(
            note.id().to_owned(),
            CardOwner {
                tab: tab.to_owned(),
                view,
                pending: None,
                composing: false,
            },
        );
        let live = self.notes.values().find(|n| n.id() == note.id()).cloned();
        if let Some(n) = &live {
            self.notes.insert(tab.to_owned(), n.clone());
            self.persist_drafts(cx);
        }
        cx.notify();
        Ok(live.unwrap_or(note))
    }

    /// Why the newest edits are not protected. A write that lost to the new bytes of a running
    /// operation is not a failure: settling that operation writes them again.
    pub fn recovery_failure(&self) -> Option<&Error> {
        let settling = self.changing_bytes();
        self.drafts
            .failure
            .as_ref()
            .filter(|error| !(settling && error.code == "drafts-superseded"))
            .or(self.drafts.partial.as_ref())
    }

    #[cfg(test)]
    pub fn edit_review(
        &mut self,
        page: &crate::ocr::review::Page,
        change: impl FnOnce(&mut crate::ocr::review::Draft),
        cx: &mut Context<Self>,
    ) {
        let page = std::sync::Arc::new(page.clone());
        let base = std::sync::Arc::new(crate::ocr::review::Draft::new(&page));
        self.edit_review_shared(&page, &base, change, cx);
    }

    pub fn edit_review_shared(
        &mut self,
        page: &std::sync::Arc<crate::ocr::review::Page>,
        base: &std::sync::Arc<crate::ocr::review::Draft>,
        change: impl FnOnce(&mut crate::ocr::review::Draft),
        cx: &mut Context<Self>,
    ) -> bool {
        if crate::application::update::sealed(cx) {
            return false;
        }
        if !self.review.edit_shared(page, base, change) {
            return false;
        }
        self.persist_drafts(cx);
        cx.notify();
        true
    }

    pub fn discard_previous_review(
        &mut self,
        number: u32,
        expected: &std::sync::Arc<crate::ocr::review::Draft>,
        cx: &mut Context<Self>,
    ) -> bool {
        if crate::application::update::sealed(cx) || !self.review.discard_previous(number, expected)
        {
            return false;
        }
        self.persist_drafts(cx);
        cx.notify();
        true
    }

    /// Work the crash checkpoint keeps, including drafts that a PDF Save cannot apply.
    pub fn unsaved(&self) -> bool {
        self.dirty()
            || self.review.pending().is_some()
            || self.has_open_note()
            || self.placed_pictures().next().is_some()
    }

    /// Even when Save has nothing to write, an unconfirmed change cannot be called saved.
    pub fn shows_unsaved(&self) -> bool {
        self.unsaved() || self.edits.as_ref().is_some_and(PilotEdit::uncertain)
    }

    /// PDF edits and review drafts share one directory. Never retire it for a
    /// partial answer or after another view changed either kind of work.
    pub(super) fn discard_confirmed(&self, answers: &super::close::Confirmations) -> bool {
        let review = self.review.pending();
        let dirty = self.edits.as_ref().filter(|edits| edits.dirty());
        (dirty.is_some() || review.is_some() || self.has_open_note())
            && self
                .notes
                .iter()
                .all(|(tab, n)| !n.has_local_changes() || answers.covers_note(tab, n))
            && dirty.is_none_or(|edits| answers.covers_document(self.key, edits.generation()))
            && review.is_none_or(|generation| answers.covers_review(self.key, generation))
    }

    /// Unsaved work that is not on the disk, apart from what the reader chose in `answers` not to keep.
    pub(super) fn at_risk(&self, answers: &super::close::Confirmations) -> bool {
        let kept = self.edits.as_ref().is_some_and(|edits| {
            edits.dirty() && !answers.covers_document(self.key, edits.generation())
        }) || self
            .notes
            .iter()
            .any(|(tab, note)| note.has_local_changes() && !answers.covers_note(tab, note))
            || self
                .review
                .pending()
                .is_some_and(|generation| !answers.covers_review(self.key, generation))
            || self.placed_pictures().next().is_some();
        // A write that runs can still replace `stored` on the disk. So can the change of the pages, and
        // the end of a Save.
        let settled = !self.saving && !self.paging() && !self.drafts.writing;
        let is_stored = settled
            && self.drafts.partial.is_none()
            && self
                .edits
                .as_ref()
                .is_some_and(|edits| self.drafts.stored.as_ref() == Some(&self.drafting(edits)));
        kept && !is_stored
    }

    /// Writes the drafts now, if they changed, and resolves once the directory holds the latest
    /// edits and notes: true when they were written, false when the write failed (W42).
    pub fn flush_drafts(
        &mut self,
        cx: &mut Context<Self>,
    ) -> futures::channel::oneshot::Receiver<bool> {
        let (sender, receiver) = futures::channel::oneshot::channel();
        // A refusal may be visible before its receipt reaches the window.
        // Answer existing requests first, then retry under a new state number.
        if self.during_save.is_some() {
            self.settle_flushes();
        }
        self.write_drafts(cx, true);
        self.drafts.flushes.push(sender);
        self.settle_flushes();
        if let Some(during) = self.during_save.clone()
            && !self.drafts.flushes.is_empty()
        {
            // Register before starting the write so even an immediate refusal
            // answers this request through the numbered receipt.
            let task = files::run_apart(cx.background_executor(), move || during.write());
            cx.background_executor().spawn(task).detach();
        }
        receiver
    }

    /// As `flush_drafts`, and true only when the unsaved work was read back from the disk.
    pub fn prove_drafts(
        &mut self,
        cx: &mut Context<Self>,
    ) -> futures::channel::oneshot::Receiver<bool> {
        self.drafts.prove = true;
        self.flush_drafts(cx)
    }

    /// Whether the next start brings back exactly this unsaved work, as `prove_drafts` found it.
    pub fn unsaved_work_proven(&self) -> bool {
        self.drafts.proven
            && !self.drafts.writing
            && self
                .edits
                .as_ref()
                .is_some_and(|edits| self.drafts.stored.as_ref() == Some(&self.drafting(edits)))
    }

    pub(crate) fn settle_flushes(&mut self) {
        if self.drafts.flushes.is_empty() {
            return;
        }
        let Some(written) = self.flush_result() else {
            return;
        };
        for flush in self.drafts.flushes.drain(..) {
            let _ = flush.send(written);
        }
    }

    /// A handover keeps its waiters until the latest side receipt arrives or
    /// the ordinary writer takes them back. A current refusal answers immediately.
    fn flush_result(&self) -> Option<bool> {
        if let Some(during) = &self.during_save {
            let Some(written) = during.write_result() else {
                return (self.save_hangs() && during.waiting_for_place()).then_some(false);
            };
            if !written {
                return Some(false);
            }
            return self
                .drafts
                .queued
                .is_none()
                .then(|| self.is_kept_beside_save());
        }
        if self.drafts.writing || (self.persist && (self.saving || self.paging())) {
            return None;
        }
        // The old crash checkpoint stays intact until its working baseline
        // arrives. Never acknowledge a newer composition as already stored.
        let deferred = self.persist
            && self.edits.as_ref().is_some_and(|edits| {
                edits.recovering_drafts()
                    && self.drafts.stored.as_ref() != Some(&self.drafting(edits))
            });
        if deferred && self.importing.is_some() {
            return None;
        }
        Some(!deferred && self.drafts.partial.is_none() && self.drafts.failure.is_none())
    }

    fn persist_drafts(&mut self, cx: &mut Context<Self>) {
        self.write_drafts(cx, false);
        self.settle_flushes();
    }

    fn write_drafts(&mut self, cx: &mut Context<Self>, flushing: bool) {
        let Some(edits) = &self.edits else {
            return;
        };
        if !self.persist || self.paging() {
            return;
        }
        if self.during_save.is_some() {
            if !edits.recovering_drafts() {
                self.write_during_save(cx, flushing);
            }
            return;
        }
        let wanted = self.drafting(edits);
        let stored = self.drafts.stored.as_ref() == Some(&wanted);
        // Until the baseline arrives, the drafts on disk can be read back but not replaced.
        if edits.recovering_drafts() && !(self.drafts.prove && stored) {
            return;
        }
        // Even a return to the previous text needs a follow-up when an
        // intervening write is still about to replace it.
        if self.drafts.writing {
            self.drafts.again = true;
            return;
        }
        let prove = std::mem::take(&mut self.drafts.prove);
        if stored && !prove {
            if self.drafts.failure.take().is_some() {
                cx.emit(DraftReceiptChanged { refresh: true });
            }
            return;
        }
        self.drafts.writing = true;
        let (mut edits, partial) = with_drafts(edits, &wanted.pictures, &self.review, cx);
        edits.set_removed_by_assistant(wanted.removed_by_agent);
        let complete = partial.is_none();
        if self.drafts.partial != partial {
            self.drafts.partial = partial;
            cx.emit(DraftReceiptChanged { refresh: true });
        }
        let revision = self.revision.clone();
        let notes = wanted.notes.clone();
        let permit = std::sync::Arc::downgrade(&self.drafts.permit);
        let writer = permit.clone();
        let task = files::run_apart(cx.background_executor(), move || {
            if prove {
                edits.prove_drafts_with_projection(stored, &revision, &notes, &writer)
            } else {
                edits.store_drafts_with_projection(&revision, &notes, &writer)
            }
        });
        cx.spawn(async move |this, cx| {
            let (result, projection) = task.await;
            let _ = this.update(cx, |document, cx| {
                let proven = prove && complete;
                document.settle_draft_receipt(permit, wanted, proven, result, projection, cx);
            });
        })
        .detach();
    }

    /// The Save's worker holds the directory: the latest state goes beside its drafts, and into the
    /// revision the Save commits.
    fn write_during_save(&mut self, cx: &mut Context<Self>, flushing: bool) {
        let (Some(during), Some(edits)) = (self.during_save.clone(), &self.edits) else {
            return;
        };
        let wanted = self.drafting(edits);
        let is_queued = self.drafts.failure.is_none()
            && matches!(&self.drafts.queued, Some(queued) if queued.content == wanted);
        if (is_queued || self.drafts.stored.as_ref() == Some(&wanted))
            && (!flushing || during.is_written())
        {
            return;
        }
        let (edits, partial) = with_drafts(edits, &wanted.pictures, &self.review, cx);
        let (number, needs_writer) = during.update(edits, wanted.notes.clone());
        let dropped_stored = self.drafts.stored.take().is_some();
        self.drafts.queued = Some(Queued {
            number,
            content: wanted,
            partial,
        });
        if dropped_stored {
            cx.notify();
        }
        // A flush launches its own write outside the file lanes.
        if needs_writer && !flushing {
            cx.background_executor()
                .spawn(async move { during.write() })
                .detach();
        }
    }

    /// The answer to a write while the Save runs: only then does the document count as protected, or not.
    fn settle_side_receipt(
        &mut self,
        (state, result): crate::pilot_edit::SideWrite,
        cx: &mut Context<Self>,
    ) {
        // A newer state is on its way, and its answer counts.
        let Some(queued) = self.drafts.queued.take_if(|queued| queued.number <= state) else {
            return;
        };
        let refresh = self.drafts.failure.as_ref() != result.as_ref().err()
            || self.drafts.partial != queued.partial;
        match result {
            Err(error) => self.draft_refused(error, cx),
            Ok(()) => {
                self.drafts.stored = Some(queued.content);
                self.drafts.partial = queued.partial;
                self.drafts.failure = None;
                self.drafts.retry = None;
            }
        }
        cx.emit(DraftReceiptChanged { refresh });
    }

    /// The disk does not have the newest unsaved work. The reader is told, and it is tried again.
    fn draft_refused(&mut self, error: Error, cx: &mut Context<Self>) {
        // Not once more for each try of the same failure.
        if self.drafts.failure.as_ref().map(|last| &last.code) != Some(&error.code) {
            session::log(
                serde_json::json!({"event": "drafts-refused", "code": error.code}),
                cx,
            );
        }
        self.drafts.stored = None;
        self.drafts.failure = Some(error);
        self.drafts.retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFTS_RETRY).await;
            let _ = this.update(cx, |document, cx| {
                if document.drafts.failure.is_some() {
                    document.persist_drafts(cx);
                }
            });
        }));
    }

    /// A worker result belongs to one permit and byte generation. A newer
    /// generation invalidates its permit before any replacement draft is queued.
    fn settle_draft_receipt(
        &mut self,
        permit: std::sync::Weak<()>,
        wanted: Drafting,
        proven: bool,
        result: Result<Option<String>, Error>,
        projection: Option<DocumentProjection>,
        cx: &mut Context<Self>,
    ) {
        if !std::sync::Weak::ptr_eq(&permit, &std::sync::Arc::downgrade(&self.drafts.permit)) {
            return;
        }
        let previous_directory = self.directory.clone();
        let previous_failure = self.drafts.failure.clone();
        let metadata_changed = projection.as_ref().is_some_and(|next| {
            self.destination != next.destination
                || self.published_destination != next.published_destination
                || self.requires_save_as != next.requires_save_as
                || self.pages_missing != next.pages_missing
                || self.version != next.version
        });
        self.drafts.writing = false;
        self.drafts.proven = proven && result.is_ok();
        let version_changed = projection
            .as_ref()
            .is_some_and(|next| self.version != next.version);
        let switched_working = projection
            .map(|projection| self.adopt_projection(projection))
            .unwrap_or(false);
        if !switched_working
            && version_changed
            && let Some(version) = self.version.as_deref()
            && let Some(revision) = crate::engine::witness_revision(version)
        {
            self.scan
                .retime_file(self.generation, revision, Some(version.to_owned()));
        }
        if switched_working {
            // The document moved to a working copy (for example after the opened file moved or
            // changed): every view must reopen it without discarding this settled draft receipt.
            self.generation += 1;
            self.reopening = None;
            self.ocr.revised();
            self.scan.expire_queued_run(self.generation);
        }
        match result {
            Ok(directory) => {
                self.directory = directory;
                self.drafts.stored = Some(wanted);
                self.drafts.failure = None;
                self.drafts.retry = None;
                if self.directory.is_some() && self.drafts.copy.is_none() {
                    self.drafts.copy = Some(cx.spawn(async move |this, cx| {
                        let lifetime = std::sync::Arc::new(());
                        let mut progress = crate::pilot_edit::CopyProgress::default();
                        progress.permits = Some([permit, std::sync::Arc::downgrade(&lifetime)]);
                        while let Ok(Some((path, edits))) = this.read_with(cx, |doc, _| {
                            doc.edits.clone().map(|edits| (doc.destination(), edits))
                        }) {
                            let (retry, next) =
                                files::run(path, cx.background_executor(), move || {
                                    (edits.keep_copy(&mut progress), progress)
                                })
                                .await;
                            if !retry {
                                break;
                            }
                            progress = next;
                            cx.background_executor().timer(DRAFTS_RETRY).await;
                        }
                    }));
                }
            }
            Err(error) => self.draft_refused(error, cx),
        }
        if std::mem::take(&mut self.drafts.again) {
            self.write_drafts(cx, false);
        }
        self.settle_flushes();
        if switched_working || metadata_changed {
            cx.notify();
        } else {
            // The first directory needs a window checkpoint, even without an edit.
            cx.emit(DraftReceiptChanged {
                refresh: self.directory != previous_directory
                    || self.drafts.failure != previous_failure
                    || proven,
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn deliver_draft_receipt_for_test(
        &mut self,
        proven: bool,
        result: Result<Option<String>, Error>,
        projection: Option<DocumentProjection>,
        cx: &mut Context<Self>,
    ) {
        let permit = std::sync::Arc::downgrade(&self.drafts.permit);
        let wanted = self.drafting(self.edits.as_ref().unwrap());
        self.drafts.writing = true;
        self.settle_draft_receipt(permit, wanted, proven, result, projection, cx);
    }

    /// S1 of a Save from any view, or of Repair PDF and Save (`repair`, M18). `None` when one is
    /// already running.
    pub fn begin_save(
        &mut self,
        intent: SaveIntent,
        revision: &str,
        pages: std::sync::Arc<[crate::layout::PageBox]>,
        cx: &mut Context<Self>,
    ) -> Option<Result<SaveTicket, Error>> {
        let record = |status: &'static str, cx: &Context<Self>| {
            crate::app_log::interaction(|| crate::app_log::Event::SaveRequest {
                doc: cx.entity_id().as_u64(),
                status,
                save_as: matches!(intent.kind(), SaveKind::SaveAs | SaveKind::NewCopy),
            });
        };
        if self.saving {
            record("saving", cx);
            return None;
        }
        if crate::application::update::sealed(cx) {
            record("restart", cx);
            return Some(Err(Error::new("restarting", "updates.restartingStatus")));
        }
        if self.has_open_picture() {
            record("picture", cx);
            return Some(Err(Error::new(
                "busy",
                "Finish or cancel the picture being placed first.",
            )
            .with_reason(crate::engine::UserReason::FinishPicture)));
        }
        // M18: a Save of a protected PDF's decrypted copy writes it unprotected; the reader says so first.
        // A Save As that picked the protected file itself is no copy.
        let copy = match &intent {
            SaveIntent::SaveAs { path, fact } => !self.is_own_file(path, fact.as_deref()),
            SaveIntent::NewCopy(_) => true,
            SaveIntent::Save | SaveIntent::Repair => false,
        };
        if self.asks_before_save(copy, cx) {
            record("protection", cx);
            return Some(Err(Error::new(
                "unprotected",
                "Saving removes this PDF's password protection.",
            )));
        }
        let unread = self.importing.is_none()
            && self.inventory().is_some()
            && self
                .edits
                .as_ref()
                .is_some_and(PilotEdit::needs_import_for_save);
        let unreadable = unread && self.annotations_unreadable();
        if unread {
            // The last read failed or was cancelled. Without a new one the answer below would stay for good.
            self.import(cx);
        }
        if unreadable {
            record("unreadable", cx);
            return Some(Err(Error::new(
                "busy",
                "Existing annotations could not be read from this PDF.",
            )
            .with_reason(crate::engine::UserReason::AnnotationsUnreadable)));
        }
        if unread || self.importing.is_some() {
            record("reading", cx);
            return Some(Err(Error::new(
                "busy",
                "Finish reading the annotations before saving.",
            )
            .with_reason(crate::engine::UserReason::SaveReadingAnnotations)));
        }
        if self.changing_bytes() {
            record("busy", cx);
            return Some(Err(Error::new(
                "busy",
                "Another operation is changing the document.",
            )));
        }
        use crate::store::publication::Expected;
        let (save_as, expected) = match &intent {
            SaveIntent::SaveAs { path, fact } => (
                Some(path.as_path()),
                fact.clone().map_or(Expected::Missing, Expected::Version),
            ),
            SaveIntent::NewCopy(path) => (Some(path.as_path()), Expected::Fresh(None)),
            SaveIntent::Save | SaveIntent::Repair => (None, Expected::Any),
        };
        let optimize_lossless = save_as.is_some()
            && cx
                .try_global::<crate::shell::settings::Settings>()
                .is_some_and(|settings| settings.active.optimize_pdf_on_save_as);
        let Some(edits) = self.edits.as_mut() else {
            record("no-edits", cx);
            return None;
        };
        let ticket = edits.begin_save_with_options(
            save_as,
            expected,
            revision,
            pages,
            matches!(intent, SaveIntent::Repair),
            optimize_lossless,
        );
        record(if ticket.is_ok() { "started" } else { "refused" }, cx);
        self.saving = ticket.is_ok();
        if self.saving {
            self.saving_since = std::time::Instant::now();
            self.saving_intent = Some(intent.kind());
            self.was_overtaken = false;
            self.chooser_turns += 1;
            self.chooser_at_save = self.chooser_turns;
            self.failed_save = None;
            self.know_scan_source(cx);
            if let Ok(ticket) = &ticket {
                self.handover(ticket.during(), cx);
            }
        }
        cx.notify();
        Some(ticket)
    }

    pub(super) fn handover(&mut self, during: DuringSave, cx: &mut Context<Self>) {
        let stored = self.drafts.stored.take();
        let can_inherit = self.drafts.partial.is_none() && !self.drafts.writing;
        self.drafts.reset();
        if let Some(edits) = &self.edits {
            let wanted = self.drafting(edits);
            // The Save's worker writes it as soon as it has the directory.
            let (edits, partial) = with_drafts(edits, &wanted.pictures, &self.review, cx);
            let (number, _) = during.update(edits, wanted.notes.clone());
            if can_inherit && partial.is_none() && stored.as_ref() == Some(&wanted) {
                during.mark_stored();
                self.drafts.stored = stored;
            } else {
                self.drafts.queued = Some(Queued {
                    number,
                    content: wanted,
                    partial,
                });
            }
            let mut receipts = during.receipts();
            self.drafts.receipts = Some(cx.spawn(async move |this, cx| {
                while let Some(receipt) = receipts.next().await {
                    let settled = this.update(cx, |document, cx| {
                        document.settle_side_receipt(receipt, cx);
                        document.settle_flushes();
                    });
                    if settled.is_err() {
                        break;
                    }
                }
            }));
            self.during_save = Some(during);
        }
    }

    pub(super) fn end_handover(&mut self, cx: &mut Context<Self>, failed: bool) {
        if let Some(during) = self.during_save.take() {
            during.end();
            self.drafts.reset();
            if failed {
                self.persist_drafts(cx);
            }
        }
    }

    /// S5: settles the Save on the history as it is now. Views reopen at the bytes that hold the edits.
    pub fn finish_save(
        &mut self,
        mut done: SaveDone,
        cx: &mut Context<Self>,
    ) -> Result<crate::pilot_edit::Saved, Error> {
        self.saving = false;
        if let Some(during) = self.during_save.take() {
            during.end();
        }
        let intent = self.saving_intent.take();
        let save_as = matches!(intent, Some(SaveKind::SaveAs | SaveKind::NewCopy));
        let kept_originals = std::mem::take(&mut done.kept_originals);
        let receipt = done.take_receipt();
        let left_out = std::mem::take(&mut done.left_out);
        let edits = self.edits.as_mut().expect("a Save ran on edits");
        let result = edits.finish_save(done);
        self.saved_without_waiting = result.is_ok() && edits.metadata_waits();
        let projection = edits.projection();
        // `begin_save` took what failed before and recorded its chooser turn. Anything since overtakes it.
        self.was_overtaken =
            self.failed_save.is_some() || self.chooser_turns != self.chooser_at_save;
        if !self.was_overtaken {
            if result.is_ok() {
                self.clear_save_failure(cx);
            } else if let Some(kind) = intent {
                self.refuse_save(kind, None, cx);
            }
        }
        // A Save that wrote nothing (refused before any commit, such as `save-as` for a document with no
        // file) leaves the bytes as they were: the views keep them, and a Save As it led to still finds
        // the same document when its dialog returns.
        let switched_working = self.adopt_projection(projection);
        let changed_bytes = result.is_ok() || switched_working;
        if let Ok(saved) = &result {
            self.grant = None;
            if save_as && !matches!(saved, crate::pilot_edit::Saved::Unadopted) {
                // The document is now the copy, which has no protection left to lose.
                self.unprotected_ok = true;
                session::opened_file(&self.destination, cx);
            }
            if !matches!(saved, crate::pilot_edit::Saved::Unadopted) {
                // The file it wrote has no protection to lose.
                self.protected = false;
                self.unsaved_pages.clear();
                // The reader has kept the cleanup's result, so its notice has done its work.
                self.scan.close_notice();
                if self.ocr.unseen && matches!(saved, crate::pilot_edit::Saved::Done) {
                    self.ocr.saved = true;
                }
            }
        }
        if changed_bytes {
            self.advance_generation(None);
        }
        if matches!(&result, Ok(saved) if !matches!(saved, crate::pilot_edit::Saved::Unadopted)) {
            self.earlier_version = false;
            self.published = receipt.clone();
            self.scan_file_saved(receipt.unwrap_or_default(), cx);
        }
        self.drafts.stored = None;
        self.drafts.queued = None;
        self.drafts.receipts = None;
        self.persist_drafts(cx);
        if !changed_bytes {
            self.refresh_previews(cx);
        }
        session::remember_kept_originals(kept_originals, cx);
        session::add_unsaved_copy_notices(left_out, cx);
        crate::app_log::interaction(|| crate::app_log::Event::SaveFinished {
            doc: cx.entity_id().as_u64(),
            save_as,
            outcome: match &result {
                Ok(crate::pilot_edit::Saved::Done) => "saved",
                Ok(_) => "warning",
                Err(_) => "failed",
            },
            dirty: self.dirty(),
            metadata_waits: self.saved_without_waiting,
        });
        cx.notify();
        result
    }
}

/// Match the replaced name and version. A hard link still holds the old bytes, and
/// the window may already have opened the new file before this notice arrives.
pub(crate) fn replaced(path: &Path, before: &str, cx: &mut App) {
    for owner in session::documents(cx) {
        let doc = owner.read(cx);
        if doc.saving || doc.published_path().is_none() || doc.earlier_version {
            continue;
        }
        let matches = match &doc.grant {
            Some(grant) => grant.real == path && grant.fact() == before,
            None => {
                doc.destination == path && crate::store::witness::same(doc.version(), Some(before))
            }
        };
        if matches {
            owner.update(cx, |doc, cx| {
                doc.earlier_version = true;
                cx.notify();
            });
        }
    }
}

/// A disk view skips recovered edits but can still join another clean view
/// of the same file, even when the edited copy registered first.
pub fn find(grant: &Grant, from_disk: bool, cx: &App) -> Option<Entity<SharedDocument>> {
    find_checked(grant, from_disk, None, cx)
}

pub(crate) fn find_checked(
    grant: &Grant,
    from_disk: bool,
    digests: Option<&session::Digests>,
    cx: &App,
) -> Option<Entity<SharedDocument>> {
    session::documents(cx).find(|document| {
        let document = document.read(cx);
        (!from_disk || !document.dirty()) && document.matches_opening(grant, digests)
    })
}

/// Removes what the store keeps of a closed document. A Save that is not settled asks the drive of its file,
/// which a worker does: when the app ends first, the next start settles it.
fn close_edits(edits: &PilotEdit, discarded: bool, cx: &mut App) {
    let (kept, unsettled) = match edits.close(discarded) {
        Ok(closed) => closed,
        Err(error) => {
            stderr_line!(
                "evb-viewer-next: cannot remove a closed document's recovery data: {error}"
            );
            return;
        }
    };
    session::remember_kept_originals(kept, cx);
    let Some(unsettled) = unsettled else {
        return;
    };
    let work = files::run(unsettled.file(), cx.background_executor(), move || {
        unsettled.settle()
    });
    cx.spawn(async move |cx| match work.await {
        Ok(kept) => cx.update(|cx| session::remember_kept_originals(kept, cx)),
        Err(error) => stderr_line!(
            "evb-viewer-next: the next start settles a closed document's last Save: {error}"
        ),
    })
    .detach();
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
        document.notes = notes;
        document.drafts.stored = document
            .edits
            .as_ref()
            .map(|edits| document.drafting(edits));
        document
    });
    session::register(&entity, cx);
    entity
}
