//! The one owner of the session across windows: the open documents, the checkpoint writer, recent
//! files, the start-up claim and restore, activation routing, and quit.
//!
//! `on_session_inspected` runs once the start-up claim has decided what the session holds. The clean
//! quit needs no hook of its own: `quit` closes every window only after its unsaved work is settled,
//! and the last window's close quits through the shutdown owner (`application::shutdown`), which
//! ends with GPUI's `on_app_quit` handlers. A system shutdown skips the prompts: `preserve` makes
//! the drafts and checkpoints durable and the windows come back on the next start.
mod history;
pub(crate) mod memory;
#[cfg(test)]
pub(crate) mod tests;
pub use history::{
    RecentLoad, clear_recent, has_gone_recent, open_recent, open_recent_in_new_tab, opened_file,
    opening_page, reading_view, reading_views, recent_entries, recent_files, recent_load,
    remember_view, remove_gone_recent, remove_recent, restore_removed_recent, retry_recent,
};
pub(crate) use memory::{
    maybe_release_on_low_available, release_memory_manual, start_memory_pressure_watcher,
};

use super::{
    about, attention,
    checkpoint::{self, Checkpoints, Claim, Stored, TabState},
    close::{self, Changes, Confirmations, Decision, Scope},
    document::{self, SharedDocument},
    recent::{ReadingView, Recent},
    window::{self, Seed, WorkspaceHandle, WorkspaceWindow},
};
use crate::store::installed::next::{Exports, Notice as NextNotice};
use crate::{
    application::{PictureSelection, grant::Grant},
    assistant::providers::store::UnreadSecrets,
    engine::Error,
    jobs::{Stop, files},
    pilot_edit::{
        PilotEdit, Unrecovered,
        combine_progress::{self, Progress, Ran},
        recovery, store_error,
    },
    scan::completed::{Brought, Waiting},
    shell::catalog::NoticeText,
    store::{
        Store, directory::DocumentDirectory, installed::left_out, kept_notices::KeptOriginal, reach,
    },
    ui,
    viewport::{Opened, Options, Viewer, opening_state},
};
use futures::{FutureExt as _, Stream, StreamExt as _, channel::oneshot, future};
use gpui::{
    AnyWindowHandle, App, AsyncApp, Context, Entity, Global, WeakEntity, Window, WindowHandle,
    WindowId,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Inspected = Box<dyn FnOnce(&mut App)>;

enum Job {
    Write {
        window: String,
        stored: Box<Stored>,
        written: Option<oneshot::Sender<bool>>,
        tag: Option<&'static str>,
    },
    Remove {
        window: String,
        /// The window its last tab went to.
        transfer: Option<(String, &'static str)>,
        done: oneshot::Sender<()>,
    },
    /// True when all open windows are written and no removal is outstanding.
    Barrier(oneshot::Sender<bool>),
}

#[derive(Clone)]
enum Retirement {
    Queued,
    Retry(Option<String>),
}

/// The checkpoint files and what is known of them, shared by the writing thread and the window that closes.
#[derive(Clone)]
struct Ledger {
    checkpoints: Checkpoints,
    /// Windows that closed. None of them is written again: a removal and a write exclude each other.
    closed: Arc<Mutex<HashSet<String>>>,
    /// Windows whose last write failed, so what they hold is not on disk yet.
    failed: Arc<Mutex<HashMap<String, Error>>>,
    /// Only failed removals may be retried ahead of the next job.
    left: Arc<Mutex<BTreeMap<String, Retirement>>>,
}

impl Ledger {
    fn new(checkpoints: Checkpoints) -> Self {
        Self {
            checkpoints,
            closed: Default::default(),
            failed: Default::default(),
            left: Default::default(),
        }
    }

    /// Deletes the file of a window that closed. `heir` is the window its last tab went to.
    /// True once it is gone.
    fn remove(&self, window: &str, heir: Option<&String>) -> bool {
        let mut closed = self.closed.lock().unwrap_or_else(|e| e.into_inner());
        closed.insert(window.to_owned());
        self.failed.lock().unwrap().remove(window);
        let removed = match heir {
            Some(heir) => self
                .checkpoints
                .hand_over(window, std::slice::from_ref(heir)),
            None => self.checkpoints.remove(window),
        };
        let mut left = self.left.lock().unwrap();
        match &removed {
            Ok(()) => {
                left.remove(window);
            }
            // Said once. A tab that moved away belongs to the window that took it.
            Err(error) => {
                let old = left.insert(window.to_owned(), Retirement::Retry(heir.cloned()));
                if !matches!(old, Some(Retirement::Retry(_))) {
                    stderr_line!(
                        "evb-viewer-next: cannot remove a workspace checkpoint yet: {error}"
                    );
                }
            }
        }
        removed.is_ok()
    }

    fn remove_left(&self) {
        let left = self.left.lock().unwrap().clone();
        for (window, state) in left {
            if let Retirement::Retry(heir) = state {
                self.remove(&window, heir.as_ref());
            }
        }
    }

    fn perform(&self, job: Job) {
        self.remove_left();
        let tag = match job {
            Job::Write {
                window,
                stored,
                written,
                tag,
            } => {
                let closed = self.closed.lock().unwrap();
                if closed.contains(&window) {
                    return;
                }
                let result = self.checkpoints.write(&window, &stored);
                if let Err(error) = &result {
                    stderr_line!("evb-viewer-next: cannot write a workspace checkpoint: {error}");
                }
                let is_written = result.is_ok();
                let mut failed = self.failed.lock().unwrap();
                match result {
                    Ok(()) => failed.remove(&window),
                    Err(error) => failed.insert(window, store_error(error.into())),
                };
                if let Some(written) = written {
                    let _ = written.send(is_written);
                }
                tag.filter(|_| is_written)
            }
            Job::Barrier(done) => {
                let clean =
                    self.failed.lock().unwrap().is_empty() && self.left.lock().unwrap().is_empty();
                let _ = done.send(clean);
                None
            }
            Job::Remove {
                window,
                transfer,
                done,
            } => {
                let removed = self.remove(&window, transfer.as_ref().map(|t| &t.0));
                let _ = done.send(());
                transfer.filter(|_| removed).map(|(_, tag)| tag)
            }
        };
        // Crash drills (BGK only): end the process the moment this write is durable.
        if let Some(tag) = tag {
            #[cfg(test)]
            let _ = crate::store::drill::point(&format!("workspace:{tag}"));
            crate::store::drill::crash_at(&format!("workspace:{tag}"));
        }
    }
}

/// Checkpoint files are written in order on one thread.
struct Writer {
    sender: mpsc::Sender<Job>,
    ledger: Ledger,
}

impl Writer {
    fn start(checkpoints: Checkpoints) -> Self {
        let (sender, receiver) = mpsc::channel::<Job>();
        let ledger = Ledger::new(checkpoints);
        let worker = ledger.clone();
        let _ = thread::Builder::new()
            .name("evb-checkpoints".into())
            .spawn(move || {
                for job in receiver {
                    worker.perform(job);
                }
            });
        Self { sender, ledger }
    }
}

/// Only a complete claim can certify an update. Window creation and
/// document opening finish separately, and either can fail.
struct Inspection {
    documents: usize,
    pending: BTreeSet<String>,
    windows_ready: bool,
    /// A tab did not come back, so this start proves nothing about the session.
    failed: bool,
}

/// One clock and file per diagnostic stream. Opening a second view must not truncate
/// the first view's events. Only the GPUI thread writes to these files.
pub(crate) struct Trace {
    file: File,
    started: Instant,
}

impl Trace {
    pub(crate) fn open(path: &Path) -> Option<Rc<Self>> {
        let file = File::create(path).ok()?;
        Some(Rc::new(Self {
            file,
            started: Instant::now(),
        }))
    }

    pub(crate) fn record(&self, mut line: Value) {
        line["t"] = json!((self.started.elapsed().as_secs_f64() * 1e5).round() / 100.0);
        let _ = writeln!(&self.file, "{line}");
    }
}

const CLOSED_TABS_LIMIT: usize = 20;

/// One closed document tab kept in LIFO order for Reopen Closed Tab (`Ctrl/Cmd+Shift+T`).
#[derive(Clone)]
pub struct ClosedTab {
    pub path: PathBuf,
    pub title: String,
    pub view: crate::viewport::ViewState,
}

type RestartResult = Result<(), &'static str>;
type RestartReady = Box<dyn FnOnce(RestartResult, &mut App)>;

/// Maximum time update-restart waits for post-save tab reopens to settle before
/// staying open and asking the user to retry.
pub(crate) const UPDATE_RESTART_REOPEN_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(10);

/// Snapshot of each document's edits and review drafts and each tab's note draft taken
/// when update-restart starts waiting for a post-save reopen. Any difference when
/// reopen finishes means new work appeared during the wait, so the app stays open.
#[derive(Clone, Debug, PartialEq)]
struct WorkSnapshot {
    documents: BTreeMap<u64, (bool, u64, u64, Option<u64>)>,
    tabs: BTreeMap<String, Vec<crate::pilot_edit::NoteDraft>>,
}

impl WorkSnapshot {
    fn capture(cx: &App) -> Self {
        let mut documents_map = BTreeMap::new();
        let mut record = |doc: &SharedDocument| {
            let edit_gen = doc.edits.as_ref().map_or(0, PilotEdit::generation);
            documents_map.insert(
                doc.key,
                (doc.dirty(), edit_gen, doc.generation, doc.review.pending()),
            );
        };
        for doc in documents(cx) {
            record(doc.read(cx));
        }
        let mut tabs = BTreeMap::new();
        for handle in workspaces(cx) {
            if let Ok(workspace) = handle.read(cx) {
                workspace.work_snapshot(cx, &mut record, &mut tabs);
            }
        }
        Self {
            documents: documents_map,
            tabs,
        }
    }
}

struct ReopenWait {
    id: u64,
    snapshot: WorkSnapshot,
    _timeout: gpui::Task<()>,
}

struct Restarting {
    attempt: Rc<()>,
    answers: Confirmations,
    /// Called once every window is ready and checkpoints have flushed (`true`),
    /// or when a busy state or preservation write failure holds the restart (`false`).
    on_ready: Option<RestartReady>,
    /// Bounded wait after a successful Save in `Scope::UpdateRestart` while the
    /// saved document's views reopen the written bytes.
    reopen_wait: Option<ReopenWait>,
}

struct Quitting {
    attempt: u64,
    answers: Confirmations,
    allow_unpreserved: bool,
    preserving: bool,
    /// The documents and windows are on disk; what holds the quit is a refusal
    /// (`Settings::refusal_unsaved`).
    work_written: bool,
    /// No window is left to ask in, and it waits for the pages still being extracted. A window that
    /// opens calls it off.
    windowless: bool,
    /// The windows closed; only the background jobs still end.
    ended: bool,
}

struct Extraction {
    job: close::Job,
    /// The name of the document the pages come from.
    from: String,
    stop: crate::jobs::Stop,
}

/// How long a quit without windows lets the extractions run, and then how long it waits for the
/// stopped ones to end.
const EXTRACTION_GRACE: Duration = Duration::from_secs(10);
const EXTRACTION_STOP: Duration = Duration::from_secs(5);

pub(crate) mod finished;

pub struct Session {
    finished: finished::Results,
    writer: Option<Writer>,
    pub store: Option<Store>,
    profile: Option<PathBuf>,
    documents: Vec<WeakEntity<SharedDocument>>,
    pub readers: crate::viewport::Readers,
    next_key: u64,
    next_reopen_wait_id: u64,
    next_quit_attempt: u64,
    recent: history::History,
    inspected: bool,
    inspection: Option<Inspection>,
    /// The claim is complete and its windows are open. Unlike `inspected` this does not ask
    /// whether every file could be opened.
    settled: bool,
    waiting: Vec<Inspected>,
    log: Option<Rc<Trace>>,
    pub(crate) viewer_log: Option<Rc<Trace>>,
    quitting: Option<Quitting>,
    restarting: Option<Restarting>,
    /// Windows still asking which changes to keep before they close, with the answers so far.
    closing: std::collections::HashMap<WindowId, Confirmations>,
    /// Pages being written to a file of their own. They go on after their tab closes, and only the
    /// end of the app stops them.
    extracting: Vec<Extraction>,
    /// The session is kept for an orderly end, so a file still opening then does not stop the app.
    orderly_end: bool,
    closed_tabs: Vec<ClosedTab>,
    /// The windows in the order the reader used them, the last one most recently: activations
    /// open there, and the next start brings them back in this order.
    front: Vec<AnyWindowHandle>,
    /// Of the newest window checkpoint. No two are equal: a start opens the oldest first.
    captured_at: i64,
    /// Standalone About window on Windows and Linux (at most one at a time).
    about_window: Option<WindowHandle<about::AboutWindow>>,
    #[cfg(any(test, not(target_os = "macos")))]
    about_opening: bool,
    #[cfg(test)]
    pub(crate) test_log: Option<(PathBuf, u32)>,
    #[cfg(test)]
    pause_before_notices: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
    /// The tab whose Combine list takes a selection from Explorer, and when its last picture came.
    /// A tab keeps its id in another window.
    combining: Option<(String, Instant)>,
    /// Files for the Combine list of a tab that is moving, until one window owns the tab.
    held: Vec<(String, CombineInput)>,
    /// One-time Stable-to-Next profile import state from startup.
    stable_import: Option<crate::stable_import::SyncOutcome>,
    /// Monotonic identity for each Scan Cleanup preferences write and detached failure notice.
    next_scan_write_serial: u64,
    /// Documents whose own Scan Cleanup choices are being stored, by the write's serial. A closed
    /// document's write outlives it.
    scan_writes: Vec<ScanWriteEntry>,
    /// Final detached Scan Cleanup write failures held until a window can show the notice once,
    /// and retained for preservation until acknowledged by write id or superseded by a later write.
    pending_scan_failures: Vec<PendingScanFailure>,
    /// Lasting notices queued while no workspace window is in front, drained onto the next window.
    pending_lasting_notices: Vec<String>,
    /// The kept versions being written down, and whether that worked. A quit waits for them.
    kept_notes: Vec<(KeptOriginal, future::Shared<oneshot::Receiver<bool>>)>,
    next_import: Option<NextNotice>,
    /// A window can go away without the reader dismissing its notices.
    next_notices: HashMap<&'static str, (NextNotice, Option<WindowId>)>,
    next_folders_read: Option<oneshot::Sender<()>>,
    /// Locations of Next journals after its profile moved.
    next_exports: Exports,
    /// Newest key, mouse press, scroll or pinch in any window (never pointer moves).
    last_input: Option<Instant>,
    memory: memory::MemoryReleaser,
    pub options: Options,
    pub size: Option<(f32, f32)>,
}

struct ScanWriteEntry {
    serial: u64,
    path: PathBuf,
    owner: Option<u64>,
    done: ScanWrite,
}

struct PendingScanFailure {
    id: u64,
    path: PathBuf,
    title: String,
    detail: String,
    /// Set once a window has shown this failure so later windows do not repeat it.
    shown_in: Option<WindowId>,
}

type ScanWrite = futures::future::Shared<oneshot::Receiver<bool>>;

/// The longest a quit waits for Scan Cleanup choices whose file is still being hashed. Inside the
/// system's own clock for ending a session.
pub(super) const SCAN_WRITES_WAIT: Duration = Duration::from_secs(3);

impl Global for Session {}

/// Installs the session. `profile` is `None` for diagnostic runs: nothing is checkpointed or recorded.
pub fn install(
    profile: Option<PathBuf>,
    store: Option<Store>,
    recent: Recent,
    options: Options,
    size: impl Into<Option<(f32, f32)>>,
    cx: &mut App,
) {
    let size = size.into().or_else(|| {
        profile
            .is_none()
            .then_some(crate::shell::placement::DEFAULT_SIZE)
    });
    let writer = store
        .as_ref()
        .filter(|_| profile.is_some())
        .map(|store| Writer::start(Checkpoints::new(store.clone())));
    let workspace_path = (!crate::version::is_packaged())
        .then(|| std::env::var_os("EVB_NEXT_WORKSPACE_LOG"))
        .flatten()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let log = workspace_path.as_deref().and_then(Trace::open);
    let viewer_log = match &options.log {
        Some(path) if workspace_path.as_ref() != Some(path) => Trace::open(path),
        _ => log.clone(),
    };
    #[cfg(not(target_os = "macos"))]
    let install_about_close_hook = !cx.has_global::<Session>();
    let recent = history::History::start(recent, cx);
    cx.set_global(Session {
        finished: Default::default(),
        writer,
        store,
        recent,
        profile,
        documents: Vec::new(),
        readers: Default::default(),
        next_key: 0,
        next_reopen_wait_id: 0,
        next_quit_attempt: 0,
        inspected: false,
        inspection: None,
        settled: false,
        waiting: Vec::new(),
        log,
        viewer_log,
        quitting: None,
        closing: Default::default(),
        restarting: None,
        extracting: Vec::new(),
        orderly_end: false,
        closed_tabs: Vec::new(),
        front: Vec::new(),
        captured_at: 0,
        about_window: None,
        #[cfg(any(test, not(target_os = "macos")))]
        about_opening: false,
        #[cfg(test)]
        test_log: None,
        #[cfg(test)]
        pause_before_notices: None,
        combining: None,
        held: Vec::new(),
        stable_import: None,
        next_scan_write_serial: 0,
        scan_writes: Vec::new(),
        kept_notes: Vec::new(),
        pending_scan_failures: Vec::new(),
        pending_lasting_notices: Vec::new(),
        next_import: None,
        next_notices: HashMap::new(),
        next_folders_read: None,
        next_exports: Default::default(),
        last_input: None,
        memory: Default::default(),
        options,
        size,
    });
    cx.on_window_closed(|cx, closed| {
        let session = cx.global_mut::<Session>();
        session.front.retain(|used| used.window_id() != closed);
        session
            .pending_scan_failures
            .retain(|failure| failure.shown_in != Some(closed));
        let mut retry = false;
        for (_, owner) in session.next_notices.values_mut() {
            if *owner == Some(closed) {
                *owner = None;
                retry = true;
            }
        }
        if retry {
            cx.defer(show_pending_next);
        }
    })
    .detach();
    #[cfg(not(target_os = "macos"))]
    if install_about_close_hook {
        cx.on_window_closed(|cx, _| {
            if workspaces(cx).is_empty() && !quit_ended(cx) {
                cx.defer(|cx| {
                    if workspaces(cx).is_empty() && !quit_ended(cx) {
                        close_about_window(cx);
                    }
                });
            }
        })
        .detach();
    }
    super::actions::install(cx);
}

/// Records a closed document tab for `ReopenClosedTab` (`Ctrl/Cmd+Shift+T`).
pub fn push_closed_tab(entry: ClosedTab, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    let stack = &mut cx.global_mut::<Session>().closed_tabs;
    stack.push(entry);
    if stack.len() > CLOSED_TABS_LIMIT {
        let excess = stack.len() - CLOSED_TABS_LIMIT;
        stack.drain(..excess);
    }
}

/// Keeps an unreachable closed tab behind older ones so the next reopen reaches them.
pub fn defer_closed_tab(entry: ClosedTab, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    let stack = &mut cx.global_mut::<Session>().closed_tabs;
    if stack.len() < CLOSED_TABS_LIMIT {
        stack.insert(0, entry);
    }
}

/// Pops the most recently closed document tab (LIFO).
pub fn pop_closed_tab(cx: &mut App) -> Option<ClosedTab> {
    if !cx.has_global::<Session>() {
        return None;
    }
    cx.global_mut::<Session>().closed_tabs.pop()
}

/// Whether at least one closed document tab is available to reopen.
pub fn has_closed_tabs(cx: &App) -> bool {
    cx.try_global::<Session>()
        .is_some_and(|session| !session.closed_tabs.is_empty())
}

/// Records the synchronous Stable-to-Next profile import outcome for startup notice delivery.
pub fn set_stable_import(outcome: crate::stable_import::SyncOutcome, cx: &mut App) {
    cx.global_mut::<Session>().stable_import = Some(outcome);
}

pub fn set_next_import(
    notice: crate::store::installed::next::Notice,
    cx: &mut App,
) -> Option<oneshot::Receiver<()>> {
    let session = cx.global_mut::<Session>();
    let wait = if let crate::store::installed::next::Notice::Moved(left) = &notice {
        // A clean move has only the completion note, after a usable start.
        if left.is_empty() {
            return None;
        }
        let (read, wait) = oneshot::channel();
        session.next_folders_read = Some(read);
        Some(wait)
    } else {
        None
    };
    session.next_import = Some(notice);
    wait
}

/// Only an explicit dismissal or a successful reveal counts. Closing the window does neither.
pub(super) fn dismiss_next(id: &str, cx: &mut App) {
    let Some((NextNotice::Moved(folders), _)) = cx.global_mut::<Session>().next_notices.remove(id)
    else {
        return;
    };
    let Some(read) = cx.global_mut::<Session>().next_folders_read.take() else {
        return;
    };
    let profile = profile(cx);
    cx.background_executor()
        .spawn(async move {
            if let Some(profile) = profile {
                crate::store::installed::next::acknowledge(&profile, &folders);
            }
            let _ = read.send(());
        })
        .detach();
}

pub fn set_next_exports(exports: Exports, cx: &mut App) {
    cx.global_mut::<Session>().next_exports = exports;
}

/// Calls `callback` once the start-up claim has inspected the session; at once when it already has.
pub fn on_session_inspected(callback: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    let session = cx.global_mut::<Session>();
    if session.inspected {
        cx.defer(callback);
    } else {
        session.waiting.push(Box::new(callback));
    }
}

pub fn restored_tab(tab: &str, ok: bool, cx: &mut App) {
    let session = cx.global_mut::<Session>();
    if let Some(inspection) = &mut session.inspection {
        inspection.pending.remove(tab);
        inspection.failed |= !ok;
    }
    finish_inspection(cx);
}

pub(super) fn needs_activation_inspection(cx: &App) -> bool {
    cx.global::<Session>()
        .store
        .as_ref()
        .is_some_and(Store::needs_activation_inspection)
}

fn finish_inspection(cx: &mut App) {
    let session = cx.global_mut::<Session>();
    if session
        .inspection
        .as_ref()
        .is_some_and(|inspection| inspection.windows_ready && inspection.pending.is_empty())
    {
        let inspection = session.inspection.take().unwrap();
        if !inspection.failed {
            inspected(inspection.documents, cx);
        }
    }
}

fn inspected(documents: usize, cx: &mut App) {
    let write = cx
        .global::<Session>()
        .store
        .as_ref()
        .and_then(|store| store.activation_write(documents));
    if let Some(write) = write {
        let task = cx.background_executor().spawn(async move { write() });
        cx.spawn(async move |cx| match task.await {
            Ok(()) => cx.update(|cx| publish_inspection(documents, cx)),
            Err(error) => {
                stderr_line!("evb-viewer-next: cannot confirm profile activation: {error}")
            }
        })
        .detach();
    } else {
        publish_inspection(documents, cx);
    }
}

fn publish_inspection(documents: usize, cx: &mut App) {
    let session = cx.global_mut::<Session>();
    session.inspected = true;
    let waiting = std::mem::take(&mut session.waiting);
    log(
        json!({"event": "session-inspected", "documents": documents}),
        cx,
    );
    for callback in waiting {
        callback(cx);
    }
}

pub fn log(line: Value, cx: &App) {
    if let Some(log) = &cx.global::<Session>().log {
        log.record(line);
    }
}

/// Says where a diagnostic run keeps its document store and page previews.
pub(crate) fn log_folders(cx: &App) {
    let session = cx.global::<Session>();
    let store = (session.store.as_ref()).map(|store| store.root().to_string_lossy());
    let previews = crate::preview_cache::cache_root(None);
    let previews = previews.as_ref().map(|root| root.to_string_lossy()).ok();
    stderr_line!("evb-viewer-next: diagnostic run, store {store:?}, previews {previews:?}");
    if let Some(log) = &session.viewer_log {
        log.record(json!({"event": "diagnostic-folders", "store": store, "previews": previews}));
    }
}

/// The profile this session claimed; none for a diagnostic run.
pub fn profile(cx: &App) -> Option<PathBuf> {
    cx.try_global::<Session>()?.profile.clone()
}

/// Where the app keeps the whiteboards it creates.
pub fn whiteboard_root(cx: &App) -> PathBuf {
    profile(cx).unwrap_or_else(std::env::temp_dir)
}

pub fn logging(cx: &App) -> bool {
    cx.global::<Session>().log.is_some()
}

pub fn next_key(cx: &mut App) -> u64 {
    let session = cx.global_mut::<Session>();
    session.next_key += 1;
    session.next_key
}

pub fn persists(cx: &App) -> bool {
    cx.global::<Session>().writer.is_some()
}

pub fn register(document: &Entity<SharedDocument>, cx: &mut App) {
    let weak = document.downgrade();
    cx.global_mut::<Session>().documents.push(weak);
}

pub fn forget(id: gpui::EntityId, cx: &mut App) {
    // The last view is detaching inside an update of this document. Match
    // its handle without borrowing the already leased document again.
    cx.global_mut::<Session>()
        .documents
        .retain(|weak| weak.entity_id() != id && weak.is_upgradable());
}

pub fn documents(cx: &App) -> impl Iterator<Item = Entity<SharedDocument>> + use<> {
    cx.global::<Session>()
        .documents
        .iter()
        .filter_map(WeakEntity::upgrade)
        .collect::<Vec<_>>()
        .into_iter()
}

/// Queues `stored` as `window`'s checkpoint. `tag` names a crash drill point.
pub fn checkpoint(
    window: &str,
    stored: Stored,
    tag: Option<&'static str>,
    written: Option<oneshot::Sender<bool>>,
    cx: &App,
) {
    if let Some(writer) = &cx.global::<Session>().writer {
        let _ = writer.sender.send(Job::Write {
            window: window.to_owned(),
            stored: Box::new(stored),
            written,
            tag,
        });
    }
}

/// The window's last write failed: the same checkpoint has to be written again.
pub fn checkpoint_failed(window: &str, cx: &App) -> bool {
    let writer = &cx.global::<Session>().writer;
    writer
        .as_ref()
        .is_some_and(|writer| writer.ledger.failed.lock().unwrap().contains_key(window))
}

/// Why the last edits or a window's record are not on disk, where the reader can be told.
fn unprotected_reason(cx: &App) -> Option<Error> {
    let session = cx.global::<Session>();
    let records = session.writer.as_ref().and_then(|writer| {
        let failed = writer.ledger.failed.lock().unwrap();
        failed
            .values()
            .find(|error| error.user_reason.is_some())
            .cloned()
    });
    records.or_else(|| {
        documents(cx).find_map(|document| {
            let error = document.read(cx).recovery_failure()?;
            error.user_reason.is_some().then(|| error.clone())
        })
    })
}

/// A lost receipt means the writer stopped before or after accepting the job.
fn retire(window: &str, transfer: Option<(String, &'static str)>, cx: &App) {
    let Some(writer) = &cx.global::<Session>().writer else {
        return;
    };
    let ledger = writer.ledger.clone();
    if transfer.is_none() && (quit_ended(cx) || ends_app(Scope::Window, cx)) {
        ledger.remove_left();
        ledger.remove(window, None);
        return;
    }
    let window = window.to_owned();
    ledger
        .left
        .lock()
        .unwrap()
        .insert(window.clone(), Retirement::Queued);
    let (done, receipt) = oneshot::channel();
    let _ = writer.sender.send(Job::Remove {
        window: window.clone(),
        transfer: transfer.clone(),
        done,
    });
    cx.background_executor()
        .spawn(async move {
            if receipt.await.is_err() {
                ledger.remove(&window, transfer.as_ref().map(|t| &t.0));
            }
        })
        .detach();
}

pub fn retire_checkpoint(window: &str, cx: &App) {
    retire(window, None, cx);
}

pub fn retire_checkpoint_tagged(window: &str, heir: String, tag: &'static str, cx: &App) {
    retire(window, Some((heir, tag)), cx);
}

/// Resolves once every checkpoint queued so far is on disk: false when one of them failed.
pub fn checkpoints_written(cx: &App) -> oneshot::Receiver<bool> {
    let (done, receiver) = oneshot::channel();
    match &cx.global::<Session>().writer {
        Some(writer) => {
            if let Err(mpsc::SendError(Job::Barrier(done))) = writer.sender.send(Job::Barrier(done))
            {
                let _ = done.send(false);
            }
        }
        None => {
            let _ = done.send(true);
        }
    }
    receiver
}

/// Writes each window's pending checkpoint now, instead of after its delay.
pub fn write_checkpoints(cx: &mut App) {
    for handle in by_last_use(cx) {
        let _ = handle.update(cx, |workspace, _, cx| workspace.write_checkpoint_now(cx));
    }
}

/// The workspace windows, the one used last at the end.
pub(super) fn by_last_use(cx: &App) -> Vec<WorkspaceHandle> {
    let used = &cx.global::<Session>().front;
    let mut windows = workspaces(cx);
    windows.sort_by_key(|w| used.iter().position(|u| u.window_id() == w.window_id()));
    windows
}

pub(super) fn capture_time(cx: &mut App) -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let session = cx.global_mut::<Session>();
    session.captured_at = now.max(session.captured_at + 1);
    session.captured_at
}

/// Allocates a monotonic identity for a Scan Cleanup preferences write or detached failure notice.
pub(super) fn next_scan_write_id(cx: &mut App) -> u64 {
    let session = cx.global_mut::<Session>();
    session.next_scan_write_serial += 1;
    session.next_scan_write_serial
}

/// A write of one document's Scan Cleanup choices started; `done` carries whether the write stored
/// its choices when it ends.
pub(super) fn scan_write_started(
    path: PathBuf,
    owner: Option<u64>,
    done: oneshot::Receiver<bool>,
    cx: &mut App,
) -> u64 {
    let serial = next_scan_write_id(cx);
    cx.global_mut::<Session>().scan_writes.push(ScanWriteEntry {
        serial,
        path,
        owner,
        done: done.shared(),
    });
    serial
}

pub(super) fn scan_write_ended(serial: u64, cx: &mut App) {
    let writes = &mut cx.global_mut::<Session>().scan_writes;
    writes.retain(|entry| entry.serial != serial);
}

/// Resolves once the writes under way for the file at `path`, or for every file, have ended.
pub(super) fn scan_writes(
    path: Option<&Path>,
    cx: &App,
) -> Option<impl Future<Output = ()> + Send + 'static + use<>> {
    let writes = cx
        .try_global::<Session>()?
        .scan_writes
        .iter()
        .filter(|entry| path.is_none_or(|path| path == entry.path))
        .map(|entry| entry.done.clone())
        .collect::<Vec<_>>();
    (!writes.is_empty()).then(|| future::join_all(writes).map(drop))
}

/// Records a final detached Scan Cleanup write failure for write `id`: shows it immediately if a
/// workspace window is open, or holds it in the session until a window opens, and retains it for
/// preservation until acknowledged by write `id` or superseded by a later write for `path`.
pub(super) fn record_scan_write_failure(
    id: u64,
    path: PathBuf,
    title: String,
    detail: String,
    cx: &mut App,
) {
    if !cx.has_global::<Session>() {
        return;
    }
    let failures = &mut cx.global_mut::<Session>().pending_scan_failures;
    if failures
        .iter()
        .any(|existing| existing.path == path && existing.id >= id)
    {
        return;
    }
    failures.retain(|existing| existing.path != path);
    failures.push(PendingScanFailure {
        id,
        path,
        title,
        detail,
        shown_in: None,
    });
    show_pending_scan_failures(cx);
}

/// Acknowledges the retained Scan Cleanup write failure for one specific write `id` when its
/// notice is dismissed or expires. Never clears a newer failure for the same path.
pub(super) fn acknowledge_scan_write_failure(id: u64, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    cx.global_mut::<Session>()
        .pending_scan_failures
        .retain(|existing| existing.id != id);
}

/// Clears a retained Scan Cleanup write failure for `path` once a write up to `up_to_id` stores
/// choices successfully.
pub(super) fn clear_scan_write_failure(path: &Path, up_to_id: u64, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    cx.global_mut::<Session>()
        .pending_scan_failures
        .retain(|existing| !(existing.path == path && existing.id <= up_to_id));
}

fn show_pending_scan_failures(cx: &mut App) {
    let Some(handle) = front(cx) else { return };
    let window_id = handle.window_id();
    let pending = cx
        .global::<Session>()
        .pending_scan_failures
        .iter()
        .filter(|failure| failure.shown_in.is_none())
        .map(|failure| (failure.id, failure.title.clone(), failure.detail.clone()))
        .collect::<Vec<_>>();
    if pending.is_empty() {
        return;
    }
    let shown = handle
        .update(cx, |workspace, _, cx| {
            for (id, title, detail) in &pending {
                workspace.add_scan_failure_notice(*id, title.clone(), detail.clone(), cx);
            }
        })
        .is_ok();
    if shown {
        let failures = &mut cx.global_mut::<Session>().pending_scan_failures;
        for (id, _, _) in pending {
            if let Some(failure) = failures
                .iter_mut()
                .find(|failure| failure.id == id && failure.shown_in.is_none())
            {
                failure.shown_in = Some(window_id);
            }
        }
    }
}

/// Resolves once the writes under way for `path`, or for every file, have ended, reporting whether
/// the final write for each owner stored its choices and no unacknowledged detached failure remains.
pub(super) fn scan_writes_result(
    path: Option<&Path>,
    cx: &App,
) -> Option<impl Future<Output = bool> + Send + 'static + use<>> {
    let session = cx.try_global::<Session>()?;
    let entries = session
        .scan_writes
        .iter()
        .filter(|entry| path.is_none_or(|path| path == entry.path))
        .map(|entry| {
            (
                entry.serial,
                entry.path.clone(),
                entry.owner,
                entry.done.clone(),
            )
        })
        .collect::<Vec<_>>();
    let unacknowledged_failure = session.pending_scan_failures.iter().any(|failure| {
        path.is_none_or(|path| path == failure.path)
            && !entries.iter().any(|(serial, entry_path, _, _)| {
                *entry_path == failure.path && *serial > failure.id
            })
    });
    if entries.is_empty() && !unacknowledged_failure {
        return None;
    }
    let latest = entries
        .iter()
        .enumerate()
        .filter_map(|(index, (_, _, owner, _))| owner.map(|owner| (owner, index)))
        .collect::<HashMap<_, _>>();
    let tracked = entries
        .into_iter()
        .enumerate()
        .map(|(index, (_, _, owner, done))| {
            let counts = owner.is_none_or(|owner| latest.get(&owner) == Some(&index));
            (counts, done)
        })
        .collect::<Vec<_>>();
    Some(async move {
        let mut ok = !unacknowledged_failure;
        for (counts, done) in tracked {
            let written = done.await.unwrap_or(false);
            if counts {
                ok &= written;
            }
        }
        ok
    })
}

/// Makes the session durable for a shutdown (W42, PR-S03, W26): typed values, every document's drafts and
/// pending scan preferences, pending settings writes, then each window's checkpoint naming their
/// directories. True once the documents, windows, and scan cleanup writes are on disk. Settings are
/// waited for, but a settings file that cannot be read or written has its own message and holds neither
/// a quit nor an update, unless a refusal is lost with it (`Settings::refusal_unsaved`). Scan Cleanup
/// writes are bounded by `SCAN_WRITES_WAIT`; a refusal or timeout counts as not preserved so an
/// ordinary quit offers Quit Anyway while a system shutdown still ends within its bound.
pub fn preserve(cx: &mut App) -> gpui::Task<bool> {
    cx.global_mut::<Session>().orderly_end = true;
    // No close asked the fields.
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.keep_typed_values(window, cx);
        });
    }
    let preserved = preserve_each(SharedDocument::flush_drafts, cx);
    cx.spawn(async move |_| {
        let preserved = preserved.await;
        preserved.workspace && preserved.unwritten.is_empty()
    })
}

/// What reached the disk: the documents' drafts are told apart, because a reader can still save or
/// discard one of them.
struct Preserved {
    /// The scan preferences and every window's checkpoint.
    workspace: bool,
    /// The documents whose drafts were not written, or for a restart not read back.
    unwritten: Vec<Entity<SharedDocument>>,
}

fn preserve_each(
    write: fn(
        &mut SharedDocument,
        &mut Context<SharedDocument>,
    ) -> futures::channel::oneshot::Receiver<bool>,
    cx: &mut App,
) -> gpui::Task<Preserved> {
    let drafts = documents(cx)
        .map(|document| {
            let written = document.update(cx, write);
            (document, written)
        })
        .collect::<Vec<_>>();
    let scan_prefs = documents(cx)
        .map(|document| document.update(cx, |document, cx| document.flush_scan_preferences(cx)))
        .collect::<Vec<_>>();
    let scan_writes = scan_writes_result(None, cx);
    let scan_bound = (!scan_prefs.is_empty() || scan_writes.is_some())
        .then(|| cx.background_executor().timer(SCAN_WRITES_WAIT));
    let kept_notes = kept_notes_written(cx);
    // A native resize may precede its bounds notification. Sample before draining settings.
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.record_placement(window, cx);
            workspace.forget_written();
            #[cfg(target_os = "macos")]
            if restarting_for_update(cx) {
                workspace.below = gpui_platform_macos::window_above(window);
            }
        });
    }
    let settings = crate::shell::settings::Settings::drain(cx);
    cx.spawn(async move |cx| {
        let mut unwritten = Vec::new();
        for (document, written) in drafts {
            if !written.await.unwrap_or(false) {
                unwritten.push(document);
            }
        }
        let _ = settings.await;
        let checkpoints = cx.update(|cx| {
            write_checkpoints(cx);
            checkpoints_written(cx)
        });
        let mut workspace = checkpoints.await.unwrap_or(false);
        workspace &= kept_notes.await;
        // Last, and bounded: neither a checkpoint nor a quit waits forever for a file hash or disk.
        if let Some(bound) = scan_bound {
            let finish = async move {
                let mut ok = true;
                for prefs in scan_prefs {
                    ok &= prefs.await.unwrap_or(false);
                }
                if let Some(writes) = scan_writes {
                    ok &= writes.await;
                }
                ok
            };
            workspace &= match future::select(Box::pin(finish), Box::pin(bound)).await {
                future::Either::Left((ok, _)) => ok,
                future::Either::Right(_) => false,
            };
        }
        Preserved {
            workspace,
            unwritten,
        }
    })
}

/// Any document with unsaved edits or an open note.
pub fn unsaved(cx: &App) -> bool {
    documents(cx).any(|document| document.read(cx).unsaved())
}

/// The answers of the close `window` is asking about.
pub(super) fn close_answers<'a>(window: &Window, cx: &'a mut App) -> &'a mut Confirmations {
    let closing = &mut cx.global_mut::<Session>().closing;
    closing
        .entry(window.window_handle().window_id())
        .or_default()
}

pub(super) fn take_close_answers(window: &Window, cx: &mut App) -> Confirmations {
    let closing = &mut cx.global_mut::<Session>().closing;
    closing
        .remove(&window.window_handle().window_id())
        .unwrap_or_default()
}

/// Whether the reader chose to discard this note in a close, quit or update restart that is still
/// asking about something else.
pub(crate) fn discards_note(tab: &str, note: &crate::pilot_edit::NoteDraft, cx: &App) -> bool {
    let Some(session) = cx.try_global::<Session>() else {
        return false;
    };
    let quit = session.quitting.as_ref().map(|quit| &quit.answers);
    let restart = session.restarting.as_ref().map(|restart| &restart.answers);
    quit.into_iter()
        .chain(restart)
        .chain(session.closing.values())
        .any(|answers| answers.covers_note(tab, note))
}

/// The reader works in `window` while it, a quit or an update restart asks what to keep. The
/// answers were about documents they now use again, so that close is called off.
pub(crate) fn call_off_close(window: Option<&Window>, cx: &mut App) {
    let here = window.map(|window| window.window_handle().window_id());
    cx.defer(move |cx| {
        for handle in workspaces(cx) {
            let _ = handle.update(cx, |workspace, window, cx| {
                workspace.call_off_close(Some(handle.window_id()) == here, window, cx);
            });
        }
    });
}

pub fn is_quitting(cx: &App) -> bool {
    cx.global::<Session>().quitting.is_some()
}

/// The last check passed and the windows are gone, so the running shutdown exits by itself.
pub fn quit_ended(cx: &App) -> bool {
    let session = cx.global::<Session>();
    session.quitting.as_ref().is_some_and(|quit| quit.ended)
}

pub fn set_front(window: AnyWindowHandle, cx: &mut App) {
    let (show_next, show_scan, show_lasting) = {
        let session = cx.global_mut::<Session>();
        session
            .front
            .retain(|used| used.window_id() != window.window_id());
        session.front.push(window);
        (
            session
                .next_notices
                .values()
                .any(|(_, owner)| owner.is_none()),
            session
                .pending_scan_failures
                .iter()
                .any(|failure| failure.shown_in.is_none()),
            !session.pending_lasting_notices.is_empty(),
        )
    };
    if show_next {
        cx.defer(show_pending_next);
    }
    if show_scan {
        cx.defer(show_pending_scan_failures);
    }
    if show_lasting {
        cx.defer(drain_lasting_notices);
    }
}

pub fn workspaces(cx: &App) -> Vec<WorkspaceHandle> {
    let opening = window::opening(cx);
    cx.windows()
        .into_iter()
        .filter(|h| Some(h.window_id()) != opening)
        .filter_map(WorkspaceHandle::of)
        .collect()
}

fn is_about_window(window: AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<Session>()
        .and_then(|session| session.about_window)
        .is_some_and(|about| about.window_id() == window.window_id())
}

/// A restart may not skip a failed claim, a non-workspace window or a busy tab. A restored tab that
/// is still opening is busy, one whose file is gone is not.
fn restart_state(cx: &App) -> crate::viewport::RestartState {
    let session = cx.global::<Session>();
    let windows = workspaces(cx);
    let non_auxiliary_windows = cx
        .windows()
        .into_iter()
        .filter(|&window| !is_about_window(window, cx))
        .count();
    if !(session.settled || session.inspected)
        || session.quitting.is_some()
        || !session.extracting.is_empty()
        || windows.is_empty()
        || windows.len() != non_auxiliary_windows
    {
        return crate::viewport::RestartState::Busy;
    }
    windows
        .iter()
        .fold(crate::viewport::RestartState::Ready, |state, window| {
            let next = window
                .read(cx)
                .map_or(crate::viewport::RestartState::Busy, |workspace| {
                    workspace.restart_state(cx)
                });
            state.max(next)
        })
}

fn tab_restart_state(cx: &App) -> crate::viewport::RestartState {
    workspaces(cx)
        .into_iter()
        .filter_map(|w| w.read(cx).ok().map(|w| w.tab_restart_state(cx)))
        .max()
        .unwrap_or(crate::viewport::RestartState::Busy)
}

pub(crate) fn restart_hold_key(cx: &App) -> &'static str {
    use crate::viewport::RestartState;
    let writer = cx.try_global::<Session>().and_then(|s| s.writer.as_ref());
    let removal_failed = || {
        writer.is_some_and(|w| {
            let left = w.ledger.left.lock().unwrap();
            left.values().any(|job| matches!(job, Retirement::Retry(_)))
        })
    };
    // An unrelated global or window hold must not hide a tab's more specific reason.
    match tab_restart_state(cx) {
        RestartState::Assistant if !crate::assistant::runtime::enabled(cx) => "updates.draftOff",
        RestartState::Assistant => "updates.draftPending",
        RestartState::Combine => "updates.combinePending",
        _ if removal_failed() => "errors.workspace.openTabsTitle",
        _ => "updates.restartHeldDescription",
    }
}

fn view_losses(cx: &App) -> (bool, bool) {
    let (mut optimize, mut numbering) = (false, false);
    for handle in workspaces(cx) {
        for (_, viewer) in handle.read(cx).into_iter().flat_map(|w| w.owned_tabs()) {
            for (_, slot) in viewer.read(cx).view_jobs(cx) {
                optimize |= matches!(slot, crate::viewport::ViewSlot::OptimizeReady(_));
                numbering |= matches!(slot, crate::viewport::ViewSlot::Numbering(_));
            }
        }
    }
    (optimize, numbering)
}

fn view_loss_key(cx: &App) -> Option<&'static str> {
    match view_losses(cx) {
        (true, _) => Some("updates.waitsForOptimize"),
        (false, true) => Some("updates.waitsForNumbering"),
        (false, false) => None,
    }
}

pub(crate) fn record_input(cx: &mut App) {
    if cx.has_global::<Session>() {
        let now = cx.background_executor().now();
        cx.global_mut::<Session>().last_input = Some(now);
    }
}

pub(crate) fn since_input(cx: &App) -> Duration {
    cx.try_global::<Session>()
        .and_then(|s| s.last_input)
        .map_or(Duration::MAX, |at| {
            cx.background_executor().now().saturating_duration_since(at)
        })
}

/// What the restart nobody asked for waits for, in the words of its notice: work that is not saved,
/// what is under way, and, for a minute after it, what the reader is doing here that no
/// start brings back. The reading position, Back and Forward, zoom, panels, tabs, page choices of a
/// scan and finished chats come back. A typed search or the steps of Undo that merely stand there
/// hold nothing. A full-screen window may be a presentation, also while another window is in front.
pub(crate) fn restart_waits_for(since_input: Duration, cx: &mut App) -> Option<&'static str> {
    use crate::viewport::RestartState;
    const PAUSE: Duration = Duration::from_secs(60);
    match tab_restart_state(cx) {
        RestartState::Assistant => return Some("updates.waitsForDraft"),
        RestartState::Combine => return Some("updates.waitsForCombine"),
        _ => {}
    }
    let (optimize, numbering) = view_losses(cx);
    if optimize {
        return Some("updates.waitsForOptimize");
    }
    let (mut unsaved, mut dialog, mut place) = (unsaved(cx), about_window(cx).is_some(), false);
    let mut full = false;
    let front = attention::app_in_front(cx);
    for window in workspaces(cx) {
        let _ = window.update(cx, |workspace, window, cx| {
            dialog |= workspace.has_dialog(window, cx)
                || crate::ui::WindowOverlays::menu_open(window, cx);
            full |= crate::shell::fullscreen(window);
            place |= front
                && (crate::field::typed_within(PAUSE, window, cx)
                    || since_input < PAUSE
                        && (workspace.active_viewer())
                            .is_some_and(|viewer| viewer.read(cx).has_passing_place(cx)));
            for (_, viewer) in workspace.owned_tabs() {
                unsaved |= viewer.read(cx).shows_unsaved(cx);
            }
        });
    }
    if unsaved {
        Some("updates.waitsForSave")
    } else if numbering {
        Some("updates.waitsForNumbering")
    } else if dialog {
        Some("updates.waitsForDialog")
    } else if !can_restart(cx) || is_changing(cx) || cx.has_active_drag() {
        Some("updates.waitsForWork")
    } else if full {
        Some("updates.waitsForFullscreen")
    } else {
        place.then_some("updates.waitsForPause")
    }
}

/// Whether the next start comes back from the checkpoints written now.
pub(super) fn restarting_for_update(cx: &App) -> bool {
    cx.global::<Session>().restarting.is_some() || crate::application::update::sealed(cx)
}

/// Whether the reader works in another app, so that a restart must not come to the front.
pub(crate) fn in_background(cx: &mut App) -> bool {
    !attention::app_in_front(cx)
}

/// A restart may not skip a failed claim, a non-workspace window or a busy tab.
pub fn can_restart(cx: &App) -> bool {
    restart_state(cx) == crate::viewport::RestartState::Ready
}

/// The window activations open into: the active one, else the last in front, else any.
pub fn front(cx: &App) -> Option<WorkspaceHandle> {
    let windows = workspaces(cx);
    cx.active_window()
        .and_then(|active| {
            windows
                .iter()
                .copied()
                .find(|w| w.window_id() == active.window_id())
        })
        .or_else(|| by_last_use(cx).pop())
}

/// Activates the front window, or opens a fresh empty workspace window when none
/// remain (macOS W21 Dock reopen and windowless File > New Tab).
pub fn reopen(cx: &mut App) {
    if let Some(handle) = front(cx) {
        let _ = handle.update(cx, |_, window, _| activate_if_inactive(window));
        return;
    }
    let live = cx.windows();
    if let Some(window) = cx
        .active_window()
        .filter(|window| live.contains(window) && !is_about_window(*window, cx))
        .or_else(|| live.into_iter().find(|&w| !is_about_window(w, cx)))
        && window
            .update(cx, |_, window, _| activate_if_inactive(window))
            .is_ok()
    {
        return;
    }
    if !cx.has_global::<Session>() {
        return;
    }
    let options = cx.global::<Session>().options.clone();
    window::open(options, vec![Seed::blank()], None, cx);
}

/// Run once a workspace window exists. On macOS the owner can remain
/// running after the last window closes, and opening a new one is async.
/// A menu's action arrives while its window is being updated and cannot be updated again, so
/// `run` always comes after that.
pub(crate) fn with_front_window(cx: &mut App, run: impl FnOnce(&mut App) + 'static) {
    if front(cx).is_some() {
        cx.defer(run);
        return;
    }
    if !cx.has_global::<Session>() {
        return;
    }
    let options = cx.global::<Session>().options.clone();
    let (ready, opened) = oneshot::channel();
    window::open(options, vec![Seed::blank()], Some(ready), cx);
    cx.spawn(async move |cx| {
        if opened.await.is_ok() {
            cx.update(run);
        }
    })
    .detach();
}

/// Opens the Save Log period-picker dialog in the front workspace window.
pub(crate) fn save_log(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    with_front_window(cx, |cx| {
        if let Some(handle) = front(cx) {
            let _ = handle.update(cx, |workspace, window, cx| {
                activate_if_inactive(window);
                workspace.open_save_log_dialog(window, cx);
            });
        }
    });
}

/// Prompts for a save location and writes a diagnostic log snapshot for `period`.
pub(crate) fn save_log_for_period(
    period: crate::app_log::Period,
    now: jiff::Timestamp,
    measured: Option<Arc<String>>,
    cx: &mut App,
) {
    use crate::{
        app_log,
        output::{OutputNotice, log_file::LogFile},
        shell::{catalog, settings::Settings},
        ui,
    };
    if !cx.has_global::<Session>() {
        return;
    }
    with_front_window(cx, move |cx| {
        let Some(handle) = front(cx) else { return };
        let Ok(gpu) = handle.update(cx, |_, window, _| crate::task_manager::gpu_info(window))
        else {
            return;
        };
        let graphics = format!("adapter={:?} driver={:?}", gpu.0, gpu.1);
        let strings = cx.global::<Settings>().active.strings.clone();
        let language = catalog::LANGUAGES[strings.language].0;
        let day = jiff::Zoned::now().date();
        let name = format!("{} {day}.txt", strings.text("menu.logFileName"));
        let dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let choice = cx.prompt_for_new_path(&dir, Some(&name));
        // The log must be savable without the store too, which may be what failed. Start-up settles
        // the records in the store and in the profile. A diagnostic run has no profile to write to.
        let records = match &cx.global::<Session>().store {
            Some(store) => store.root().to_path_buf(),
            None => profile(cx)
                .unwrap_or_else(|| std::env::temp_dir().join(crate::version::product_name())),
        };
        let words = strings.clone();
        cx.spawn(async move |cx| {
            let result: Result<Option<PathBuf>, OutputNotice> = async {
                let dialog_error = |detail| {
                    OutputNotice::diagnostic(words.text("errors.file.save").to_owned(), detail)
                };
                let Some(path) = choice
                    .await
                    .map_err(|e| dialog_error(e.to_string()))?
                    .map_err(|e| dialog_error(e.to_string()))?
                else {
                    return Ok(None);
                };
                let closed = std::time::SystemTime::now();
                let (place, chosen) = (path.clone(), words.clone());
                let file = files::run(place.clone(), cx.background_executor(), move || {
                    LogFile::choose_since(closed, path, records, &chosen)
                })
                .await?;
                #[cfg(test)]
                crate::store::drill::point("export:chosen").unwrap();
                files::run(place, cx.background_executor(), move || {
                    let text = match measured {
                        Some(text) => Ok(Arc::unwrap_or_clone(text)),
                        None => app_log::take_snapshot_for(period, language, &graphics, now),
                    };
                    file.save(text, &words).map(Some)
                })
                .await
            }
            .await;
            cx.update(|cx| match result {
                Ok(Some(path)) => {
                    let Some(host) = front(cx).and_then(|h| h.read(cx).ok().map(|w| w.toasts()))
                    else {
                        return;
                    };
                    let title = strings.text("status.saved").to_owned();
                    let label = strings.text("status.showInFolder").to_owned();
                    let action = ui::ToastAction::new("log-reveal", label, move |_, cx| {
                        crate::shell::reveal::reveal_in_folder(&path, cx);
                    })
                    .icon("ph:folder-open");
                    let item = ui::ToastItem::new("log-saved", ui::ToastTone::Success, title)
                        .lifetime(ui::ToastLifetime::SavedFile)
                        .action(action);
                    host.update(cx, |host, cx| host.push(item, cx));
                }
                Ok(None) => {}
                Err(error) => {
                    app_log::error(&format!("cannot save log: {}", error.diagnostic_text()));
                    add_error_notice(error.line, error.detail, cx);
                }
            });
        })
        .detach();
    });
}

pub(crate) fn activate_if_inactive(window: &gpui::Window) {
    if !window.is_window_active() {
        window.activate_window();
    }
}

/// Runs a reader/workspace command in the front workspace window.
pub fn run_in_window(action: crate::shell::commands::Action, cx: &mut App) {
    with_front_window(cx, move |cx| {
        if let Some(handle) = front(cx) {
            let _ = handle.update(cx, |workspace, window, cx| {
                activate_if_inactive(window);
                workspace.dispatch_viewer_action(
                    action,
                    crate::shell::commands::Origin::Platform,
                    window,
                    cx,
                );
            });
        }
    });
}

/// The pictures of one selection come one by one. A longer pause ends it.
const COMBINE_PAUSE: Duration = Duration::from_secs(10);

/// Adds files to the Combine list of the front window. A single file is a part of what Explorer sends
/// one by one, so it follows the last single one. Several at once are complete by themselves.
pub fn combine(paths: Vec<PathBuf>, cx: &mut App) {
    combine_input(CombineInput::Sent(paths), cx);
}

pub(crate) enum CombineInput {
    Sent(Vec<PathBuf>),
    /// One picker selection, in natural filename order even when a drive answers late.
    Picked(Rc<PictureSelection>, Vec<PathBuf>),
}

pub(crate) fn combine_input(input: CombineInput, cx: &mut App) {
    with_front_window(cx, move |cx| {
        let now = cx.background_executor().now();
        let part = matches!(&input, CombineInput::Sent(paths) if paths.len() == 1);
        let receiving = match &input {
            CombineInput::Picked(group, _) => group.tab.borrow().clone(),
            CombineInput::Sent(_) if part => cx
                .global_mut::<Session>()
                .combining
                .take()
                .filter(|(_, last)| now.saturating_duration_since(*last) < COMBINE_PAUSE)
                .map(|(tab, _)| tab),
            _ => None,
        }
        .and_then(|tab| Some((combine_list(&tab, cx)?.0, tab)));
        let tab = if let Some((handle, tab)) = receiving {
            // The user may have gone to another tab or window of ours meanwhile.
            if cx.active_window().is_none() {
                let _ = handle.update(cx, |workspace, window, cx| {
                    activate_if_inactive(window);
                    workspace.activate_tab(&tab, window, cx);
                });
            }
            Some(tab)
        } else {
            front(cx).and_then(|handle| {
                handle
                    .update(cx, |workspace, window, cx| {
                        activate_if_inactive(window);
                        workspace.show_combine_page(true, window, cx)
                    })
                    .ok()?
            })
        };
        let Some(tab) = tab else { return };
        if part {
            cx.global_mut::<Session>().combining = Some((tab.clone(), now));
        }
        if let CombineInput::Picked(group, _) = &input {
            group.tab.replace(Some(tab.clone()));
        }
        add_to_combine(tab, input, cx);
    });
}

/// Unlike an ordinary activation, the final Next needs a decision now.
/// A tab in transit has no single list that can accept this batch yet.
pub(crate) fn admit_combine(files: Vec<(PathBuf, u64)>, cx: &mut App) -> bool {
    front(cx).is_some_and(|handle| {
        handle
            .update(cx, |workspace, window, cx| {
                activate_if_inactive(window);
                let tab = workspace.show_combine_page(true, window, cx)?;
                if workspace.moving(&tab) {
                    return None;
                }
                let list = workspace.combine_list(&tab, cx)?;
                list.update(cx, |viewer, cx| viewer.combine_admit(files, cx));
                Some(())
            })
            .is_ok_and(|added| added.is_some())
    })
}

/// The window that has `tab` now, and its view. A window that is being drawn or changed is left out.
pub(crate) fn find_tab(
    tab: &str,
    cx: &App,
) -> Option<(WorkspaceHandle, Entity<crate::viewport::Viewer>)> {
    workspaces(cx).into_iter().find_map(|handle| {
        let viewer = handle.read(cx).ok()?.tab_viewer(tab)?.clone();
        Some((handle, viewer))
    })
}

/// The Combine list in `tab` while it takes files, and a window that has it.
fn combine_list(tab: &str, cx: &App) -> Option<(WorkspaceHandle, Entity<crate::viewport::Viewer>)> {
    workspaces(cx).into_iter().find_map(|handle| {
        let list = handle.read(cx).ok()?.combine_list(tab, cx)?.clone();
        Some((handle, list))
    })
}

/// A moving tab is in two windows and only one of them stays, so its files wait for the outcome.
fn add_to_combine(tab: String, input: CombineInput, cx: &mut App) {
    let moving = workspaces(cx).into_iter().any(|handle| {
        handle
            .read(cx)
            .is_ok_and(|workspace| workspace.moving(&tab))
    });
    if moving {
        cx.global_mut::<Session>().held.push((tab, input));
    } else if let Some((_, list)) = combine_list(&tab, cx) {
        list.update(cx, |viewer, cx| match input {
            CombineInput::Sent(paths) => viewer.combine_add_sent(paths, cx),
            CombineInput::Picked(group, files) => viewer.combine_pictures(group.first, files, cx),
        });
    } else {
        combine_input(input, cx);
    }
}

/// Adds the files that waited for the move of `tab`, once both windows have settled it.
pub(super) fn add_held_to_combine(tab: &str, cx: &mut App) {
    let tab = tab.to_owned();
    cx.defer(move |cx| {
        let held = &mut cx.global_mut::<Session>().held;
        let waited: Vec<_> = held.extract_if(.., |(of, _)| *of == tab).collect();
        for (tab, paths) in waited {
            add_to_combine(tab, paths, cx);
        }
    });
}

pub fn show_updates_without_status_bar(cx: &mut App) {
    if front(cx).is_none() {
        return show_updates(cx);
    }
    in_front_window(
        |workspace, window, cx| {
            if crate::shell::fullscreen(window) || workspace.active_viewer().is_none() {
                workspace.show_updates(window, cx);
            }
        },
        cx,
    );
}

pub fn show_updates(cx: &mut App) {
    in_front_window(WorkspaceWindow::show_updates, cx);
}

/// Opens Settings at About in the front workspace window.
#[cfg(test)]
pub fn show_about(cx: &mut App) {
    in_front_window(WorkspaceWindow::show_about, cx);
}

pub fn show_acknowledgements(cx: &mut App) {
    in_front_window(WorkspaceWindow::show_acknowledgements, cx);
}

fn in_front_window(
    run: fn(&mut WorkspaceWindow, &mut Window, &mut Context<WorkspaceWindow>),
    cx: &mut App,
) {
    if crate::application::update::sealed(cx) {
        return;
    }
    with_front_window(cx, move |cx| {
        if let Some(handle) = front(cx) {
            let _ = handle.update(cx, |workspace, window, cx| {
                activate_if_inactive(window);
                run(workspace, window, cx);
            });
        }
    });
}

/// Opens the small standalone About window (Windows and Linux) or activates it if already open.
#[cfg(any(test, not(target_os = "macos")))]
pub fn show_about_window(cx: &mut App) {
    if !cx.has_global::<Session>() || quit_ended(cx) {
        return;
    }
    // Defer out of any active window update (for example a menu click handler).
    cx.defer(|cx| {
        if !cx.has_global::<Session>()
            || quit_ended(cx)
            || (!cfg!(target_os = "macos") && workspaces(cx).is_empty())
        {
            return;
        }
        if let Some(existing) = cx.global::<Session>().about_window {
            if existing
                .update(cx, |_, window, _| activate_if_inactive(window))
                .is_ok()
            {
                return;
            }
            cx.global_mut::<Session>().about_window = None;
        }
        if cx.global::<Session>().about_opening {
            return;
        }
        cx.global_mut::<Session>().about_opening = true;
        let task = about::open(cx);
        cx.spawn(async move |cx| {
            let opened = task.await;
            cx.update(|cx| {
                if !cx.has_global::<Session>() {
                    return;
                }
                cx.global_mut::<Session>().about_opening = false;
                if let Ok(handle) = opened {
                    if quit_ended(cx) || (!cfg!(target_os = "macos") && workspaces(cx).is_empty()) {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    } else {
                        cx.global_mut::<Session>().about_window = Some(handle);
                    }
                }
            });
        })
        .detach();
    });
}

/// Closes the standalone About window if it is currently open.
pub fn close_about_window(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    if let Some(handle) = cx.global_mut::<Session>().about_window.take() {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// Returns the standalone About window handle if it is currently open.
pub(crate) fn about_window(cx: &App) -> Option<WindowHandle<about::AboutWindow>> {
    let handle = cx.try_global::<Session>()?.about_window?;
    cx.windows()
        .into_iter()
        .any(|window| window.window_id() == handle.window_id())
        .then_some(handle)
}

/// Returns the test-only log directory and session pid override if set.
#[cfg(test)]
pub(crate) fn test_log(cx: &App) -> Option<(PathBuf, u32)> {
    cx.try_global::<Session>()?.test_log.clone()
}

/// Opens Settings in the front window with the keyboard shortcuts unfolded.
pub fn show_shortcuts(cx: &mut App) {
    in_front_window(WorkspaceWindow::show_shortcuts, cx);
}

/// Returns the target workspace window and its `(has_rested_document, has_other_notice_or_dialog)`
/// state for evaluating the default-app offer toast.
pub(crate) fn default_app_offer_target(cx: &mut App) -> Option<(WorkspaceHandle, bool, bool)> {
    if !cx.has_global::<Session>() {
        return None;
    }
    let handle = front(cx).or_else(|| workspaces(cx).into_iter().next())?;
    let (has_rested, has_blocker) = handle
        .update(cx, |workspace, window, cx| {
            workspace.default_app_offer_readiness(window, cx)
        })
        .ok()?;
    Some((handle, has_rested, has_blocker))
}

/// Removes any open default-app offer toast from all workspace windows without triggering X.
pub(crate) fn remove_default_app_offer(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, _, cx| {
            workspace.remove_default_app_offer(cx);
        });
    }
}

fn target_window(
    target: Option<&crate::application::OpenTarget>,
    cx: &App,
) -> (Option<WorkspaceHandle>, Option<String>) {
    if let Some(target) = target
        && workspaces(cx).contains(&target.window)
    {
        return (Some(target.window), Some(target.pane.clone()));
    }
    (front(cx), None)
}

/// A duplicate normally focuses its document. Reopening from a dirty split
/// asks for the disk copy while the other pane keeps showing the edits.
pub fn present(opened: Opened, new_tab: bool, cx: &mut App) {
    present_in(opened, new_tab, None, cx);
}

/// The files that would open in `window` but are still being read, as an orderly end keeps them: the pane
/// each asked for, whether it takes a tab of its own, and what its tab will be. None before such an end.
pub(super) fn unpresented(window: WindowId, cx: &App) -> Vec<(Option<String>, bool, TabState)> {
    if !ends_in_order(cx) {
        return Vec::new();
    }
    let files = crate::application::unpresented(cx).into_iter();
    files
        .filter_map(|(path, target, new_tab)| {
            let (handle, pane) = target_window(target.as_ref(), cx);
            (handle?.window_id() == window)
                .then(|| (pane, new_tab, opening_state(&path, None, None)))
        })
        .collect()
}

pub(super) fn ends_in_order(cx: &App) -> bool {
    cx.global::<Session>().orderly_end
}

pub(crate) type Digests = (String, Vec<(u64, String)>);

pub(crate) fn compare_opening(
    opened: Opened,
    cx: &App,
) -> Result<files::Answer<Option<(Opened, Digests)>>, Box<Opened>> {
    let grant = opened.grant();
    let checks: Vec<_> = documents(cx)
        .filter_map(|owner| owner.read(cx).reopen_check(grant))
        .collect();
    if checks.is_empty() {
        return Err(Box::new(opened));
    }
    let readers = cx.global::<Session>().readers.clone();
    Ok(files::run(
        grant.path.clone(),
        cx.background_executor(),
        move || {
            use crate::store::witness;
            let g = opened.grant();
            let probe = || -> std::io::Result<Digests> {
                let mut file = File::open(&g.path)?;
                let length = file.metadata()?.len();
                let (content, hash) = witness::reopen_digests(&mut file, length)?;
                let mut hits = Vec::new();
                for (key, version, check) in &checks {
                    if match check {
                        Ok(known) => known == &content || known == &hash,
                        Err(o) => {
                            o.check(&mut file, Some(&content))? == crate::pilot_edit::Evidence::Same
                        }
                    } {
                        hits.push((*key, version.clone()));
                    }
                }
                Ok((content, hits))
            };
            let content = probe().ok()?;
            if witness::file_id(g.version()).is_some() && g.recheck().is_ok() {
                return Some((opened, content));
            }
            // Without a file id, or when the file changed, bind the new reader to matching reads.
            let grant = Grant::acquire(g.path.clone()).ok()?;
            let fresh = Opened::from_grant(grant, None, readers, None).ok()?;
            if content != probe().ok()? {
                return None;
            }
            fresh.grant().recheck().ok()?;
            Some((fresh, content))
        },
    ))
}

pub(crate) fn present_in(
    opened: Opened,
    new_tab: bool,
    target: Option<crate::application::OpenTarget>,
    cx: &mut App,
) {
    let path = opened.grant().path.clone();
    let check = match compare_opening(opened, cx) {
        Ok(check) => check,
        Err(opened) => return present_checked(*opened, new_tab, target, None, cx),
    };
    cx.spawn(async move |cx| {
        let result = check.await;
        cx.update(|cx| match result {
            Some((opened, content)) => present_checked(opened, new_tab, target, Some(content), cx),
            None => show_error_in("errors.file.changedWhileOpening", Some(path), target, cx),
        });
    })
    .detach();
}

fn present_checked(
    opened: Opened,
    new_tab: bool,
    target: Option<crate::application::OpenTarget>,
    digests: Option<Digests>,
    cx: &mut App,
) {
    use document::Reopen;
    let (handle, target_pane) = target_window(target.as_ref(), cx);
    let from_disk = handle.is_some_and(|handle| {
        handle
            .update(cx, |workspace, _, cx| {
                workspace.clear_open_failure(&opened.grant().path, cx);
                workspace.dirty_split(opened.grant(), cx)
            })
            .unwrap_or(false)
    });
    // Check the whole linked document before a dirty split can request a
    // separate disk view. A draft in any pane keeps all its views together.
    let mut changed = Vec::new();
    let mut equal = Vec::new();
    for window in workspaces(cx) {
        let Ok(workspace) = window.read(cx) else {
            continue;
        };
        for (tab, pane, _, viewer) in workspace.agent_tabs().1 {
            if let Some(owner) = viewer.read(cx).shared() {
                let doc = owner.read(cx);
                if doc.shows(opened.grant()) && doc.changed_on_disk(opened.grant()) {
                    let preferred = Some(window) == handle && target_pane.as_ref() == Some(pane);
                    let response = doc.reopen(viewer.read(cx), digests.as_ref(), cx);
                    let entry = (window, tab.clone(), viewer.clone(), preferred, response);
                    if response == Reopen::Same {
                        equal.push(entry);
                    } else {
                        changed.push(entry);
                    }
                }
            }
        }
    }
    // Classify all linked views before updating their shared grant.
    if let Some((content, _)) = &digests {
        for (_, _, view, ..) in &equal {
            view.update(cx, |v, cx| {
                v.shared()
                    .unwrap()
                    .update(cx, |doc, _| doc.touched(opened.grant(), content));
                v.refresh_reader(&opened, cx);
            });
        }
    }
    if !changed.is_empty() {
        changed.sort_by_key(|entry| (entry.4, !entry.3));
        let (window, tab, viewer, _, response) = changed[0].clone();
        if response == Reopen::Conflict {
            viewer.update(cx, |v, cx| v.disk_notice("errors.save.originalChanged", cx));
        } else if let Reopen::Busy { saving } = response {
            if !saving {
                viewer.update(cx, |v, cx| {
                    v.disk_notice("notifications.documentBusyTitle", cx)
                });
            }
        } else {
            let mut ready = opened;
            for (_, _, view, ..) in &changed {
                view.update(cx, |v, cx| {
                    v.release_cold(cx);
                    v.resume_with(Some((ready.for_view(), digests.as_ref())), cx);
                });
            }
            // A targeted open is also a new view when the refreshed document
            // was only open in another pane. Use that same admitted reader.
            if let (Some(handle), Some(pane)) = (handle, target_pane.as_deref()) {
                let _ = handle.update(cx, |workspace, window, cx| {
                    if !workspace.reveal_in_pane(pane, ready.grant(), false, window, cx) {
                        workspace.open_document(
                            ready.for_view(),
                            false,
                            new_tab,
                            Some(pane),
                            window,
                            cx,
                        );
                        activate_if_inactive(window);
                    }
                });
                return;
            }
        }
        let _ = window.update(cx, |w, window, cx| {
            w.activate(&tab, window, cx);
            window.activate_window();
        });
        return;
    }
    if let (Some(handle), Some(pane)) = (handle, target_pane.as_deref()) {
        let shown = handle
            .update(cx, |workspace, window, cx| {
                workspace.reveal_in_pane(pane, opened.grant(), from_disk, window, cx)
            })
            .unwrap_or(false);
        if shown {
            return;
        }
    } else {
        for handle in workspaces(cx) {
            let shown = handle
                .update(cx, |workspace, window, cx| {
                    workspace.reveal(opened.grant(), from_disk, window, cx)
                })
                .unwrap_or(false);
            if shown {
                return;
            }
        }
    }
    match handle {
        Some(handle) => {
            let _ = handle.update(cx, |workspace, window, cx| {
                workspace.open_document(
                    opened,
                    from_disk,
                    new_tab,
                    target_pane.as_deref(),
                    window,
                    cx,
                );
                activate_if_inactive(window);
            });
        }
        None => {
            let options = cx.global::<Session>().options.clone();
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
        }
    }
}

/// Shows an open error in the window in front.
/// A protected or damaged PDF the queue could not open as it is (M18): its open tab comes to the front,
/// else a view opens it through its working copy.
///
/// `grant` finds the open tab.
pub fn open_prepared(path: PathBuf, grant: Option<&Grant>, new_tab: bool, cx: &mut App) {
    open_prepared_in(path, grant, new_tab, None, cx);
}

pub(crate) fn open_prepared_in(
    path: PathBuf,
    grant: Option<&Grant>,
    new_tab: bool,
    target: Option<crate::application::OpenTarget>,
    cx: &mut App,
) {
    let (handle, target_pane) = target_window(target.as_ref(), cx);
    if target_pane.is_none()
        && let Some(grant) = grant
    {
        for handle in workspaces(cx) {
            let shown = handle
                .update(cx, |workspace, window, cx| {
                    workspace.reveal_prepared(&path, grant, window, cx)
                })
                .unwrap_or(false);
            if shown {
                return;
            }
        }
    }
    match handle {
        Some(handle) => {
            let _ = handle.update(cx, |workspace, window, cx| {
                workspace.open_prepared(path, new_tab, target_pane.as_deref(), window, cx);
                activate_if_inactive(window);
            });
        }
        None => {
            let options = cx.global::<Session>().options.clone();
            let seed = Seed::of(crate::viewport::TabSeed {
                path: Some(path),
                ..Default::default()
            });
            window::open(options, vec![seed], None, cx);
        }
    }
}

/// View a single picture through a private PDF. Only edits make it unsaved.
pub fn open_image(path: PathBuf, cx: &mut App) {
    open_image_in(path, None, false, cx);
}

pub(crate) fn open_image_in(
    path: PathBuf,
    target: Option<crate::application::OpenTarget>,
    external: bool,
    cx: &mut App,
) {
    let _ = convert_image(path, target, external, None, cx);
}

pub(crate) type ImageResult = Result<(PilotEdit, PathBuf), Option<Error>>;
pub(crate) type ImageRestore = Box<dyn FnOnce(ImageResult, &mut App)>;

pub(crate) fn convert_image(
    path: PathBuf,
    target: Option<crate::application::OpenTarget>,
    external: bool,
    restore: Option<ImageRestore>,
    cx: &mut App,
) -> Option<PictureOpen> {
    let Some(store) = cx.global::<Session>().store.clone() else {
        if let Some(restore) = restore {
            cx.defer(move |cx| restore(Err(Some(Error::new("store", "No document store"))), cx));
        } else {
            show_error_with_reason("errors.file.open", Some(path), None, target, external, cx);
        }
        return None;
    };
    #[cfg(test)]
    if let Some(mut replies) = PICTURE_REPLIES.take() {
        replies.push(restore.unwrap());
        PICTURE_REPLIES.set(Some(replies));
        return None;
    }
    let (reporter, events) = combine_progress::reports(cx.background_executor().clone());
    let stop = Stop::default();
    let (image, stopped) = (path.clone(), stop.clone());
    let worker = files::run(path.clone(), cx.background_executor(), move || {
        let made =
            PilotEdit::convert_picture(&store, &image, &stopped, &mut |at| reporter.progress(at));
        reporter.done(made);
    });
    let (cancel, work) = worker.cancellable();
    cx.background_executor().spawn(work).detach();
    let pending = restore.as_ref().map(|_| PictureOpen(stop.clone(), cancel));
    follow_image(path, target, external, stop, events, restore, cx);
    pending
}

pub(crate) struct PictureOpen(Stop, files::Cancel);

type PictureReply = Result<Entity<SharedDocument>, Option<Error>>;

#[derive(Default)]
pub(crate) struct PictureGroup {
    pub work: std::cell::RefCell<std::cell::OnceCell<Option<PictureOpen>>>,
    pub tabs: std::cell::RefCell<Vec<WeakEntity<Viewer>>>,
    pub result: std::cell::RefCell<Option<PictureReply>>,
}

#[cfg(test)]
thread_local! {
    static PICTURE_REPLIES: std::cell::Cell<Option<Vec<ImageRestore>>> = const { std::cell::Cell::new(None) };
}

impl Drop for PictureOpen {
    fn drop(&mut self) {
        self.0.stop();
        self.1.cancel();
    }
}

pub(crate) fn discard_picture(edits: PilotEdit, cx: &App) {
    let work = files::run_apart(cx.background_executor(), move || {
        let _ = edits.retire(true);
    });
    cx.background_executor().spawn(work).detach();
}

/// An image that is still being read after this long says so.
const IMAGE_NOTICE: Duration = Duration::from_millis(400);

type ImageRan = Ran<ImageResult>;

/// Shows where the conversion of `path` is, with Cancel, and opens what it made.
fn follow_image(
    path: PathBuf,
    mut target: Option<crate::application::OpenTarget>,
    external: bool,
    stop: Stop,
    events: impl Stream<Item = ImageRan> + Unpin + 'static,
    restore: Option<ImageRestore>,
    cx: &mut App,
) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = format!("open-image-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let mut events = events.fuse();
        let mut wait = executor.timer(IMAGE_NOTICE).fuse();
        let mut progress = Progress::new(1);
        // The window that shows the notice, and the empty tab of a window opened only for it.
        let mut shown: Option<WorkspaceHandle> = None;
        let mut blank = None;
        let mut due = false;
        let made = loop {
            futures::select_biased! {
                event = events.next() => match event {
                    Some(Ran::Progress(at)) => progress = at,
                    Some(Ran::Done(made)) => break made,
                    None => break Err(Some(Error::new("protocol", "The conversion ended without a result"))),
                },
                _ = wait => {
                    due = true;
                    if restore.is_none() && cx.update(|cx| target_window(target.as_ref(), cx).0.is_none()) {
                        let (ready, opened) = oneshot::channel();
                        cx.update(|cx| {
                            let options = cx.global::<Session>().options.clone();
                            window::open(options, vec![Seed::blank()], Some(ready), cx);
                        });
                        // The picture belongs to this window, whichever is in front by now.
                        if let Ok(window) = opened.await {
                            cx.update(|cx| {
                                let Ok(workspace) = window.read(cx) else { return };
                                let Some((tab, pane, ..)) = workspace.agent_tabs().1.first().copied()
                                else {
                                    return;
                                };
                                blank = Some((window, tab.to_owned()));
                                target = Some(crate::application::OpenTarget {
                                    window,
                                    pane: pane.to_owned(),
                                });
                            });
                        }
                    }
                }
            }
            if due && !stop.stopped() {
                cx.update(|cx| {
                    if shown.is_none_or(|window| !workspaces(cx).contains(&window)) {
                        shown = target_window(target.as_ref(), cx).0;
                    }
                    if let Some(toasts) = shown.and_then(|window| toasts_of(window, cx)) {
                        let item = image_notice(&id, &path, &progress, &stop, toasts.clone(), cx);
                        toasts.update(cx, |host, cx| host.push(item, cx));
                    }
                });
            }
        };
        cx.update(|cx| {
            if let Some(toasts) = shown.and_then(|window| toasts_of(window, cx)) {
                toasts.update(cx, |host, cx| host.remove(&id, cx));
            }
            if let Some(restore) = restore {
                if stop.stopped() {
                    if let Ok((edits, _)) = made { discard_picture(edits, cx); }
                    restore(Err(None), cx);
                } else {
                    restore(made, cx);
                }
                return;
            }
            match made {
                // A Cancel that came while the result was being kept still wins: nothing opens.
                Ok((edits, _)) if stop.stopped() => {
                    discard_picture(edits, cx);
                }
                Ok((edits, name)) => {
                    log(
                        json!({"event": "image-opened", "name": name.file_name().unwrap_or_default().to_string_lossy()}),
                        cx,
                    );
                    let document = super::document::recovered(name, edits, Default::default(), cx);
                    opened_file(&path, cx);
                    open_shared_in(document, &path, target, cx);
                    if let Some((window, tab)) = blank {
                        let _ = window.update(cx, |workspace, window, cx| {
                            workspace.close_vacant_tab(&tab, window, cx)
                        });
                    }
                }
                // Nor does a failure that came after the Cancel speak up.
                Err(_) if stop.stopped() => log(json!({"event": "image-cancelled"}), cx),
                Err(None) => {}
                Err(Some(error)) => {
                    crate::app_log::error(&format!(
                        "cannot open image {}: [{}] {}",
                        path.display(),
                        error.code,
                        error.message
                    ));
                    log(json!({"event": "open-failed", "error": error.code}), cx);
                    let key = crate::application::open_error_key(&error.code, Some(&path));
                    let reason = format!("[{}] {}", error.code, error.message);
                    with_front_window(cx, move |cx| {
                        show_error_with_reason(key, Some(path), Some(reason), target, external, cx)
                    });
                }
            }
        });
    })
    .detach();
}

fn toasts_of(window: WorkspaceHandle, cx: &App) -> Option<Entity<ui::ToastHost>> {
    window.read(cx).ok().map(|workspace| workspace.toasts())
}

fn image_notice(
    id: &str,
    path: &Path,
    progress: &Progress,
    stop: &Stop,
    toasts: Entity<ui::ToastHost>,
    cx: &App,
) -> ui::ToastItem {
    let strings = &cx
        .global::<crate::shell::settings::Settings>()
        .active
        .strings;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let title = strings
        .text("emptyState.openingFile")
        .replace("{name}", &name);
    let (stop, own) = (stop.clone(), id.to_owned());
    let cancel = ui::ToastAction::new(
        "open-image-cancel",
        strings.text("common.cancel").to_owned(),
        move |_, cx| {
            stop.stop();
            toasts.update(cx, |host, cx| host.remove(&own, cx));
        },
    );
    let mut item = ui::ToastItem::new(id.to_owned(), ui::ToastTone::Info, title)
        .lifetime(ui::ToastLifetime::Persistent)
        .dismissible(false)
        .action(cancel);
    item.phase = Some((progress.phase(), progress.line(strings).into()));
    item.spinning = true;
    item.progress_percent = progress.fraction().map(|fraction| (fraction * 100.) as u8);
    item
}

/// A document the application made opens in a new tab of the target pane (or front window), else in a new window.
fn open_shared_in(
    document: Entity<SharedDocument>,
    source: &Path,
    target: Option<crate::application::OpenTarget>,
    cx: &mut App,
) {
    let (handle, target_pane) = target_window(target.as_ref(), cx);
    match handle {
        Some(handle) => {
            let _ = handle.update(cx, |workspace, window, cx| {
                workspace.clear_open_failure(source, cx);
                workspace.open_shared(document, target_pane.as_deref(), window, cx);
                activate_if_inactive(window);
            });
        }
        None => {
            let options = cx.global::<Session>().options.clone();
            let seed = Seed::of(crate::viewport::TabSeed {
                shared: Some(document),
                ..Default::default()
            });
            window::open(options, vec![seed], None, cx);
        }
    }
}

pub fn show_error(key: &'static str, path: Option<PathBuf>, cx: &mut App) {
    show_error_in(key, path, None, cx);
}

pub(crate) fn show_error_in(
    key: &'static str,
    path: Option<PathBuf>,
    target: Option<crate::application::OpenTarget>,
    cx: &mut App,
) {
    show_error_with_reason(key, path, None, target, false, cx);
}

pub(crate) fn show_error_with_reason(
    key: &'static str,
    path: Option<PathBuf>,
    reason: Option<String>,
    target: Option<crate::application::OpenTarget>,
    external: bool,
    cx: &mut App,
) {
    // macOS runs on without windows, and a file can fail to open then.
    with_front_window(cx, move |cx| {
        let (handle, target_pane) = target_window(target.as_ref(), cx);
        if let Some(handle) = handle {
            let _ = handle.update(cx, |workspace, window, cx| {
                if external {
                    activate_if_inactive(window);
                }
                workspace.open_error_with_reason(
                    key,
                    path,
                    reason,
                    target_pane.as_deref(),
                    external,
                    cx,
                )
            });
        }
    });
}

/// Offers Undo in the front window after unavailable recent files were removed, or takes the offer back.
fn offer_recent_restore(can: bool, cx: &mut App) {
    if can {
        if let Some(handle) = front(cx) {
            let _ = handle.update(cx, |workspace, _, cx| {
                workspace.show_recent_restore_offer(cx);
            });
        }
        return;
    }
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, _, cx| {
            workspace.remove_recent_restore_offer(cx);
        });
    }
}

/// Adds a user-visible notice to the front workspace window, if one is open.
pub fn add_notice(notice: String, cx: &mut App) {
    add_error_notice(notice, None, cx);
}

/// Adds a user-visible notice for an external activation to the front workspace window,
/// bringing it forward and pausing its countdown while the window remains inactive.
pub(crate) fn add_external_notice(notice: String, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    if let Some(handle) = front(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            activate_if_inactive(window);
            workspace.add_external_notice(notice, cx);
        });
    }
}

/// Adds a notice that stays in the front workspace window until it is dismissed.
/// If no workspace window is open yet, holds the notice for the next window that comes to front.
pub fn add_lasting_notice(notice: String, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    cx.global_mut::<Session>()
        .pending_lasting_notices
        .push(notice);
    drain_lasting_notices(cx);
}

fn drain_lasting_notices(cx: &mut App) {
    let Some(handle) = cx.has_global::<Session>().then(|| front(cx)).flatten() else {
        return;
    };
    let notices = std::mem::take(&mut cx.global_mut::<Session>().pending_lasting_notices);
    if !notices.is_empty()
        && handle
            .update(cx, |workspace, _, cx| {
                workspace.add_persistent_notices(notices.clone(), cx)
            })
            .is_err()
    {
        cx.global_mut::<Session>()
            .pending_lasting_notices
            .splice(0..0, notices);
    }
}

/// Adds a user-visible error notice with optional technical details to the front workspace window.
pub fn add_error_notice(notice: String, detail: Option<String>, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    if let Some(handle) = front(cx) {
        let _ = handle.update(cx, |workspace, _, cx| {
            workspace.add_error_notice(notice, detail, cx)
        });
    }
}

/// ED-24: persists kept-original notices and surfaces them until dismissed.
pub fn remember_kept_originals(notices: Vec<KeptOriginal>, cx: &mut App) {
    for notice in notices {
        write_kept_note(notice.clone(), cx);
        add_kept_notice(notice, cx);
    }
}

fn write_kept_note(notice: KeptOriginal, cx: &mut App) {
    use crate::store::kept_notices;
    let Some(profile) = profile(cx) else {
        return;
    };
    if kept_notices::is_dismissed(&profile, &notice) {
        return;
    }
    let (written, noted) = oneshot::channel();
    let notes = &mut cx.global_mut::<Session>().kept_notes;
    notes.retain(|(_, noted)| !matches!(noted.peek(), Some(Ok(true))));
    notes.push((notice.clone(), noted.shared()));
    let work = files::run_apart(cx.background_executor(), move || {
        let log = |error| {
            stderr_line!(
                "evb-viewer-next: could not persist kept-original notice for {}: {error}",
                notice.original.display()
            );
        };
        let noted = kept_notices::note(&profile, &notice).map_err(&log);
        let _ = written.send(noted.is_ok());
        // Its place in the list depends on the file's real name, which only the drive knows.
        if let Ok(noted) = noted
            && let Err(error) = kept_notices::remember_noted(&profile, &notice, &noted)
        {
            log(error);
        }
    });
    cx.background_executor().spawn(work).detach();
}

/// How long a quit waits for the disk of the profile to take the kept versions.
const KEPT_NOTES_WAIT: Duration = Duration::from_secs(5);

fn has_unwritten_kept_notes(cx: &App) -> bool {
    cx.global::<Session>()
        .kept_notes
        .iter()
        .any(|(_, noted)| !matches!(noted.peek(), Some(Ok(true))))
}

/// Whether all of them are on the disk. One that a quit saw fail is tried again by the next quit: only a wait
/// learns how a note ended (`peek`).
fn kept_notes_written(cx: &mut App) -> gpui::Task<bool> {
    let notes = &mut cx.global_mut::<Session>().kept_notes;
    let is_failed = |noted: &future::Shared<oneshot::Receiver<bool>>| {
        matches!(noted.peek(), Some(Ok(false) | Err(_)))
    };
    let failed: Vec<_> = notes
        .extract_if(.., |(_, noted)| is_failed(noted))
        .collect();
    for (notice, _) in failed {
        write_kept_note(notice, cx);
    }
    let notes = cx.global::<Session>().kept_notes.iter();
    let notes: Vec<_> = notes.map(|(_, noted)| noted.clone()).collect();
    let limit = cx.background_executor().timer(KEPT_NOTES_WAIT);
    cx.background_executor().spawn(async move {
        match future::select(future::join_all(notes), Box::pin(limit)).await {
            future::Either::Left((written, _)) => written.iter().all(|noted| *noted == Ok(true)),
            future::Either::Right(_) => false,
        }
    })
}

/// Surfaces a dismissible kept-original notice in the front workspace window (ED-24).
pub fn add_kept_notice(notice: KeptOriginal, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    if let Some(handle) = front(cx) {
        let _ = handle.update(cx, |workspace, _, cx| workspace.add_kept_notice(notice, cx));
    }
}

/// Name each copy separately so dismissing one leaves the others on screen.
pub fn add_unsaved_copy_notices(copies: Vec<PathBuf>, cx: &mut App) {
    if copies.is_empty() || !cx.has_global::<Session>() {
        return;
    }
    if let Some(handle) = front(cx) {
        let _ = handle.update(cx, |workspace, _, cx| {
            for copy in copies {
                workspace.add_copy_notice(
                    "errors.save.savedWithoutLeftOut",
                    window::CopyNotice::Checked(copy),
                    cx,
                );
            }
        });
    }
}

/// Obtain every answer before releasing any window. While a prompt is
/// visible another window can still change, so check every revision again.
pub fn quit(cx: &mut App) {
    start_quit(false, cx);
}

/// Quits after the user explicitly chooses to proceed despite a preservation failure.
pub fn quit_anyway(cx: &mut App) {
    start_quit(true, cx);
}

fn start_quit(allow_unpreserved: bool, cx: &mut App) {
    crate::application::update::interrupt_install(cx);
    if crate::application::update::sealed(cx) {
        return;
    }
    let session = cx.global_mut::<Session>();
    if let Some(quitting) = &mut session.quitting {
        if allow_unpreserved {
            quitting.allow_unpreserved = true;
        }
        if is_quit_held_by_a_hanging_save(cx) {
            cx.defer(continue_quit);
        } else {
            cx.defer(re_present_quit);
        }
        return;
    }
    // A prompt can wait for the reader while the system ends the session.
    write_checkpoints(cx);
    let session = cx.global_mut::<Session>();
    session.next_quit_attempt += 1;
    let attempt = session.next_quit_attempt;
    session.quitting = Some(Quitting {
        attempt,
        answers: Confirmations::default(),
        allow_unpreserved,
        preserving: false,
        work_written: false,
        windowless: false,
        ended: false,
    });
    cx.defer(continue_quit);
}

/// The reader answered the question of the quit with Save, and that Save does not end.
fn is_quit_held_by_a_hanging_save(cx: &mut App) -> bool {
    workspaces(cx).into_iter().any(|handle| {
        let held = handle.update(cx, |workspace, _, cx| {
            workspace.waits_for_a_hanging_save(cx)
        });
        held.unwrap_or(false)
    })
}

pub(super) fn extraction_started(
    job: close::Job,
    from: String,
    stop: crate::jobs::Stop,
    cx: &mut App,
) {
    let running = Extraction { job, from, stop };
    cx.global_mut::<Session>().extracting.push(running);
}

pub(super) fn extraction_ended(job: close::Job, cx: &mut App) {
    let session = cx.global_mut::<Session>();
    session.extracting.retain(|running| running.job != job);
    if session
        .quitting
        .as_ref()
        .is_some_and(|quit| quit.windowless)
    {
        cx.defer(continue_quit);
    }
}

fn stop_extractions(cx: &App) {
    for running in &cx.global::<Session>().extracting {
        running.stop.stop();
    }
}

/// Ends the extractions that a quit without windows waits for: nobody is there to end them.
fn limit_extractions(attempt: u64, cx: &mut App) {
    let waits = move |cx: &App| {
        let quitting = &cx.global::<Session>().quitting;
        quitting
            .as_ref()
            .is_some_and(|quit| quit.attempt == attempt && quit.windowless)
    };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(EXTRACTION_GRACE).await;
        cx.update(|cx| {
            if waits(cx) {
                stop_extractions(cx);
            }
        });
        cx.background_executor().timer(EXTRACTION_STOP).await;
        cx.update(|cx| {
            // A read that hangs does not answer the stop. The exit ends it.
            if waits(cx) {
                cx.global_mut::<Session>().extracting.clear();
                continue_quit(cx);
            }
        });
    })
    .detach();
}

/// A window opens, so the app goes on: a quit that waited without one is called off.
pub(super) fn window_opens(cx: &mut App) {
    let quitting = &cx.global::<Session>().quitting;
    if quitting.as_ref().is_some_and(|quit| quit.windowless) {
        cancel_quit(cx);
    }
}

/// Whether a close of `scope` ends the app.
pub fn ends_app(scope: Scope, cx: &App) -> bool {
    match scope {
        Scope::Tab => false,
        // Only on macOS does the app go on without a window.
        Scope::Window => !cfg!(target_os = "macos") && workspaces(cx).len() <= 1,
        Scope::Quit | Scope::UpdateRestart => true,
    }
}

/// The extractions that a close of `scope` stops: those running when it ends the app.
pub fn stopped_extractions(scope: Scope, cx: &App) -> Vec<close::Job> {
    let ends = ends_app(scope, cx);
    let running = &cx.global::<Session>().extracting;
    let jobs = running.iter().filter(|_| ends);
    jobs.map(|running| running.job).collect()
}

/// The name of the document whose pages `job` extracts.
pub fn extracted_from(job: &close::Job, cx: &App) -> Option<String> {
    let running = &cx.global::<Session>().extracting;
    let found = running.iter().find(|running| running.job == *job)?;
    Some(found.from.clone())
}

pub fn confirm_quit(changes: &Changes, cx: &mut App) {
    if let Some(quitting) = &mut cx.global_mut::<Session>().quitting {
        quitting.answers.record(changes);
        attention::cancel_reason(attention::Reason::Quit, cx);
        cx.defer(continue_quit);
    }
}

/// Brings an already-waiting quit question (or windowless quit attention) back
/// to the front when the reader asks to quit again.
pub(super) fn re_present_quit(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    let windowless = match &cx.global::<Session>().quitting {
        Some(quitting) if !quitting.ended && !quitting.preserving => quitting.windowless,
        _ => return,
    };
    if windowless {
        attention::present_windowless(attention::Reason::Quit, cx);
        return;
    }
    for handle in workspaces(cx) {
        if matches!(
            handle.update(cx, |workspace, window, cx| {
                workspace.present_close_question(Scope::Quit, window, cx)
            }),
            Ok(true)
        ) {
            return;
        }
    }
}

fn continue_quit(cx: &mut App) {
    let Some(mut quitting) = cx.global_mut::<Session>().quitting.take() else {
        return;
    };
    if quitting.preserving {
        cx.global_mut::<Session>().quitting = Some(quitting);
        return;
    }
    let windows = workspaces(cx);
    for handle in &windows {
        let decision = handle.update(cx, |workspace, window, cx| {
            let decision = workspace.prepare_close(Scope::Quit, &quitting.answers, window, cx);
            if decision == Decision::Prompted {
                workspace.present_close_prompt(Scope::Quit, window, cx);
            }
            decision
        });
        match decision {
            Ok(Decision::Ready) => {}
            Ok(Decision::Prompted) => {
                cx.global_mut::<Session>().quitting = Some(quitting);
                return;
            }
            Ok(Decision::Blocked) => {
                quit_stopped(cx);
                let _ = handle.update(cx, |workspace, window, cx| {
                    workspace.present_blocked_close(Scope::Quit, window, cx);
                });
                return;
            }
            Err(_) => {
                quit_stopped(cx);
                return;
            }
        }
    }
    if windows.is_empty() {
        if !cx.global::<Session>().extracting.is_empty() {
            let waited = std::mem::replace(&mut quitting.windowless, true);
            let attempt = quitting.attempt;
            cx.global_mut::<Session>().quitting = Some(quitting);
            attention::present_windowless(attention::Reason::Quit, cx);
            if !waited {
                limit_extractions(attempt, cx);
            }
            return;
        }
        let scan_writes = (!quitting.allow_unpreserved)
            .then(|| scan_writes_result(None, cx))
            .flatten();
        let kept_notes = (!quitting.allow_unpreserved && has_unwritten_kept_notes(cx))
            .then(|| kept_notes_written(cx));
        if scan_writes.is_some() || kept_notes.is_some() {
            quitting.windowless = true;
            quitting.preserving = true;
            let attempt = quitting.attempt;
            cx.global_mut::<Session>().quitting = Some(quitting);
            let scan_bound = scan_writes
                .is_some()
                .then(|| cx.background_executor().timer(SCAN_WRITES_WAIT));
            cx.spawn(async move |cx| {
                let scan_ok = async move {
                    let (Some(writes), Some(bound)) = (scan_writes, scan_bound) else {
                        return true;
                    };
                    match future::select(Box::pin(writes), Box::pin(bound)).await {
                        future::Either::Left((ok, _)) => ok,
                        future::Either::Right(_) => false,
                    }
                };
                let kept_ok = async move {
                    match kept_notes {
                        Some(notes) => notes.await,
                        None => true,
                    }
                };
                let (scan_ok, kept_ok) = future::join(scan_ok, kept_ok).await;
                let preserved = scan_ok && kept_ok;
                cx.update(|cx| {
                    let Some(mut quitting) = cx.global_mut::<Session>().quitting.take() else {
                        return;
                    };
                    if quitting.attempt != attempt {
                        cx.global_mut::<Session>().quitting = Some(quitting);
                        return;
                    }
                    if preserved || quitting.allow_unpreserved {
                        quitting.preserving = false;
                        if !cx.global::<Session>().extracting.is_empty()
                            || !workspaces(cx).is_empty()
                            || (!quitting.allow_unpreserved && has_unwritten_kept_notes(cx))
                        {
                            cx.global_mut::<Session>().quitting = Some(quitting);
                            continue_quit(cx);
                            return;
                        }
                        quitting.windowless = false;
                        quitting.ended = true;
                        cx.global_mut::<Session>().quitting = Some(quitting);
                        close_about_window(cx);
                        crate::application::shutdown::quit(cx);
                        return;
                    }
                    quitting.windowless = false;
                    quitting.work_written = false;
                    cx.global_mut::<Session>().quitting = Some(quitting);
                    with_front_window(cx, move |cx| {
                        quit_held(attempt, cx);
                    });
                });
            })
            .detach();
            return;
        }
        // Nothing takes this quit back: a window that opened now would close with the app.
        quitting.windowless = false;
        quitting.ended = true;
        cx.global_mut::<Session>().quitting = Some(quitting);
        attention::cancel_reason(attention::Reason::Quit, cx);
        close_about_window(cx);
        crate::application::shutdown::quit(cx);
        return;
    }
    quitting.preserving = true;
    let attempt = quitting.attempt;
    let allow_unpreserved = quitting.allow_unpreserved;
    cx.global_mut::<Session>().quitting = Some(quitting);
    if !crate::application::shutdown::quit_session(attempt, allow_unpreserved, cx) {
        let preserved = preserve(cx);
        cx.spawn(async move |cx| {
            let written = preserved.await;
            cx.update(|cx| {
                use crate::application::shutdown::QuitPreserve;
                match end_quit(attempt, written, allow_unpreserved, cx) {
                    QuitPreserve::WriteFailed => quit_held(attempt, cx),
                    QuitPreserve::Reconfirm => {}
                    QuitPreserve::Ready { .. } => {
                        // No background jobs to wait for: this quit is over.
                        cx.global_mut::<Session>().quitting = None;
                        cx.quit();
                    }
                }
            });
        })
        .detach();
    }
}

/// Makes the last check and, if it passes, closes the windows in the same turn. No edit can
/// arrive unasked while the background jobs end.
pub(crate) fn end_quit(
    attempt: u64,
    written: bool,
    allow_unpreserved: bool,
    cx: &mut App,
) -> crate::application::shutdown::QuitPreserve {
    let outcome = settle_quit_preservation(attempt, written, allow_unpreserved, cx);
    if let crate::application::shutdown::QuitPreserve::Ready { clean } = outcome {
        finish_quit(clean, cx);
    }
    outcome
}

/// Evaluates the result of preserving workspace state for a session quit. Re-checks close
/// readiness right before exiting so edits typed or busy work started while preserving return
/// to the normal question or busy flow instead of being dropped.
fn settle_quit_preservation(
    attempt: u64,
    written: bool,
    allow_unpreserved: bool,
    cx: &mut App,
) -> crate::application::shutdown::QuitPreserve {
    use crate::application::shutdown::QuitPreserve;
    let Some(mut quitting) = cx.global_mut::<Session>().quitting.take() else {
        return QuitPreserve::Reconfirm;
    };
    if quitting.attempt != attempt {
        cx.global_mut::<Session>().quitting = Some(quitting);
        return QuitPreserve::Reconfirm;
    }
    let force = allow_unpreserved || quitting.allow_unpreserved;
    let refusal_unsaved = cx
        .global::<crate::shell::settings::Settings>()
        .refusal_unsaved();
    if (!written || refusal_unsaved) && !force {
        quitting.work_written = written;
        cx.global_mut::<Session>().quitting = Some(quitting);
        return QuitPreserve::WriteFailed;
    }
    for handle in workspaces(cx) {
        let decision = handle.update(cx, |workspace, window, cx| {
            let decision = workspace.prepare_close(Scope::Quit, &quitting.answers, window, cx);
            if decision == Decision::Prompted {
                workspace.present_close_prompt(Scope::Quit, window, cx);
            }
            decision
        });
        match decision {
            Ok(Decision::Ready) => {}
            Ok(Decision::Prompted) => {
                quitting.preserving = false;
                cx.global_mut::<Session>().quitting = Some(quitting);
                end_called_off(cx);
                return QuitPreserve::Reconfirm;
            }
            Ok(Decision::Blocked) => {
                quit_stopped(cx);
                let _ = handle.update(cx, |workspace, window, cx| {
                    workspace.present_blocked_close(Scope::Quit, window, cx);
                });
                return QuitPreserve::Reconfirm;
            }
            Err(_) => {
                quit_stopped(cx);
                return QuitPreserve::Reconfirm;
            }
        }
    }
    // The reader could type on after the work beside a Save that hangs was written, or startup
    // could finish recovering kept originals while preservation was in flight.
    let is_newer = |document: &SharedDocument| {
        document.save_hangs() && document.unsaved() && !document.is_kept_beside_save()
    };
    if !force
        && (documents(cx).any(|document| is_newer(document.read(cx)))
            || has_unwritten_kept_notes(cx))
    {
        quitting.preserving = false;
        cx.global_mut::<Session>().quitting = Some(quitting);
        cx.defer(continue_quit);
        return QuitPreserve::Reconfirm;
    }
    cx.global_mut::<Session>().quitting = Some(quitting);
    QuitPreserve::Ready { clean: written }
}

/// The title and text of a held quit. Without edits `at_risk`, only the record of the open tabs or the
/// scan preferences are missing, and the notice must not worry the reader about the documents.
fn held_notice(at_risk: bool, reason: Option<&Error>) -> (&'static str, NoticeText) {
    use crate::engine::UserReason::AppDiskFull;
    if at_risk {
        let text = match reason {
            Some(error) => NoticeText::from_error(error, "errors.save.writeFailed"),
            None => NoticeText::Key("errors.save.writeFailed"),
        };
        return ("errors.workspace.recoveryProtectionTitle", text);
    }
    let text = match reason.and_then(|error| error.user_reason.as_ref()) {
        Some(AppDiskFull(folder)) => {
            NoticeText::Path("errors.workspace.openTabsDiskFull", folder.clone())
        }
        _ => NoticeText::Key("errors.workspace.openTabsNotWritten"),
    };
    ("errors.workspace.openTabsTitle", text)
}

/// Holds an ordinary quit after workspace preservation fails or times out, keeping windows open
/// and offering one explicit choice to quit anyway.
pub(crate) fn quit_held(attempt: u64, cx: &mut App) {
    // A late result can come before this notice. It either closed the windows, and only the exit
    // is missing, or it asked about new edits, and the answer continues this quit.
    match &cx.global::<Session>().quitting {
        Some(quitting) if quitting.attempt == attempt && quitting.ended => {
            crate::application::shutdown::quit(cx);
            return;
        }
        Some(quitting) if quitting.attempt == attempt && quitting.preserving => {}
        _ => return,
    }
    let quitting = cx.global_mut::<Session>().quitting.take();
    let work_written = quitting.as_ref().is_some_and(|held| held.work_written);
    let answers = quitting.map(|held| held.answers).unwrap_or_default();
    quit_stopped(cx);
    log(json!({"event": "quit-held"}), cx);
    let at_risk = documents(cx).any(|document| document.read(cx).at_risk(&answers));
    let (title, notice) = held_notice(at_risk, unprotected_reason(cx).as_ref());
    let (title, description, quit_label) = {
        let settings = cx.global::<crate::shell::settings::Settings>();
        let strings = &settings.active.strings;
        let refusal = strings.text("errors.settings.refusalNotKept");
        let work = notice.render(strings);
        // Another window can have changed a document since the work was written.
        let work_lost = !work_written || at_risk;
        let (title, description) = match (work_lost, settings.refusal_unsaved()) {
            (false, true) => ("errors.settings.refusalNotKeptTitle", refusal.to_owned()),
            (true, true) => (title, format!("{work}\n{refusal}")),
            (_, false) => (title, work),
        };
        (
            strings.text(title).to_owned(),
            description,
            strings.text("errors.settings.quitAnyway").to_owned(),
        )
    };
    if let Some(handle) = front(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            attention::present(window, attention::Reason::Quit, cx);
            workspace.toasts().update(cx, |host, cx| {
                host.push(
                    crate::ui::ToastItem::error(
                        "quit-preservation-held",
                        title,
                        Some(description),
                        Option::<String>::None,
                    )
                    .lifetime(crate::ui::ToastLifetime::Persistent)
                    .on_dismiss(|_, cx| attention::cancel_reason(attention::Reason::Quit, cx))
                    .action(crate::ui::ToastAction::new(
                        "quit-anyway",
                        quit_label,
                        |window, cx| {
                            if let Some(handle) = WorkspaceHandle::of(window.window_handle()) {
                                let _ = handle.update(cx, |workspace, window, cx| {
                                    workspace.toasts().update(cx, |host, cx| {
                                        host.dismiss("quit-preservation-held", window, cx);
                                    });
                                });
                            }
                            attention::cancel_reason(attention::Reason::Quit, cx);
                            quit_anyway(cx);
                        },
                    )),
                    cx,
                );
            });
        });
    } else {
        attention::present_windowless(attention::Reason::Quit, cx);
    }
}

/// Closes remaining workspace windows as a session quit finishes. When `clean` is false,
/// unrefused drafts and checkpoints stay intact for recovery, while edits the user explicitly
/// chose Don't Save on are retired so they do not return on the next start.
pub(crate) fn finish_quit(clean: bool, cx: &mut App) {
    let Some(quitting) = &mut cx.global_mut::<Session>().quitting else {
        return;
    };
    if std::mem::replace(&mut quitting.ended, true) {
        return;
    }
    let answers = std::mem::take(&mut quitting.answers);
    attention::cancel_reason(attention::Reason::Quit, cx);
    cx.global_mut::<Session>().pending_scan_failures.clear();
    cx.global_mut::<Session>().pending_lasting_notices.clear();
    stop_extractions(cx);
    close_about_window(cx);
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            if clean {
                workspace.finish_close(cx);
            } else if !answers.is_empty() {
                workspace.discard_confirmed_for_quit(&answers, cx);
            }
            window.remove_window();
        });
    }
}

fn quit_stopped(cx: &mut App) {
    attention::cancel_reason(attention::Reason::Quit, cx);
    crate::application::shutdown::quit_cancelled();
    end_called_off(cx);
}

/// The end the session was kept for does not come: from now on only what the windows show counts.
pub(crate) fn end_called_off(cx: &mut App) {
    if std::mem::take(&mut cx.global_mut::<Session>().orderly_end) {
        // The answer can come from a window, which cannot be written while it runs.
        cx.defer(write_checkpoints);
    }
}

pub fn cancel_quit(cx: &mut App) {
    cx.global_mut::<Session>().quitting = None;
    quit_stopped(cx);
}

/// Starts update-restart preservation (W45): checks that no window or tab is
/// busy, then flushes settings, drafts and window checkpoints without retiring
/// them so the next launch reopens the same tabs at the same page and zoom.
/// Unsaved work that is on disk comes back with them. Only a document whose
/// drafts could not be written asks, through the existing `prepare_close` flow.
pub fn begin_update_restart(
    on_ready: impl FnOnce(RestartResult, &mut App) + 'static,
    cx: &mut App,
) {
    if !can_restart(cx) || is_changing(cx) {
        on_ready(Err(restart_hold_key(cx)), cx);
        return;
    }
    cx.global_mut::<Session>().restarting = Some(Restarting {
        attempt: Rc::new(()),
        answers: Confirmations::default(),
        on_ready: Some(Box::new(on_ready)),
        reopen_wait: None,
    });
    continue_update_restart(cx);
}

pub fn confirm_update_restart(changes: &Changes, cx: &mut App) {
    if let Some(restarting) = &mut cx.global_mut::<Session>().restarting {
        restarting.answers.record(changes);
        attention::cancel_reason(attention::Reason::UpdateRestart, cx);
        cx.defer(continue_update_restart);
    }
}

fn fail_restarting(mut restarting: Restarting, unwritten: bool, cx: &mut App) {
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.dismiss_update_restart_prompt(window, cx);
        });
    }
    if let Some(on_ready) = restarting.on_ready.take() {
        let key = if unwritten {
            "updates.draftNotKept"
        } else if crate::application::update::automatic_restart(cx)
            && let Some(key) = view_loss_key(cx)
        {
            key
        } else {
            restart_hold_key(cx)
        };
        on_ready(Err(key), cx);
    }
    cx.defer(write_checkpoints);
}

/// Notifies an in-flight update restart that a post-save tab reopen finished.
/// On failure, new edits/drafts during the wait, or any newly busy tab, the
/// restart is held so the app stays open with its recovery message.
pub(crate) fn update_restart_reopen_finished(ok: bool, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    if !ok {
        if let Some(restarting) = cx.global_mut::<Session>().restarting.take() {
            fail_restarting(restarting, false, cx);
        }
        return;
    }
    let snapshot = {
        let session = cx.global::<Session>();
        let Some(restarting) = session.restarting.as_ref() else {
            return;
        };
        let Some(wait) = restarting.reopen_wait.as_ref() else {
            return;
        };
        wait.snapshot.clone()
    };
    if WorkSnapshot::capture(cx) != snapshot || is_changing(cx) {
        if let Some(restarting) = cx.global_mut::<Session>().restarting.take() {
            fail_restarting(restarting, false, cx);
        }
        return;
    }
    match restart_state(cx) {
        crate::viewport::RestartState::Busy
        | crate::viewport::RestartState::Assistant
        | crate::viewport::RestartState::Combine => {
            if let Some(restarting) = cx.global_mut::<Session>().restarting.take() {
                fail_restarting(restarting, false, cx);
            }
        }
        crate::viewport::RestartState::Reopening => {}
        crate::viewport::RestartState::Ready => {
            if let Some(restarting) = cx.global_mut::<Session>().restarting.as_mut() {
                restarting.reopen_wait = None;
            }
            continue_update_restart(cx);
        }
    }
}

fn timeout_update_restart_reopen(wait_id: u64, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    let expired = cx
        .global::<Session>()
        .restarting
        .as_ref()
        .and_then(|r| r.reopen_wait.as_ref())
        .is_some_and(|wait| wait.id == wait_id);
    if expired && let Some(restarting) = cx.global_mut::<Session>().restarting.take() {
        fail_restarting(restarting, false, cx);
    }
}

fn continue_update_restart(cx: &mut App) {
    let Some(mut restarting) = cx.global_mut::<Session>().restarting.take() else {
        return;
    };
    if is_changing(cx)
        || (crate::application::update::automatic_restart(cx) && view_loss_key(cx).is_some())
    {
        fail_restarting(restarting, false, cx);
        return;
    }
    match restart_state(cx) {
        crate::viewport::RestartState::Busy
        | crate::viewport::RestartState::Assistant
        | crate::viewport::RestartState::Combine => {
            fail_restarting(restarting, false, cx);
            return;
        }
        crate::viewport::RestartState::Reopening => {
            let wait_id = {
                let session = cx.global_mut::<Session>();
                session.next_reopen_wait_id += 1;
                session.next_reopen_wait_id
            };
            let snapshot = WorkSnapshot::capture(cx);
            let timeout = cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(UPDATE_RESTART_REOPEN_TIMEOUT)
                    .await;
                cx.update(|cx| timeout_update_restart_reopen(wait_id, cx));
            });
            restarting.reopen_wait = Some(ReopenWait {
                id: wait_id,
                snapshot,
                _timeout: timeout,
            });
            cx.global_mut::<Session>().restarting = Some(restarting);
            return;
        }
        crate::viewport::RestartState::Ready => {}
    }
    // A value still in a field becomes an edit now, so the drafts hold it.
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.commit_inline_editors(window, cx);
        });
    }
    // An earlier write of this restart no longer decides.
    let attempt = Rc::new(());
    restarting.attempt = attempt.clone();
    cx.global_mut::<Session>().restarting = Some(restarting);
    let preserved = preserve_each(SharedDocument::prove_drafts, cx);
    cx.spawn(async move |cx| {
        let preserved = preserved.await;
        cx.update(|cx| settle_update_restart(&attempt, preserved, cx));
    })
    .detach();
}

/// Asks about the work that is not on disk. With nothing left to ask, the restart goes on in the
/// same turn, so no edit can arrive between the check and the handoff.
fn settle_update_restart(attempt: &Rc<()>, preserved: Preserved, cx: &mut App) {
    let Some(mut restarting) = cx
        .global_mut::<Session>()
        .restarting
        .take_if(|current| Rc::ptr_eq(&current.attempt, attempt))
    else {
        return;
    };
    // Without the windows' checkpoints no answer lets the next start bring the tabs back. And nobody may be
    // there to ask about a refusal that the next start would allow again.
    if !preserved.workspace
        || is_changing(cx)
        || (crate::application::update::automatic_restart(cx) && view_loss_key(cx).is_some())
        || cx
            .global::<crate::shell::settings::Settings>()
            .refusal_unsaved()
    {
        fail_restarting(restarting, !preserved.unwritten.is_empty(), cx);
        return;
    }
    for handle in workspaces(cx) {
        let decision = handle.update(cx, |workspace, window, cx| {
            let decision =
                workspace.prepare_close(Scope::UpdateRestart, &restarting.answers, window, cx);
            if decision == Decision::Prompted {
                workspace.present_close_prompt(Scope::UpdateRestart, window, cx);
            }
            decision
        });
        match decision {
            Ok(Decision::Ready) => {}
            Ok(Decision::Prompted) => {
                cx.global_mut::<Session>().restarting = Some(restarting);
                return;
            }
            Ok(Decision::Blocked) | Err(_) => {
                fail_restarting(restarting, !preserved.unwritten.is_empty(), cx);
                return;
            }
        }
    }
    // Drafts that were not written may be missing only where the reader chose Don't Save.
    let settled = preserved.unwritten.iter().all(|document| {
        let document = document.read(cx);
        document.discard_confirmed(&restarting.answers)
    });
    if !settled {
        fail_restarting(restarting, !preserved.unwritten.is_empty(), cx);
        return;
    }
    let on_ready = restarting.on_ready.take();
    // Keep the confirmed discard answers until either `finish_update_restart`
    // commits the irrevocable exit or cancellation drops them untouched.
    cx.global_mut::<Session>().restarting = Some(restarting);
    if let Some(on_ready) = on_ready {
        on_ready(Ok(()), cx);
    }
}

/// Cancels an update restart (user chose Cancel, Save failed, or an external
/// event interrupted the install). Dismisses any open update-restart prompt
/// and leaves every document's unsaved edits untouched.
pub fn cancel_update_restart(cx: &mut App) {
    attention::cancel_reason(attention::Reason::UpdateRestart, cx);
    if cx.global_mut::<Session>().restarting.take().is_none() {
        return;
    }
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.dismiss_update_restart_prompt(window, cx);
        });
    }
    crate::application::update::cancel_restart(cx);
    cx.defer(write_checkpoints);
}

/// Whether any window currently has a document-changing gesture or focused IME
/// composition under way that update preservation must wait for.
pub(crate) fn is_changing(cx: &mut App) -> bool {
    crate::field::any_composing(cx)
        || (cx.has_global::<Session>()
            && workspaces(cx).into_iter().any(|handle| {
                handle
                    .read(cx)
                    .is_ok_and(|workspace| workspace.is_changing(cx))
            }))
}

/// Focuses the handover cover across every window once an update restart enters
/// `Rechecking` and editing is sealed.
pub(crate) fn seal_for_update_restart(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.seal_for_update_restart(window, cx);
        });
    }
}

/// Drops pending update-restart answers without invoking updater cancellation
/// (used after a recheck failure or refusal once the updater has left
/// `Preserving`).
pub fn clear_update_restart(cx: &mut App) {
    attention::cancel_reason(attention::Reason::UpdateRestart, cx);
    if !cx.has_global::<Session>() || cx.global_mut::<Session>().restarting.take().is_none() {
        return;
    }
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.dismiss_update_restart_prompt(window, cx);
        });
    }
    // The chats leave the disk again.
    cx.defer(write_checkpoints);
}

/// Brings the front window (or requests windowless attention) when an update
/// restart is held so the reader sees why the restart did not happen.
pub(crate) fn present_restart_held(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    if let Some(handle) = front(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            attention::present(window, attention::Reason::UpdateRestart, cx);
        });
    } else {
        attention::present_windowless(attention::Reason::UpdateRestart, cx);
    }
}

/// Runs once `Event::Exit` commits the update restart: retires any documents
/// the user explicitly chose Don't Save on and updates the window checkpoints
/// before `shutdown::relaunch` flushes and exits.
pub fn finish_update_restart(cx: &mut App) {
    attention::cancel_reason(attention::Reason::UpdateRestart, cx);
    if !cx.has_global::<Session>() {
        return;
    }
    close_about_window(cx);
    let Some(restarting) = cx.global_mut::<Session>().restarting.take() else {
        return;
    };
    if restarting.answers.is_empty() {
        return;
    }
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.discard_for_update_restart(&restarting.answers, window, cx);
        });
    }
    write_checkpoints(cx);
}

/// A document directory reopened at start-up, its recovery run.
struct Recovered {
    edits: PilotEdit,
    notes: crate::pilot_edit::NoteDrafts,
    source: PathBuf,
}

struct Restore {
    claim: Claim,
    recovered: BTreeMap<String, Result<Recovered, Unrecovered>>,
    /// Kept-original copies produced while settling interrupted publishes at startup (ED-24).
    kept_originals: Vec<KeptOriginal>,
}

#[cfg(test)]
fn claim(checkpoints: &Checkpoints) -> std::io::Result<Restore> {
    claim_with(checkpoints, &Waiting::default())
}

fn claim_with(checkpoints: &Checkpoints, waiting: &Waiting) -> std::io::Result<Restore> {
    claim_reading(checkpoints, waiting, |path| Box::new(recovery::pages(path)))
}

/// A document directory to reopen, and the tab that shows it.
#[derive(Clone, Default)]
struct Reopen {
    directory: String,
    tab: String,
    file_name: Option<String>,
    /// All tabs that show it.
    owners: Vec<String>,
    is_unplaced: bool,
}

/// Runs the recovery of one document as far as the drives of its files answer. `pages` reads the page
/// boxes of a file, for the drafts that need them.
fn recover_document(
    store: &Store,
    wanted: Reopen,
    pages: impl Fn(&Path) -> PageBoxes + Clone + Send + 'static,
) -> (Result<Recovered, Unrecovered>, Vec<KeptOriginal>) {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let taken = kept.clone();
    let id = wanted.directory.clone();
    let mut found = store.on_drive(&id, move |store| {
        if store.waits_for_drive(&wanted.directory) {
            return Err(Unrecovered::Silent);
        }
        let mut document = DocumentDirectory::open(store, &wanted.directory)
            .map_err(|error| Unrecovered::from(error.to_string()))?;
        // A drive that stops to answer after this must not hide what was kept.
        taken.lock().unwrap().extend(document.take_kept_originals());
        let state = document.state();
        if state.damaged {
            return Err("the working copy is missing or cut short".into());
        }
        let source = match state.destination {
            Some(destination) => PathBuf::from(destination),
            None if state.current.is_some() => PathBuf::from(checkpoint::recovered_name(
                document.snapshot(),
                wanted.file_name.as_deref(),
            )),
            None => return Err("the generated document has no working copy".into()),
        };
        // A draft on the original cannot be compared while an export still holds its name.
        if state.current.is_none() && crate::store::lease::restoring_on_disk(&source) {
            return Err(Unrecovered::Silent);
        }
        let (mut edits, mut notes, page) =
            PilotEdit::recover_reading(source.clone(), store, document, &wanted.tab, &pages)?;
        let owners: Vec<_> = wanted.owners.iter().collect();
        edits.seat_notes(&mut notes, &wanted.tab, &owners);
        edits.regenerate_previews(page);
        if wanted.is_unplaced {
            edits.set_unplaced();
        }
        Ok(Recovered {
            edits,
            notes,
            source,
        })
    });
    if let Ok(found) = &mut found {
        found.edits.keep_store(store.clone());
    }
    let kept = std::mem::take(&mut *kept.lock().unwrap());
    (found, kept)
}

type PageBoxes = Box<dyn Fn(u32) -> Option<crate::layout::PageBox>>;

fn claim_reading(
    checkpoints: &Checkpoints,
    waiting: &Waiting,
    pages: impl Fn(&Path) -> PageBoxes + Clone + Send + 'static,
) -> std::io::Result<Restore> {
    let store = &checkpoints.store;
    let root = store.root();
    let mut claim = checkpoints.plan_claim_with(waiting)?;
    // The claim reads the last published destination before a clean private copy is retired.
    checkpoints.remove_leftovers_but(waiting, &mut claim.windows);
    let mut recovered = BTreeMap::new();
    let mut kept_originals = std::mem::take(&mut claim.kept_originals);
    for stored in &claim.windows {
        for tab in &stored.workspace.tabs {
            let Some(directory) = stored.directories.get(&tab.tab_id) else {
                continue;
            };
            if claim.uncopied.contains(directory)
                && let Some(source) = &tab.source_ref
            {
                recovered.entry(directory.clone()).or_insert_with(|| {
                    let source = PathBuf::from(source);
                    let edits = PilotEdit::new(source.clone(), Some(store.clone()));
                    edits.set_unplaced();
                    Ok(Recovered {
                        edits,
                        notes: Default::default(),
                        source,
                    })
                });
                continue;
            }
            if recovered.contains_key(directory)
                || (!waiting.unsaved(root, directory)
                    && !(tab.has_document() && tab.source_ref.is_none()))
            {
                continue;
            }
            let found = Reopen {
                directory: directory.clone(),
                tab: tab.tab_id.clone(),
                file_name: tab.file_name.clone(),
                // An orphan directory may have been offered under a fresh tab id.
                owners: claim
                    .windows
                    .iter()
                    .flat_map(|window| &window.directories)
                    .filter(|(_, found)| *found == directory)
                    .map(|(id, _)| id.clone())
                    .collect(),
                is_unplaced: waiting.copies.contains(directory),
            };
            let (reopened, kept) = recover_document(store, found, pages.clone());
            kept_originals.extend(kept);
            recovered.insert(directory.clone(), reopened);
        }
    }
    Ok(Restore {
        claim,
        recovered,
        kept_originals,
    })
}

/// Opens the start-up windows: the claimed session, then the first activation into the window in
/// front. Without a profile (diagnostic runs) only `initial` opens.
pub async fn start(
    options: Options,
    initial: Option<Result<Opened, crate::application::Refused>>,
    cx: &mut AsyncApp,
) -> bool {
    let mut empty_start = options.file.is_none() && initial.is_none();
    let (store, profile_dir) = cx.update(|cx| (cx.global::<Session>().store.clone(), profile(cx)));
    // Only the owner of the profile settles records. The store of a diagnostic run can be the one
    // in the real profile, whose owner must do it and tell the reader.
    let mut exports = cx.update(|cx| std::mem::take(&mut cx.global_mut::<Session>().next_exports));
    if let Some(profile) = profile_dir.clone() {
        exports
            .roots
            .extend(store.map(|store| store.root().to_owned()));
        exports.roots.push(profile);
    }
    let exports = Arc::new(exports);
    let roots = exports.clone();
    let (recovery, groups) = cx
        .background_executor()
        .spawn(async move { crate::output::pending(roots.roots.iter().map(PathBuf::as_path)) })
        .await;
    let checkpoints = cx.update(|cx| {
        cx.global::<Session>()
            .writer
            .as_ref()
            .map(|writer| writer.ledger.checkpoints.clone())
    });
    let mut pending = vec![];
    let mut restored = 0;
    let mut session_restore_issue = false;
    let mut kept_originals = Vec::new();
    if let Some(checkpoints) = checkpoints {
        let profile = profile_dir.clone();
        let task = cx.background_executor().spawn(async move {
            let (kept, waiting, pending) = profile
                .map(|profile| {
                    let Brought { kept, mut waiting } =
                        crate::scan::completed::bring_in(&profile, &checkpoints);
                    let pending = finished::reserve(&profile, &checkpoints.store, &mut waiting);
                    (kept, waiting, pending)
                })
                .unwrap_or_default();
            let claim = claim_with(&checkpoints, &waiting);
            (kept, claim, checkpoints, pending)
        });
        let (brought_kept, claimed, checkpoints, adoptions) = task.await;
        pending = adoptions;
        match claimed {
            Ok(mut restore) => {
                empty_start &= restore.claim.starts_without_a_visible_document();
                let unreadable = restore.claim.unreadable.len();
                if unreadable > 0 {
                    session_restore_issue = true;
                }
                restore.kept_originals.splice(..0, brought_kept);
                kept_originals = std::mem::take(&mut restore.kept_originals);
                // Register recovered kept-original receipts in the same UI turn as the recovery
                // result, before windows are restored, so an early Quit always waits for them.
                let windows = cx.update(|cx| {
                    if unreadable > 0 {
                        log(
                            json!({"event": "unreadable-checkpoints", "count": unreadable}),
                            cx,
                        );
                    }
                    for notice in &kept_originals {
                        write_kept_note(notice.clone(), cx);
                    }
                    restore_windows(restore, &checkpoints, &options, cx)
                });
                let expected = windows.len();
                for mapped in windows {
                    if mapped.await.is_ok() {
                        restored += 1;
                    }
                }
                cx.update(|cx| {
                    attention::put_back(cx);
                    let session = cx.global_mut::<Session>();
                    if restored != expected {
                        session_restore_issue = true;
                        session.inspection = None;
                    } else if let Some(inspection) = &mut session.inspection {
                        inspection.windows_ready = true;
                        session.settled = true;
                    }
                    finish_inspection(cx);
                });
            }
            Err(error) => {
                empty_start = false;
                session_restore_issue = true;
                kept_originals = brought_kept;
                stderr_line!("evb-viewer-next: the previous session cannot be read: {error}");
                cx.update(|cx| {
                    for notice in &kept_originals {
                        write_kept_note(notice.clone(), cx);
                    }
                    log(
                        json!({"event": "claim-failed", "error": error.to_string()}),
                        cx,
                    );
                });
            }
        }
    } else if cx.update(|cx| cx.global::<Session>().profile.is_none()) {
        cx.update(|cx| inspected(0, cx));
    }
    // Count the restored tabs before a file association adds a new tab.
    let panic_notice = cx.update(|cx| {
        if !crate::application::take_panic(&profile(cx)?) {
            return None;
        }
        let tabs = workspaces(cx)
            .into_iter()
            .filter_map(|handle| {
                handle
                    .read(cx)
                    .ok()
                    .map(|window| window.agent_tabs().1.len())
            })
            .sum();
        let strings = &cx
            .global::<crate::shell::settings::Settings>()
            .active
            .strings;
        Some(strings.count("errors.workspace.panicRecovery", tabs))
    });
    let (initial, grant) = match initial {
        Some(Err(refused)) => (Some(Err(refused.error)), refused.grant),
        Some(Ok(opened)) => (Some(Ok(opened)), None),
        None => (None, None),
    };
    match initial {
        // M18: an image given at start opens as a new PDF of its pages.
        Some(Err(error)) if error.code == "image" && options.file.is_some() => {
            let path = options.file.clone().unwrap_or_default();
            cx.update(|cx| open_image(path, cx));
        }
        Some(Ok(opened)) if restored > 0 => cx.update(|cx| present(opened, false, cx)),
        Some(Err(error))
            if restored > 0
                && crate::pilot_edit::opens_prepared(&error.code)
                && options.file.is_some() =>
        {
            let path = options.file.clone().unwrap_or_default();
            // Nothing is awaited here: every other file waits for the start.
            cx.update(|cx| open_prepared(path, grant.as_deref(), false, cx));
        }
        Some(Err(error)) if restored > 0 => {
            cx.update(|cx| {
                log(
                    json!({"event": "open-failed", "error": error.to_string()}),
                    cx,
                );
                show_error(
                    crate::application::open_error_key(&error.code, options.file.as_deref()),
                    options.file,
                    cx,
                )
            });
        }
        initial if restored == 0 => {
            let (ready, done) = oneshot::channel();
            cx.update(|cx| {
                window::open(
                    options,
                    vec![initial.map_or_else(Seed::blank, Seed::opened)],
                    Some(ready),
                    cx,
                )
            });
            // Without a window there is no Start page either.
            empty_start &= done.await.is_ok();
        }
        _ => {}
    }
    let mut startup_notices: Vec<_> = panic_notice.into_iter().collect();
    if let Some(notice) = cx.update(crate::shell::settings::Settings::take_startup_notice) {
        cx.update(|cx| {
            use crate::{shell::settings::Settings, ui};

            log(json!({"event": "settings-startup-notice"}), cx);
            let settings = cx.global::<Settings>();
            if matches!(
                settings.error,
                Some(
                    "errors.settings.load"
                        | "errors.settings.storageUnavailable"
                        | "errors.settings.fileUnusable"
                )
            ) {
                let title = settings
                    .active
                    .strings
                    .text("errors.settings.load")
                    .to_owned();
                let detail = settings.error_detail.clone();
                if let Some(toasts) = front(cx)
                    .and_then(|handle| handle.read(cx).ok().map(|workspace| workspace.toasts()))
                {
                    toasts.update(cx, |host, cx| {
                        host.push(
                            ui::ToastItem::error(
                                "settings-load-error",
                                title,
                                Some(notice),
                                detail,
                            )
                            .lifetime(ui::ToastLifetime::Persistent),
                            cx,
                        );
                    });
                }
            } else {
                startup_notices.push(notice);
            }
        });
    }
    #[cfg(test)]
    if let Some((reached, resume)) =
        cx.update(|cx| cx.global_mut::<Session>().pause_before_notices.take())
    {
        let _ = reached.send(());
        let _ = resume.await;
    }
    let left_store = cx.update(|cx| {
        let store = cx.global::<Session>().store.as_ref();
        store.map(|store| (store.root().to_owned(), store.unrecorded()))
    });
    let profile_of_notices = profile_dir.clone();
    let mut untold = match left_store {
        Some((root, unrecorded)) => {
            cx.background_executor()
                .spawn(async move {
                    let mut untold = left_out::untold(&root).with(unrecorded);
                    if let Some(profile) = profile_of_notices {
                        if let Err(error) = crate::store::kept_notices::check(&profile) {
                            stderr_line!(
                                "evb-viewer-next: kept-original notices cannot be read: {error}"
                            );
                        }
                        untold = untold.with_lists(&root, &profile);
                    }
                    (!untold.is_empty()).then_some((root, untold))
                })
                .await
        }
        None => None,
    };
    let mut copies = Vec::new();
    let mut unchecked_copies = Vec::new();
    let mut unproved = Vec::new();
    if let Some((root, untold)) = &mut untold {
        copies = untold.take_copies(root);
        unchecked_copies = untold.take_unchecked_copies(root);
        unproved = untold.take_unproved(root);
        cx.update(|cx| {
            let strings = &cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings;
            startup_notices.extend(untold.notices(root, strings));
        });
    }
    let unread_secrets = match profile_dir {
        Some(profile) => {
            cx.background_executor()
                .spawn(async move { UnreadSecrets::find(&profile) })
                .await
        }
        None => None,
    };
    if let Some(unread) = &unread_secrets {
        cx.update(|cx| {
            let strings = &cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings;
            startup_notices.push(unread.notice(strings));
        });
    }
    if session_restore_issue {
        cx.update(|cx| {
            let text = cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings
                .text("errors.workspace.sessionRestoreDescription")
                .to_owned();
            log(json!({"event": "session-restore-notice"}), cx);
            startup_notices.push(text);
        });
    }
    if !startup_notices.is_empty()
        || !kept_originals.is_empty()
        || !copies.is_empty()
        || !unchecked_copies.is_empty()
        || !unproved.is_empty()
    {
        let shown = cx.update(|cx| {
            front(cx).is_some_and(|handle| {
                handle
                    .update(cx, |workspace, _, cx| {
                        if !startup_notices.is_empty() {
                            workspace.add_persistent_notices(startup_notices, cx);
                        }
                        for notice in kept_originals {
                            workspace.add_kept_notice(notice, cx);
                        }
                        for copy in copies {
                            workspace.add_copy_notice(
                                "errors.workspace.changesLeftOut",
                                window::CopyNotice::Checked(copy),
                                cx,
                            );
                        }
                        for copy in &unchecked_copies {
                            workspace.add_copy_notice(
                                "errors.workspace.changesLeftOutUnchecked",
                                window::CopyNotice::Unchecked(copy.clone()),
                                cx,
                            );
                        }
                        for folder in unproved {
                            workspace.add_unproved_notice(folder, cx);
                        }
                    })
                    .is_ok()
            })
        });
        if shown && let Some(unread) = unread_secrets {
            // On this thread, as every other change of that file.
            cx.update(|_| unread.told());
        }
        if shown && let Some((root, untold)) = untold {
            let written = cx
                .background_executor()
                .spawn(async move { untold.told(&root) })
                .await;
            if let Err(error) = written {
                stderr_line!("evb-viewer-next: what was left out is told again: {error}");
            }
        }
    }
    protect_left_out(cx).detach();
    if !unchecked_copies.is_empty() {
        verify_left_out_copies(unchecked_copies, cx).detach();
    }
    finish_stable_import(cx);
    cx.update(finish_next_import);
    cx.update(|cx| finished::run(pending, cx));
    tell_exports(recovery, cx);
    for (folder, records) in groups {
        let exports = exports.clone();
        cx.spawn(async move |cx| {
            let answer = files::run(folder.join("export"), cx.background_executor(), move || {
                crate::output::settle(records, exports)
            });
            tell_exports(answer.await, cx);
        })
        .detach();
    }
    empty_start
}

fn tell_exports(recovery: crate::output::Recovered, cx: &mut AsyncApp) {
    // At every start, so that the reader finds the files also after the notice was shown.
    for problem in &recovery.problems {
        let record = problem.record.as_deref().unwrap_or(Path::new("unread"));
        let (record, error) = (record.display(), &problem.error);
        stderr_line!("evb-viewer-next: export recovery waits, record {record}: {error}");
        for (file, hidden) in &problem.hidden {
            let (file, hidden) = (file.display(), hidden.display());
            stderr_line!("evb-viewer-next: the earlier version of {file} is {hidden}");
        }
    }
    let shown = cx.update(|cx| {
        let Some(handle) = front(cx) else {
            return false;
        };
        let settings = cx.global::<crate::shell::settings::Settings>();
        let notices = recovery.messages(&settings.active.strings);
        !notices.is_empty()
            && handle
                .update(cx, |w, _, cx| w.push_notices(notices, true, None, cx))
                .is_ok()
    });
    if shown && !recovery.problems.is_empty() {
        cx.background_executor()
            .spawn(async move { recovery.told_problems() })
            .detach();
    }
}

/// Recovery copies that existed at start but could not be checked yet are checked again
/// while the session runs, because permissions or a full disk can clear in a minute.
fn verify_left_out_copies(mut pending: Vec<PathBuf>, cx: &mut AsyncApp) -> gpui::Task<()> {
    cx.spawn(async move |cx| {
        let mut pause = Duration::from_secs(60);
        while !pending.is_empty() {
            cx.background_executor().timer(pause).await;
            let Some(store) = cx.update(|cx| {
                cx.try_global::<Session>()
                    .and_then(|session| session.store.clone())
            }) else {
                return;
            };
            let to_check = std::mem::take(&mut pending);
            let (checked, still_unchecked) = cx
                .background_executor()
                .spawn(async move { left_out::verify_copies(store.root(), &to_check) })
                .await;
            pending = still_unchecked;
            if !checked.is_empty() {
                let not_shown = cx.update(|cx| {
                    let open = workspaces(cx);
                    let active = front(cx);
                    let mut retry = Vec::new();
                    for copy in checked {
                        let target = open
                            .iter()
                            .find(|handle| {
                                handle
                                    .read(cx)
                                    .is_ok_and(|workspace| workspace.has_copy_notice(&copy))
                            })
                            .copied()
                            .or(active);
                        let shown = target.is_some_and(|handle| {
                            handle
                                .update(cx, |workspace, _, cx| {
                                    workspace.promote_unchecked_copy_notice(copy.clone(), cx);
                                })
                                .is_ok()
                        });
                        if !shown {
                            retry.push(copy);
                        }
                    }
                    retry
                });
                pending.extend(not_shown);
            }
            pause = (pause * 2).min(Duration::from_secs(60 * 60));
        }
    })
}

/// Work without a manifest that the start could not keep from Electron is tried again while the session runs,
/// because a full disk or a virus scanner can be over in a minute.
fn protect_left_out(cx: &mut AsyncApp) -> gpui::Task<()> {
    cx.spawn(async move |cx| {
        let mut pause = Duration::from_secs(60);
        // Only while this session has the store.
        while let Some(store) = cx.update(|cx| cx.global::<Session>().store.clone()) {
            let exposed = cx
                .background_executor()
                .spawn(async move { left_out::protect(store.root(), &store.unrecorded()) });
            if !exposed.await {
                return;
            }
            cx.background_executor().timer(pause).await;
            pause = (pause * 2).min(Duration::from_secs(60 * 60));
        }
    })
}

fn deliver_stable_import_summary(summary: crate::stable_import::ImportSummary, cx: &mut App) {
    if summary.is_empty() {
        return;
    }
    log(
        json!({"event": "stable-import-notice-shown", "parts": summary.copied}),
        cx,
    );
    let target = front(cx).or_else(|| workspaces(cx).into_iter().next());
    if let Some(handle) = target {
        let _ = handle.update(cx, |workspace, _, cx| {
            workspace.show_stable_import_notice(&summary, cx);
        });
    }
}

fn finish_stable_import(cx: &mut AsyncApp) {
    let (outcome, next_dir) = cx.update(|cx| {
        let outcome = cx.global_mut::<Session>().stable_import.take();
        let next_dir = profile(cx);
        (outcome, next_dir)
    });
    let Some(outcome) = outcome else {
        return;
    };
    if outcome.ocr_pending
        && let (Some(stable_dir), Some(next_dir)) = (outcome.stable_dir, next_dir)
    {
        let copied_sync = outcome.copied;
        let task = cx.background_executor().spawn(async move {
            crate::stable_import::run_ocr_background(&stable_dir, &next_dir, copied_sync)
        });
        cx.spawn(async move |cx| {
            let summary = task.await;
            cx.update(|cx| deliver_stable_import_summary(summary, cx));
        })
        .detach();
        return;
    }
    cx.update(|cx| {
        deliver_stable_import_summary(
            crate::stable_import::ImportSummary {
                copied: outcome.copied,
            },
            cx,
        )
    });
}

fn finish_next_import(cx: &mut App) {
    let Some(notice) = cx.global_mut::<Session>().next_import.take() else {
        return;
    };
    tell_about_next(notice, cx);
}

/// Once there is a window to tell it in.
pub fn tell_about_next_app(notice: crate::store::installed::next::Notice, cx: &mut App) {
    on_session_inspected(move |cx| tell_about_next(notice, cx), cx);
}

fn tell_about_next(notice: NextNotice, cx: &mut App) {
    let id = match notice {
        NextNotice::Complete { advice: None, .. } => "next-moved-notice",
        NextNotice::Complete { .. } => "next-app-notice",
        NextNotice::Moved(_) => "next-import-notice",
        _ => "next-postponed-notice",
    };
    cx.global_mut::<Session>()
        .next_notices
        .insert(id, (notice, None));
    show_pending_next(cx);
}

fn show_pending_next(cx: &mut App) {
    let Some(handle) = front(cx) else { return };
    let _ = handle.update(cx, |workspace, _, cx| {
        let pending = cx
            .global_mut::<Session>()
            .next_notices
            .iter_mut()
            .filter(|(_, (_, owner))| owner.is_none())
            .map(|(&id, (notice, owner))| {
                *owner = Some(handle.window_id());
                (id, notice.clone())
            })
            .collect::<Vec<_>>();
        for (id, notice) in pending {
            workspace.show_next_import_notice(id, notice, cx);
        }
    });
}

/// A working copy the predecessor decrypted says so in its tab only, not in its manifest.
fn restore_protection(
    windows: &[Stored],
    shared: &BTreeMap<String, Entity<SharedDocument>>,
    cx: &mut App,
) {
    for stored in windows {
        for tab in &stored.workspace.tabs {
            if tab.was_encrypted == Some(true)
                && let Some(directory) = stored.directories.get(&tab.tab_id)
                && let Some(document) = shared.get(directory)
            {
                document.update(cx, |document, _| document.protected = true);
            }
        }
    }
}

/// The notice of unsaved work that waits for the drive of its file.
pub(super) const DRIVE_SILENT: &str = "errors.workspace.driveSilentDescription";

/// What the reader has to know about the version recovered edits show on.
fn shown_notice(edits: &PilotEdit) -> Option<&'static str> {
    if edits.changed_since_crash() {
        Some("errors.workspace.changedWhileClosedDescription")
    } else if edits.on_earlier_version() {
        Some("errors.workspace.earlierVersionShownDescription")
    } else if edits.is_away() {
        Some("errors.workspace.driveSilentCopyShownDescription")
    } else {
        None
    }
}

/// Why the edits in `directory` do not show.
fn lost_notice(error: &Unrecovered, directory: &Path) -> &'static str {
    match error {
        Unrecovered::OtherPages => "errors.workspace.changesDoNotFitDescription",
        Unrecovered::Silent => DRIVE_SILENT,
        Unrecovered::Failed(_) if directory.is_dir() => {
            "errors.workspace.unsavedWorkKeptDescription"
        }
        Unrecovered::Failed(_) => "errors.workspace.workingCopyLostDescription",
    }
}

/// What a drive that was asked again gave.
enum Asked {
    /// Still nothing.
    Silent,
    /// The file. The tab had no unsaved work.
    File,
    Work(Box<Result<Recovered, Unrecovered>>, Vec<KeptOriginal>),
}

/// Asks the drive of a tab that waits for it again. When it answers, the tab opens as a start opens it,
/// with every other tab of the same unsaved work.
pub fn ask_drive_again(viewer: &Entity<Viewer>, cx: &mut App) {
    ask_drive_reading(viewer, |path| Box::new(recovery::pages(path)), cx);
}

fn ask_drive_reading(
    viewer: &Entity<Viewer>,
    pages: impl Fn(&Path) -> PageBoxes + Clone + Send + 'static,
    cx: &mut App,
) {
    let shown = viewer.read(cx);
    let Some(path) = shown.retry_file(cx).map(Path::to_owned) else {
        return;
    };
    if crate::store::lease::restoring(&path) || shown.silent().is_some_and(|silent| silent.asking) {
        return;
    }
    let work = shown.waiting_work().map(str::to_owned);
    let file_name = shown.title(cx);
    let tabs = match &work {
        Some(directory) => tabs_waiting_for(directory, cx),
        None => vec![(String::new(), viewer.clone())],
    };
    for (_, viewer) in &tabs {
        viewer.update(cx, |viewer, cx| viewer.set_asking_drive(true, cx));
    }
    let store = cx.global::<Session>().store.clone();
    let wanted = work.clone().map(|directory| Reopen {
        directory,
        tab: tabs.first().map(|(tab, _)| tab.clone()).unwrap_or_default(),
        file_name: Some(file_name.clone()),
        owners: tabs.iter().map(|(tab, _)| tab.clone()).collect(),
        is_unplaced: false,
    });
    let asked = files::run(path.clone(), cx.background_executor(), move || {
        let wanted = wanted.zip(store);
        let mut files = vec![path];
        if let Some((wanted, store)) = &wanted {
            files.extend(store.files_of(&wanted.directory));
        }
        if !reach::ask_again(&files)
            || crate::store::lease::restoring_on_disk(&files[0])
            || !reach::silent(files).is_empty()
        {
            return Asked::Silent;
        }
        let Some((wanted, store)) = wanted else {
            return Asked::File;
        };
        match recover_document(&store, wanted, pages) {
            (Err(Unrecovered::Silent), _) => Asked::Silent,
            (found, kept) => Asked::Work(Box::new(found), kept),
        }
    });
    cx.spawn(async move |cx| {
        let found = asked.await;
        cx.update(|cx| drive_asked(found, work, file_name, tabs, cx));
    })
    .detach();
}

pub(super) fn tabs_waiting_for(directory: &str, cx: &App) -> Vec<(String, Entity<Viewer>)> {
    workspaces(cx)
        .into_iter()
        .filter_map(|handle| handle.read(cx).ok())
        .flat_map(|workspace| workspace.agent_tabs().1)
        .filter(|(_, _, _, viewer)| viewer.read(cx).waiting_work() == Some(directory))
        .map(|(tab, _, _, viewer)| (tab.clone(), viewer.clone()))
        .collect()
}

fn drive_asked(
    found: Asked,
    work: Option<String>,
    file_name: String,
    tabs: Vec<(String, Entity<Viewer>)>,
    cx: &mut App,
) {
    let mut shared = None;
    let mut notice = None;
    match found {
        Asked::Silent => {
            for (_, viewer) in tabs {
                viewer.update(cx, |viewer, cx| viewer.set_asking_drive(false, cx));
            }
            return;
        }
        Asked::File => {}
        Asked::Work(found, kept) => {
            remember_kept_originals(kept, cx);
            match *found {
                Ok(found) => {
                    notice = shown_notice(&found.edits);
                    let document = document::recovered(found.source, found.edits, found.notes, cx);
                    if tabs
                        .iter()
                        .any(|(_, viewer)| viewer.read(cx).was_encrypted())
                    {
                        document.update(cx, |document, _| document.protected = true);
                    }
                    shared = Some(document);
                }
                Err(error) => {
                    let store = cx.global::<Session>().store.as_ref();
                    let kept = store.zip(work.as_deref()).map(|(store, id)| {
                        store
                            .root()
                            .join(crate::store::manifest::DOCUMENTS_DIR)
                            .join(id)
                    });
                    let kept = kept.unwrap_or_default();
                    log(
                        json!({"event": "working-copy-lost", "directory": work,
                        "error": format!("{error:?}")}),
                        cx,
                    );
                    let key = lost_notice(&error, &kept);
                    let text = window::restore_notice(key, &kept, &file_name, true, cx);
                    add_lasting_notice(text, cx);
                }
            }
        }
    }
    if let Some(key) = notice {
        let text = window::restore_notice(key, Path::new(""), &file_name, true, cx);
        add_lasting_notice(text, cx);
    }
    let still_waiting = |viewer: &Entity<Viewer>, cx: &App| {
        let shown = viewer.read(cx);
        shown.waiting_work() == work.as_deref() && shown.retry_file(cx).is_some()
    };
    let tabs: Vec<_> = tabs
        .into_iter()
        .filter(|(_, v)| still_waiting(v, cx))
        .collect();
    if shared.is_some()
        && !tabs.is_empty()
        && let Some(directory) = work.as_deref()
    {
        for handle in workspaces(cx) {
            let _ = handle.update(cx, |w, _, cx| w.recovered_notice(directory, cx));
        }
    }
    for (_, viewer) in tabs {
        viewer.update(cx, |viewer, cx| viewer.drive_answered(shared.clone(), cx));
    }
}

fn restore_windows(
    restore: Restore,
    checkpoints: &Checkpoints,
    options: &Options,
    cx: &mut App,
) -> Vec<oneshot::Receiver<()>> {
    let Restore {
        claim,
        recovered,
        kept_originals: _,
    } = restore;
    let mut shared: BTreeMap<String, Entity<SharedDocument>> = BTreeMap::new();
    let mut lost = false;
    let mut notices = BTreeMap::new();
    let documents = cx
        .global::<Session>()
        .store
        .as_ref()
        .map(|store| store.root().join(crate::store::manifest::DOCUMENTS_DIR))
        .unwrap_or_default();
    for (directory, result) in recovered {
        match result {
            Ok(recovered) => {
                if let Some(notice) = shown_notice(&recovered.edits) {
                    notices.insert(directory.clone(), notice);
                }
                let document =
                    document::recovered(recovered.source, recovered.edits, recovered.notes, cx);
                shared.insert(directory, document);
            }
            Err(error) => {
                log(
                    json!({"event": "working-copy-lost", "directory": directory,
                    "error": format!("{error:?}")}),
                    cx,
                );
                lost = true;
                let notice = lost_notice(&error, &documents.join(&directory));
                notices.insert(directory, notice);
            }
        }
    }
    restore_protection(&claim.windows, &shared, cx);
    let mut windows = Vec::with_capacity(claim.windows.len());
    let mut durable = true;
    if !lost && claim.unreadable.is_empty() {
        cx.global_mut::<Session>().inspection = Some(Inspection {
            documents: claim.documents(),
            pending: claim
                .windows
                .iter()
                .flat_map(|stored| &stored.workspace.tabs)
                .filter(|tab| tab.has_document())
                .map(|tab| tab.tab_id.clone())
                .collect(),
            windows_ready: false,
            failed: false,
        });
    }
    let mut ids = Vec::with_capacity(claim.windows.len());
    let mut pictures = BTreeMap::<_, Rc<PictureGroup>>::new();
    let links = window::RestoreLinks::new(&claim.windows);
    for mut stored in claim.windows {
        // The restored window takes its tabs over from the claimed file, which may stay behind.
        for tab in &mut stored.workspace.tabs {
            tab.holders += 1;
        }
        let mut seeds = window::seeds(&stored, &shared, &notices, &documents, cx);
        links.prepare(&mut seeds);
        for (seed, tab) in seeds.iter_mut().zip(&stored.workspace.tabs) {
            if tab.picture && seed.tab.shared.is_none() {
                let lost = seed.tab.lost_work.as_ref();
                let id = lost.map_or(&tab.tab_id, |lost| &lost.directory);
                seed.tab.picture_open = Some(pictures.entry(id.clone()).or_default().clone());
            }
        }
        log(
            json!({"event": "restore-window", "tabs": seeds.len(),
            "notReopened": stored.workspace.not_reopened.as_ref().map_or(0, Vec::len)}),
            cx,
        );
        // The window's own checkpoint, marked restoring, is durable before the claimed ones go.
        let id = super::model::new_id("window");
        ids.push(id.clone());
        let mut marked = stored.clone();
        marked.workspace.restoring = true;
        if let Err(error) = checkpoints.write(&id, &marked) {
            durable = false;
            stderr_line!("evb-viewer-next: cannot write a restored window's checkpoint: {error}");
        }
        windows.push(window::open_restored(
            options.clone(),
            id,
            stored,
            seeds,
            cx,
        ));
    }
    if !durable {
        // Do not consume the last durable copy if any replacement failed.
        cx.global_mut::<Session>().inspection = None;
        return windows;
    }
    for owner in claim.taken {
        let removed = match claim.heirs.get(&owner) {
            Some(heirs) => {
                let heirs: Vec<_> = heirs.iter().map(|place| ids[*place].clone()).collect();
                checkpoints.hand_over(&owner, &heirs)
            }
            None => checkpoints.discard(&owner),
        };
        if let Err(error) = removed {
            stderr_line!("evb-viewer-next: cannot remove a claimed checkpoint: {error}");
        }
    }
    windows
}
