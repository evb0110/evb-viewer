//! One engine per open revision. A view owns a subscription, not the
//! request which happened to start a decode. Only the worker touches the
//! pipe. It never holds the queue lock across IO, pixel copies or a restart.
use super::{Error, Grant, PageBox, Reply, Session, TileKey, TileRequest};
use crate::{
    djvu::recheck as recheck_djvu,
    pilot_edit::Appearance,
    session::SessionWake,
    store::lease::ReadLease,
    viewport_djvu::{self, Djvu},
};
use serde_json::Value;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(60);
/// Poll interval while waiting for an active engine reply.
const POLL_STEP: Duration = Duration::from_millis(20);
/// Drain grace after sending `Cancel` for an abandoned active tile before
/// restarting the view process. A restart loses every page the engine has
/// prepared, so an ordinary decode, such as a thumbnail of a large scan, must
/// finish within it.
const CANCEL_DRAIN: Duration = Duration::from_millis(150);
/// The grace while nobody waits for another page. Then a restart gains
/// nothing, and it costs the prepared page the next zoom step asks for.
const IDLE_CANCEL_DRAIN: Duration = Duration::from_secs(2);
/// The pauses before another try when the system refuses a view process, as when memory is full,
/// and before a tile whose process ended is asked again. After the last one the request fails,
/// and only a new request tries again.
const START_PAUSES: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
];

/// Pinned DjVu identity carried across a cancel-triggered process restart so
/// indirect DjVu siblings are verified and the view's epoch stays unbroken.
struct DjvuRestart {
    epoch: u64,
    page_count: usize,
    components: Arc<[(crate::engine::ComponentGrant, String)]>,
}

#[cfg(test)]
type OpenGate = futures::channel::oneshot::Receiver<Result<(), Error>>;

/// Cold opens and checkpoint restores can race. Keep weak entries so the
/// last tab, including a failed or cancelled open, releases the process.
#[derive(Clone, Default)]
pub(crate) struct Readers {
    entries: Arc<Mutex<Vec<Weak<Reader>>>>,
    #[cfg(test)]
    open_gates: Arc<Mutex<VecDeque<OpenGate>>>,
    #[cfg(test)]
    start_gates: Arc<Mutex<VecDeque<OpenGate>>>,
    /// What the next open of a just written file gets instead of an engine.
    #[cfg(test)]
    written: Arc<Mutex<Option<Arc<Reader>>>>,
}

pub(super) struct Reader {
    grant: Grant,
    lease: Option<Arc<ReadLease>>,
    revision: String,
    pages: std::sync::RwLock<Vec<PageBox>>,
    viewport_pages: Arc<[u32]>,
    pub catalog: Option<crate::engine::PdfCatalog>,
    pub djvu: Option<Djvu>,
    queue: Arc<Mutex<Queue>>,
    wake: mpsc::SyncSender<()>,
    session_wake: Option<SessionWake>,
    pid: Arc<AtomicU32>,
    restart_requested: Arc<AtomicBool>,
    /// A page was asked for, so none is prepared ahead any more.
    asked: AtomicBool,
    #[cfg(test)]
    release_count: AtomicUsize,
    #[cfg(test)]
    fixture_hash: Option<String>,
}

/// Nobody can ask for a page again. The worker ends a request under way with
/// its process instead of waiting for it.
impl Drop for Reader {
    fn drop(&mut self) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.closed = true;
        }
        self.wake_session();
    }
}

#[cfg(test)]
pub(super) const INERT_PID: u32 = u32::MAX;

impl Readers {
    /// A revision the source and destination windows can join without starting the engine.
    #[cfg(test)]
    pub(crate) fn inert_pdf(&self, path: std::path::PathBuf, page: PageBox) -> super::Opened {
        self.inert_pdf_pages(path, vec![page])
    }

    /// `inert_pdf` with these pages.
    #[cfg(test)]
    pub(crate) fn inert_pdf_pages(
        &self,
        path: std::path::PathBuf,
        pages: Vec<PageBox>,
    ) -> super::Opened {
        self.inert(path, pages, None, None)
    }

    /// `inert_pdf_pages` whose requests go to `wake` and stay unanswered. Without it each one fails
    /// and its tile leaves the plan until the next frame.
    #[cfg(test)]
    pub(crate) fn unanswered_pdf_pages(
        &self,
        path: std::path::PathBuf,
        pages: Vec<PageBox>,
        wake: mpsc::SyncSender<()>,
    ) -> super::Opened {
        self.inert(path, pages, None, Some(wake))
    }

    /// `inert_pdf` whose catalog read reported `catalog`.
    #[cfg(test)]
    pub(crate) fn inert_pdf_catalog(
        &self,
        path: std::path::PathBuf,
        page: PageBox,
        catalog: serde_json::Value,
    ) -> super::Opened {
        let catalog = serde_json::from_value(catalog).unwrap();
        self.inert(path, vec![page], Some(catalog), None)
    }

    /// `inert_pdf`, whose reader the next open of a just written file gets.
    #[cfg(test)]
    pub(crate) fn inert_written(&self, path: std::path::PathBuf, page: PageBox) -> super::Opened {
        let opened = self.inert_pdf(path, page);
        *self.written.lock().unwrap() = Some(opened.reader.clone());
        opened
    }

    /// How many hold the reader of `path`, whichever revision it reads.
    #[cfg(test)]
    pub(crate) fn holders(&self, path: &std::path::Path) -> usize {
        let readers = self.entries.lock().unwrap();
        readers
            .iter()
            .filter(|reader| {
                reader
                    .upgrade()
                    .is_some_and(|reader| reader.grant.path == path)
            })
            .map(Weak::strong_count)
            .sum()
    }

    /// Queues a test gate that pauses the next `Viewer::reopen` until sent `Ok(())` or `Err(...)`.
    #[cfg(test)]
    pub(crate) fn push_open_gate(&self) -> futures::channel::oneshot::Sender<Result<(), Error>> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.open_gates.lock().unwrap().push_back(rx);
        tx
    }

    /// As `push_open_gate` for the next first open of a tab, which goes on when the sender goes.
    #[cfg(test)]
    pub(crate) fn push_start_gate(&self) -> futures::channel::oneshot::Sender<Result<(), Error>> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.start_gates.lock().unwrap().push_back(rx);
        tx
    }

    #[cfg(test)]
    pub(super) fn take_start_gate(&self) -> Option<OpenGate> {
        self.start_gates.lock().unwrap().pop_front()
    }

    #[cfg(test)]
    pub(super) fn take_open_gate(&self) -> Option<OpenGate> {
        self.open_gates.lock().unwrap().pop_front()
    }

    #[cfg(test)]
    pub(super) fn inert(
        &self,
        path: std::path::PathBuf,
        pages: Vec<PageBox>,
        catalog: Option<crate::engine::PdfCatalog>,
        wake: Option<mpsc::SyncSender<()>>,
    ) -> super::Opened {
        let grant = Grant::acquire(path).unwrap();
        let revision = crate::engine::file_revision(&grant.path).unwrap();
        let hash = crate::preview_cache::hash_file(&grant.path).ok();
        let _reader = self.register_fixture(grant.clone(), revision, pages, catalog, wake, hash);
        super::Opened::from_grant(grant, None, self.clone(), None).unwrap()
    }

    #[cfg(test)]
    fn register_fixture(
        &self,
        grant: Grant,
        revision: String,
        pages: Vec<PageBox>,
        catalog: Option<crate::engine::PdfCatalog>,
        wake: Option<mpsc::SyncSender<()>>,
        hash: Option<String>,
    ) -> Arc<Reader> {
        let mut reader = Reader::inert(grant, pages);
        let inner = Arc::get_mut(&mut reader).unwrap();
        inner.revision = revision;
        inner.fixture_hash = hash;
        inner.catalog = catalog;
        inner.queue.lock().unwrap().closed = false;
        if let Some(wake) = wake {
            inner.wake = wake;
        }
        // The registry skips retired readers (pid zero).
        reader.pid.store(INERT_PID, Ordering::Release);
        self.entries.lock().unwrap().push(Arc::downgrade(&reader));
        reader
    }

    /// A new engine for a synthetic PDF. Supply the fixture geometry only
    /// for the original bytes. Never give a weak opening the old reader.
    #[cfg(test)]
    pub(super) fn open_fixture(&self, grant: &Grant, revision: &str) -> Option<Arc<Reader>> {
        let fixture = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .find(|r| {
                r.fixture_hash.is_some() && r.revision == revision && r.grant.same_document(grant)
            })?;
        let hash = crate::preview_cache::hash_file(&grant.path).ok()?;
        if fixture.fixture_hash.as_ref() != Some(&hash) {
            return None;
        }
        Some(self.register_fixture(
            grant.clone(),
            revision.to_owned(),
            fixture.pages(),
            fixture.catalog.clone(),
            None,
            Some(hash),
        ))
    }

    pub(super) fn find(&self, grant: &Grant, revision: &str) -> Option<Arc<Reader>> {
        #[cfg(test)]
        if grant.written().is_some()
            && let Some(reader) = self.written.lock().unwrap().take()
        {
            return Some(reader);
        }
        let mut readers = self.entries.lock().unwrap();
        readers.retain(|reader| reader.strong_count() != 0);
        // The last one opened read what the name holds now.
        readers
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .find(|reader| reader.matches(grant, revision))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn register(
        &self,
        grant: Grant,
        revision: String,
        pages: Vec<PageBox>,
        viewport_pages: Arc<[u32]>,
        catalog: Option<crate::engine::PdfCatalog>,
        djvu: Option<Djvu>,
        session: Session,
        lease: Option<Arc<ReadLease>>,
    ) -> Result<Arc<Reader>, Error> {
        let mut readers = self.entries.lock().unwrap();
        if let Some(reader) = readers
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .find(|reader| reader.matches(&grant, &revision))
        {
            return Ok(reader);
        }
        let (wake, receiver) = mpsc::sync_channel(1);
        let session_wake = Some(session.waker());
        let queue = Arc::new(Mutex::new(Queue::default()));
        let pid = Arc::new(AtomicU32::new(session.process_id().unwrap_or_default()));
        let restart_requested = Arc::new(AtomicBool::new(false));
        let page_count = pages.len();
        let reader = Arc::new(Reader {
            grant: grant.clone(),
            lease: lease.clone(),
            revision,
            pages: std::sync::RwLock::new(pages),
            viewport_pages,
            catalog,
            djvu,
            queue: queue.clone(),
            wake,
            session_wake,
            pid: pid.clone(),
            restart_requested: restart_requested.clone(),
            asked: AtomicBool::new(false),
            #[cfg(test)]
            release_count: AtomicUsize::new(0),
            #[cfg(test)]
            fixture_hash: None,
        });
        let djvu_restart = reader.djvu.as_ref().map(|view| DjvuRestart {
            epoch: view.counters.epoch,
            page_count,
            components: view.components.clone(),
        });
        thread::Builder::new()
            .name("evb-document-reader".into())
            .spawn(move || {
                run(
                    session,
                    &grant,
                    djvu_restart,
                    &queue,
                    receiver,
                    &pid,
                    &restart_requested,
                );
                drop(lease);
            })?;
        readers.push(Arc::downgrade(&reader));
        Ok(reader)
    }
}

impl Reader {
    pub(super) fn lease(&self) -> Option<Arc<ReadLease>> {
        self.lease.clone()
    }

    pub(super) fn pages(&self) -> Vec<PageBox> {
        self.pages.read().unwrap().clone()
    }

    pub(super) fn viewport_pages(&self) -> &[u32] {
        &self.viewport_pages
    }

    pub(super) fn page_count(&self) -> usize {
        self.pages.read().unwrap().len()
    }

    /// Live OS process ID of the backing `evb-engine view` process, if active.
    pub(crate) fn pid(&self) -> Option<u32> {
        let pid = self.pid.load(Ordering::Acquire);
        (pid != 0).then_some(pid)
    }

    /// Count of in-flight and pending tile/text requests on this reader.
    pub(crate) fn active_requests(&self) -> usize {
        let guard = self.queue.lock().unwrap();
        guard.active.len() + guard.pending.len()
    }

    /// The pages of queued PDF tiles, and whether each is a preview.
    #[cfg(test)]
    pub(super) fn queued_tiles(&self) -> Vec<(u32, bool)> {
        let queue = self.queue.lock().unwrap();
        queue
            .pending
            .iter()
            .filter_map(|batch| match &batch.demand.work {
                Work::Pdf(tile, _) => Some((tile.page, tile.preview)),
                _ => None,
            })
            .collect()
    }

    /// Count of `Client::release` calls requested on this reader in tests.
    #[cfg(test)]
    pub(crate) fn release_count(&self) -> usize {
        self.release_count.load(Ordering::Relaxed)
    }

    fn wake_session(&self) {
        if let Some(wake) = &self.session_wake {
            wake.wake();
        }
    }

    /// Requests a clean restart of the backing `evb-engine view` process on the
    /// reader thread without disturbing the document's edits, page, or zoom.
    pub(crate) fn restart(&self) {
        self.restart_requested.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
        self.wake_session();
    }

    /// Starts reading `page` before a view can ask for its tiles, which then
    /// name the same `slice`. A reader that already serves a view does nothing.
    pub(super) fn prepare_page(&self, page: u32, slice: Value) {
        if self.djvu.is_some() || self.asked.swap(true, Ordering::AcqRel) {
            return;
        }
        // The reader itself wants the page, so no view leaving can cancel it.
        let (sender, _) = mpsc::channel();
        self.queue.lock().unwrap().submit(
            Demand {
                key: None,
                work: Work::Prepare(page, slice),
                optional_base: false,
            },
            Interest {
                sender: Arc::new(sender),
                generation: 0,
                wanted: true,
                text_box: None,
                spans: Vec::new(),
            },
        );
        let _ = self.wake.try_send(());
    }

    fn matches(&self, grant: &Grant, revision: &str) -> bool {
        grant.written().is_none()
            && self.revision == revision
            && self.grant.same_document(grant)
            && self.grant.may_reuse(grant)
            && self.djvu.is_some() == grant.is_djvu()
            // An indirect index grants siblings relative to its own directory.
            && (self.djvu.is_none() || self.grant.path == grant.path)
            && self.pid.load(Ordering::Acquire) != 0
    }

    pub fn subscribe(self: &Arc<Self>) -> (Client, mpsc::Receiver<Message>) {
        let (sender, receiver) = mpsc::channel();
        (
            Client {
                reader: self.clone(),
                sender: Arc::new(sender),
            },
            receiver,
        )
    }

    /// A PDF reader whose process could not start. Its requests go to `wake` and stay unanswered.
    #[cfg(test)]
    pub(super) fn stopped(
        grant: Grant,
        pages: Vec<PageBox>,
        wake: mpsc::SyncSender<()>,
    ) -> Arc<Self> {
        let mut reader = Self::inert(grant, pages);
        Arc::get_mut(&mut reader).unwrap().wake = wake;
        reader.queue.lock().unwrap().closed = false;
        reader
    }

    /// Inert reader without an engine process for headless viewport tests.
    #[cfg(test)]
    pub(super) fn inert(grant: Grant, pages: Vec<PageBox>) -> Arc<Self> {
        let (wake, _) = mpsc::sync_channel(1);
        Arc::new(Self {
            grant,
            lease: None,
            revision: "test".into(),
            pages: std::sync::RwLock::new(pages),
            viewport_pages: Arc::from([]),
            catalog: None,
            djvu: None,
            // No worker answers here.
            queue: Arc::new(Mutex::new(Queue {
                closed: true,
                ..Queue::default()
            })),
            wake,
            session_wake: None,
            pid: Arc::new(AtomicU32::new(0)),
            restart_requested: Arc::new(AtomicBool::new(false)),
            asked: AtomicBool::new(false),
            release_count: AtomicUsize::new(0),
            #[cfg(test)]
            fixture_hash: None,
        })
    }
}

/// What kind of request produced a [`Message`], carried on failures and
/// cancellations as well as successes so the view never guesses ownership
/// from colliding local generation numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequestKind {
    Tile,
    Text,
    Measure,
    Other,
}

pub(super) struct Message {
    pub kind: RequestKind,
    pub reply: Result<Reply, Error>,
    pub rejected: Option<String>,
    pub text_box: Option<([f64; 4], u16)>,
    /// The cells this view wants out of the picture of a row, `[x, width]` each. None when
    /// the picture is one cell.
    pub spans: Vec<[u32; 2]>,
}

impl Message {
    /// A reply for each cell, in the order the view asked for them.
    pub fn cells(reply: Result<Reply, Error>, spans: &[[u32; 2]]) -> Vec<Result<Reply, Error>> {
        let (row, wrap): (_, fn(_) -> _) = match reply {
            Ok(Reply::Tile(row)) if !spans.is_empty() => (row, Reply::Tile),
            Ok(Reply::PartialTile(row)) if !spans.is_empty() => (row, Reply::PartialTile),
            reply => return vec![reply],
        };
        let cell = |&[x, width]: &[u32; 2]| {
            let (from, bytes) = (x as usize * 4, width as usize * 4);
            let mut pixels = Vec::with_capacity(bytes * row.height as usize);
            for line in row.pixels.chunks_exact(row.width as usize * 4) {
                pixels.extend_from_slice(&line[from..from + bytes]);
            }
            Ok(wrap(crate::engine::Tile {
                width,
                pixels,
                fonts: row.fonts.clone(),
                ..row
            }))
        };
        spans.iter().map(cell).collect()
    }
}

pub(super) struct Client {
    reader: Arc<Reader>,
    sender: Arc<mpsc::Sender<Message>>,
}

struct Interest {
    sender: Arc<mpsc::Sender<Message>>,
    generation: u64,
    wanted: bool,
    text_box: Option<([f64; 4], u16)>,
    spans: Vec<[u32; 2]>,
}

enum Work {
    /// A tile and the FreeText previews its slice names.
    Pdf(TileRequest, Vec<Arc<Appearance>>),
    /// A page read ahead of its tiles, with their slice options.
    Prepare(u32, Value),
    Djvu {
        preview: bool,
    },
    Text(Value),
    /// A `djvu-read` task on the open DjVu document (M16 search zones).
    DjvuText(Value),
    /// Where the print of a page lies on this picture of it.
    Measure(u32, Value),
    Release,
}

impl Work {
    fn kind(&self) -> RequestKind {
        match self {
            Self::Pdf(..) | Self::Djvu { .. } => RequestKind::Tile,
            Self::Text(_) | Self::DjvuText(_) => RequestKind::Text,
            Self::Measure(..) => RequestKind::Measure,
            Self::Prepare(..) | Self::Release => RequestKind::Other,
        }
    }
}

struct Demand {
    key: Option<TileKey>,
    work: Work,
    optional_base: bool,
}

impl Demand {
    /// The page this work reads, unless it is only for a preview.
    fn view_page(&self) -> Option<u32> {
        match &self.work {
            Work::Pdf(tile, _) if !tile.preview => Some(tile.page),
            Work::Prepare(page, _) => Some(*page),
            Work::Djvu { preview: false } => self.key.as_ref().map(|key| key.page),
            _ => None,
        }
    }

    fn tile_page(&self) -> Option<(u32, bool)> {
        match &self.work {
            Work::Pdf(tile, _) => Some((tile.page, tile.preview)),
            Work::Djvu { preview } => self.key.as_ref().map(|key| (key.page, *preview)),
            _ => None,
        }
    }

    // A cacheable DjVu tile converts the whole page before cutting out its rectangle.
    // Scrolling past that rectangle still needs the conversion for the new row.
    fn converting_for(&self, target: &TileKey) -> bool {
        if self.optional_base || !matches!(self.work, Work::Djvu { preview: false }) {
            return false;
        }
        let Some(key) = &self.key else { return false };
        let (w, h) = key.raster;
        if u64::from(w) * u64::from(h) > crate::djvu::RETAIN_BUDGET / 3 {
            return false;
        }
        let mut target = target.clone();
        target.document = 0;
        target.same_raster(key)
    }

    fn is_preview(&self) -> bool {
        matches!(&self.work, Work::Pdf(tile, _) if tile.preview)
            || matches!(&self.work, Work::Djvu { preview: true } | Work::Measure(..))
    }

    fn shared_with(&self, other: &Self) -> bool {
        self.optional_base == other.optional_base
            && self.key.is_some()
            && self.key == other.key
            && match (&self.work, &other.work) {
                (Work::Djvu { preview: a }, Work::Djvu { preview: b }) => a == b,
                (Work::Pdf(a, left), Work::Pdf(b, right)) => {
                    a.matrix == b.matrix && a.slice == b.slice && left == right
                }
                _ => false,
            }
    }
}

struct Batch {
    demand: Arc<Demand>,
    views: Vec<Interest>,
    /// How many processes ended while they worked on this.
    failures: usize,
    /// No process gets it before this time. Other work goes on.
    rests_until: Option<Instant>,
}

impl Batch {
    fn new(demand: Demand, view: Interest) -> Self {
        Self {
            demand: Arc::new(demand),
            views: vec![view],
            failures: 0,
            rests_until: None,
        }
    }

    fn wanted(&self) -> bool {
        self.views.iter().any(|view| view.wanted)
    }
}

#[derive(Default)]
struct Queue {
    active: VecDeque<Batch>,
    pending: VecDeque<Batch>,
    /// The reader or its worker is gone, so nobody waits for a reply or none will come.
    closed: bool,
    /// True once an idle release ran with no later engine work submitted.
    clean: bool,
    /// Deferred release run only once `active` and `pending` drain.
    release_when_idle: bool,
}

impl Queue {
    fn request_idle_release(&mut self, force: bool) -> bool {
        if self.closed || (!force && self.clean) || self.release_when_idle {
            return false;
        }
        self.release_when_idle = true;
        true
    }

    fn next_or_idle_release(&mut self) -> Option<Arc<Demand>> {
        self.next().or_else(|| {
            if self.release_when_idle && self.active.is_empty() && self.pending.is_empty() {
                self.release_when_idle = false;
                self.clean = true;
                let demand = Arc::new(Demand {
                    key: None,
                    work: Work::Release,
                    optional_base: false,
                });
                self.active.push_back(Batch {
                    demand: demand.clone(),
                    views: Vec::new(),
                    failures: 0,
                    rests_until: None,
                });
                Some(demand)
            } else {
                None
            }
        })
    }

    fn submit(&mut self, demand: Demand, view: Interest) {
        if !matches!(demand.work, Work::Release) {
            self.clean = false;
        }
        // No ordinary demand joins or waits behind an optional base that has not
        // started. A running base gets the existing cumulative cancellation, but not
        // for a tile of its own page: both need the same pictures decoded.
        let page = demand.view_page();
        for batch in self.active.iter_mut().filter(|batch| {
            batch.demand.optional_base && (page.is_none() || batch.demand.view_page() != page)
        }) {
            batch.views.iter_mut().for_each(|view| view.wanted = false);
        }
        self.pending.retain(|batch| {
            if batch.demand.optional_base {
                let kind = batch.demand.work.kind();
                batch.views.iter().for_each(|view| view.cancel(kind));
                false
            } else {
                true
            }
        });
        if let Some(batch) = self
            .active
            .iter_mut()
            .chain(&mut self.pending)
            .find(|batch| batch.wanted() && batch.demand.shared_with(&demand))
        {
            batch.views.push(view);
        } else {
            self.pending.push_back(Batch::new(demand, view));
        }
        self.yield_prepared();
    }

    /// Optional whole-page work is admitted only on an idle shared reader.
    /// Identical requests from linked views may share that one active base.
    fn try_submit_base(&mut self, demand: Demand, view: Interest) -> bool {
        debug_assert!(demand.optional_base);
        if let Some(batch) = self
            .active
            .iter_mut()
            .chain(&mut self.pending)
            .find(|batch| batch.wanted() && batch.demand.shared_with(&demand))
        {
            batch.views.push(view);
            return true;
        }
        if !self.active.is_empty() || !self.pending.is_empty() {
            return false;
        }
        self.clean = false;
        self.pending.push_back(Batch::new(demand, view));
        true
    }

    /// A page read ahead gives way once views want tiles, but none of its.
    fn yield_prepared(&mut self) {
        let batches = || self.active.iter().chain(&self.pending);
        let shown: Vec<u32> = batches()
            .filter(|batch| batch.wanted() && !matches!(batch.demand.work, Work::Prepare(..)))
            .filter_map(|batch| batch.demand.view_page())
            .collect();
        if shown.is_empty() {
            return;
        }
        for batch in self.active.iter_mut().chain(&mut self.pending) {
            if let Work::Prepare(page, _) = &batch.demand.work
                && !shown.contains(page)
            {
                batch.views.iter_mut().for_each(|view| view.wanted = false);
            }
        }
        self.pending
            .retain(|batch| batch.wanted() || !matches!(batch.demand.work, Work::Prepare(..)));
    }

    /// The first request that does not rest, preferring visible page work over
    /// thumbnails so queued previews never cut ahead of a newly requested page.
    fn ready(&self) -> Option<usize> {
        let now = Instant::now();
        let is_ready = |batch: &Batch| batch.rests_until.is_none_or(|until| until <= now);
        self.pending
            .iter()
            .position(|batch| is_ready(batch) && !batch.demand.is_preview())
            .or_else(|| self.pending.iter().position(is_ready))
    }

    /// `batch` lost its process to `error`. A tile rests and is asked again a few times. Then its
    /// page is refused, so that it cannot end one process after another.
    fn lost_process(&mut self, mut batch: Batch, error: &Error) {
        let again = matches!(batch.demand.work, Work::Pdf(..)) && !batch.demand.optional_base;
        if again
            && batch.wanted()
            && let Some(pause) = START_PAUSES.get(batch.failures)
        {
            batch.failures += 1;
            batch.rests_until = Some(Instant::now() + *pause);
            self.pending.push_back(batch);
            return;
        }
        let reply = Reply::Failed {
            generation: None,
            error: Error::new("process-lost", error),
        };
        deliver(batch.demand.work.kind(), batch.views, Ok(reply), None);
    }

    /// Hands `result` to the views of `batch`. A failure, or a cancellation of
    /// work a view still wants, which no withdrawal explains, rests the work
    /// like a lost process, so it is never asked again in a tight loop. Not
    /// for a refused preview, which its view leaves out next time.
    fn answer(&mut self, batch: Batch, result: Result<Reply, Error>, rejected: Option<String>) {
        match &result {
            Err(error) if (error.code != "cancelled" || batch.wanted()) && rejected.is_none() => {
                self.lost_process(batch, error)
            }
            _ => deliver(batch.demand.work.kind(), batch.views, result, rejected),
        }
    }

    fn next(&mut self) -> Option<Arc<Demand>> {
        let batch = self.pending.remove(self.ready()?)?;
        let demand = batch.demand.clone();
        self.active.push_back(batch);
        Some(demand)
    }

    /// The process that had the active requests is gone: the next one answers those still wanted.
    fn requeue_active(&mut self) {
        for batch in self.active.drain(..).rev() {
            if batch.wanted() {
                self.pending.push_front(batch);
            } else {
                let kind = batch.demand.work.kind();
                batch.views.iter().for_each(|view| view.cancel(kind));
            }
        }
    }

    /// How long the engine may still work on `demand` after nobody wants it.
    fn cancel_drain(&self, demand: &Demand) -> Duration {
        let (abandoned, preview) = match &demand.work {
            Work::Pdf(tile, _) => (tile.page, tile.preview),
            Work::Prepare(page, _) => (*page, false),
            Work::Djvu { preview } => match demand.key.as_ref() {
                Some(key) => (key.page, *preview),
                None => return CANCEL_DRAIN,
            },
            _ => return CANCEL_DRAIN,
        };
        let mut other_page = false;
        for batch in self.active.iter().chain(&self.pending) {
            // A preview never hurries the page in view.
            if let Some((page, is_preview)) = batch.demand.tile_page()
                && batch.wanted()
                && (!is_preview || preview)
            {
                if page == abandoned {
                    return IDLE_CANCEL_DRAIN;
                }
                other_page = true;
            }
        }
        if other_page {
            CANCEL_DRAIN
        } else {
            IDLE_CANCEL_DRAIN
        }
    }

    /// Never revive an abandoned decode, even if a view goes back to the
    /// same zoom. Its last reservation waits for the reply or worker death.
    fn withdraw(
        &mut self,
        sender: &Arc<mpsc::Sender<Message>>,
        plan: Option<&[TileKey]>,
        unmet: Option<&TileKey>,
    ) {
        // Only the front request can already be converting. Drop obsolete queued tiles
        // as usual. The tile ledger still rejects the old rectangle on delivery.
        let running = !self.active.is_empty();
        for (index, batch) in self.active.iter_mut().chain(&mut self.pending).enumerate() {
            if running && index == 0 && unmet.is_some_and(|key| batch.demand.converting_for(key)) {
                continue;
            }
            if let Some(plan) = plan
                && batch
                    .demand
                    .key
                    .as_ref()
                    .is_none_or(|key| plan.iter().any(|current| asks_for(key, current)))
            {
                continue;
            }
            for view in &mut batch.views {
                if Arc::ptr_eq(&view.sender, sender) {
                    view.wanted = false;
                }
            }
        }
        self.pending.retain_mut(|batch| {
            let kind = batch.demand.work.kind();
            batch.views.retain(|view| {
                if !view.wanted {
                    view.cancel(kind);
                }
                view.wanted
            });
            !batch.views.is_empty()
        });
    }
}

/// A row stays asked for while one of its cells is.
fn asks_for(key: &TileKey, current: &TileKey) -> bool {
    let mut current = current.clone();
    current.document = 0;
    key.holds(&current)
}

impl Client {
    pub fn process_id(&self) -> u32 {
        self.reader.pid.load(Ordering::Acquire)
    }

    /// Whether a request can still be answered. A PDF without a process can: it starts one.
    pub fn answers(&self) -> bool {
        !self.reader.queue.lock().unwrap().closed
    }

    pub fn plan(&self, plan: &[TileKey], unmet: Option<&TileKey>) {
        let active = {
            let mut queue = self.reader.queue.lock().unwrap();
            queue.withdraw(&self.sender, Some(plan), unmet);
            !queue.active.is_empty()
        };
        if active {
            self.reader.wake_session();
        }
    }

    fn submit(&self, work: Work, key: Option<TileKey>, generation: u64) -> Result<(), Error> {
        self.submit_work(work, key, generation, false, None, Vec::new())
            .map(|_| ())
    }

    fn submit_work(
        &self,
        work: Work,
        mut key: Option<TileKey>,
        generation: u64,
        optional_base: bool,
        text_box: Option<([f64; 4], u16)>,
        spans: Vec<[u32; 2]>,
    ) -> Result<bool, Error> {
        // The reader already identifies the document. This field is just
        // the view's local open sequence and can differ across windows.
        if let Some(key) = &mut key {
            key.document = 0;
        }
        self.reader.asked.store(true, Ordering::Release);
        let mut queue = self.reader.queue.lock().unwrap();
        if queue.closed {
            return Err(Error::new("ended", "The document reader stopped"));
        }
        let demand = Demand {
            key,
            work,
            optional_base,
        };
        let view = Interest {
            sender: self.sender.clone(),
            generation,
            wanted: true,
            text_box,
            spans,
        };
        if optional_base {
            if !queue.try_submit_base(demand, view) {
                return Ok(false);
            }
        } else {
            queue.submit(demand, view);
        }
        let active = !queue.active.is_empty();
        drop(queue);
        if active {
            self.reader.wake_session();
        }
        match self.reader.wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(true),
            Err(mpsc::TrySendError::Disconnected(())) => {
                Err(Error::new("ended", "The document reader stopped"))
            }
        }
    }

    /// `spans` are the cells of a row, `[x, width]` each, and none for a single tile.
    pub fn render(
        &self,
        key: TileKey,
        tile: TileRequest,
        appearances: Vec<Arc<Appearance>>,
        spans: Vec<[u32; 2]>,
    ) -> Result<(), Error> {
        let generation = tile.generation;
        let work = Work::Pdf(tile, appearances);
        self.submit_work(work, Some(key), generation, false, None, spans)
            .map(|_| ())
    }

    pub fn render_djvu(&self, key: TileKey, generation: u64, preview: bool) -> Result<(), Error> {
        self.submit(Work::Djvu { preview }, Some(key), generation)
    }

    pub fn try_render_base(
        &self,
        key: TileKey,
        tile: TileRequest,
        appearances: Vec<Arc<Appearance>>,
    ) -> Result<bool, Error> {
        let generation = tile.generation;
        self.submit_work(
            Work::Pdf(tile, appearances),
            Some(key),
            generation,
            true,
            None,
            Vec::new(),
        )
    }

    pub fn try_render_djvu_base(&self, key: TileKey, generation: u64) -> Result<bool, Error> {
        self.submit_work(
            Work::Djvu { preview: false },
            Some(key),
            generation,
            true,
            None,
            Vec::new(),
        )
    }

    pub fn read_viewer_data(
        &self,
        generation: u64,
        query: Value,
        text_box: Option<([f64; 4], u16)>,
    ) -> Result<(), Error> {
        self.submit_work(Work::Text(query), None, generation, false, text_box, vec![])
            .map(|_| ())
    }

    pub fn read_djvu(
        &self,
        generation: u64,
        task: Value,
        text_box: Option<([f64; 4], u16)>,
    ) -> Result<(), Error> {
        let work = Work::DjvuText(task);
        self.submit_work(work, None, generation, false, text_box, vec![])
            .map(|_| ())
    }

    pub fn measure(&self, generation: u64, page: u32, picture: Value) -> Result<(), Error> {
        self.submit(Work::Measure(page, picture), None, generation)
    }

    #[cfg(test)]
    pub fn release(&self) -> Result<(), Error> {
        self.submit(Work::Release, None, 0)
    }

    /// Schedules an engine cache release to run once this reader becomes idle,
    /// never cancelling or withdrawing an active conversion or optional base.
    pub fn release_when_idle(&self, force: bool) -> Result<bool, Error> {
        let mut queue = self.reader.queue.lock().unwrap();
        if queue.closed {
            return Err(Error::new("ended", "The document reader stopped"));
        }
        if !queue.request_idle_release(force) {
            return Ok(false);
        }
        drop(queue);
        #[cfg(test)]
        self.reader.release_count.fetch_add(1, Ordering::Relaxed);
        match self.reader.wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(true),
            Err(mpsc::TrySendError::Disconnected(())) => {
                Err(Error::new("ended", "The document reader stopped"))
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let active = {
            let mut queue = self.reader.queue.lock().unwrap();
            queue.withdraw(&self.sender, None, None);
            !queue.active.is_empty()
        };
        if active {
            self.reader.wake_session();
        }
    }
}

impl Interest {
    fn cancel(&self, kind: RequestKind) {
        let _ = self.sender.send(Message {
            kind,
            reply: Ok(Reply::Failed {
                generation: Some(self.generation),
                error: Error::new("cancelled", "The view moved away"),
            }),
            rejected: None,
            text_box: None,
            spans: Vec::new(),
        });
    }
}

/// The pipe checked the raster once. Each interested view has already
/// reserved its own presentation bytes. Move the final copy without cloning.
fn deliver(
    kind: RequestKind,
    views: Vec<Interest>,
    reply: Result<Reply, Error>,
    rejected: Option<String>,
) {
    let mut views = views
        .into_iter()
        .filter(|view| {
            if !view.wanted {
                view.cancel(kind);
            }
            view.wanted
        })
        .peekable();
    let mut original = Some(reply);
    while let Some(view) = views.next() {
        let mut reply = if views.peek().is_some() {
            original.as_ref().unwrap().clone()
        } else {
            original.take().unwrap()
        };
        match &mut reply {
            Ok(Reply::Tile(tile) | Reply::PartialTile(tile)) => tile.generation = view.generation,
            Ok(Reply::DjvuTile(tile)) => tile.generation = view.generation,
            Ok(Reply::Data { generation, .. }) => *generation = view.generation,
            Ok(Reply::Failed { generation, .. }) => *generation = Some(view.generation),
            _ => {}
        }
        let _ = view.sender.send(Message {
            kind,
            reply,
            rejected: rejected.clone(),
            text_box: view.text_box,
            spans: view.spans,
        });
    }
}

fn restart_djvu(session: &mut Session, grant: &Grant, djvu: &DjvuRestart) -> Result<(), Error> {
    recheck_djvu(grant, &djvu.components)?;
    session.restart()?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Error::new(
                "timeout",
                "The restarted DjVu view process did not open",
            ));
        }
        let Some(reply) = session.next(left) else {
            return Err(Error::new(
                "timeout",
                "The restarted DjVu view process did not open",
            ));
        };
        match reply? {
            Reply::DjvuOpened(document) if document.page_count as usize == djvu.page_count => {
                return Ok(());
            }
            Reply::DjvuOpened(_) => {
                return Err(Error::new(
                    "stale-revision",
                    "The DjVu document changed page count on restart",
                ));
            }
            Reply::Opened => continue,
            Reply::Failed { error, .. } => return Err(error),
            _ => continue,
        }
    }
}

fn closed() -> Error {
    Error::new("closed", "Nobody reads this document any more")
}

/// Starts a process for a PDF that is still the file opened, with a few short pauses while the
/// system refuses one.
fn start_again(
    session: &mut Session,
    grant: &Grant,
    queue: &Mutex<Queue>,
    restart_requested: &AtomicBool,
) -> Result<(), Error> {
    let mut pauses = START_PAUSES.iter();
    loop {
        grant.recheck()?;
        // This start is also the one asked for meanwhile.
        restart_requested.store(false, Ordering::Release);
        let Err(error) = session.restart() else {
            return Ok(());
        };
        crate::app_log::error(&format!("The view process could not start: {error}"));
        let Some(pause) = pauses.next() else {
            return Err(error);
        };
        let until = Instant::now() + *pause;
        while Instant::now() < until {
            if queue.lock().unwrap().closed {
                return Err(closed());
            }
            thread::sleep(POLL_STEP);
        }
    }
}

/// No process may go on: ends the old one, which a changed file or a timeout can leave alive, and
/// answers every request with `error`. `ended` says that the worker ends too.
fn stop(session: &mut Session, queue: &Mutex<Queue>, pid: &AtomicU32, error: &Error, ended: bool) {
    session.end();
    let mut guard = queue.lock().unwrap();
    pid.store(0, Ordering::Release);
    guard.closed |= ended;
    guard.release_when_idle = false;
    guard.clean = true;
    let q = &mut *guard;
    for batch in q.active.drain(..).chain(q.pending.drain(..)) {
        deliver(
            batch.demand.work.kind(),
            batch.views,
            Err(error.clone()),
            None,
        );
    }
}

/// Waits for a request, or until one has rested. False once the reader is gone.
fn wait(wake: &mpsc::Receiver<()>, queue: &Mutex<Queue>) -> bool {
    let rested = {
        let guard = queue.lock().unwrap();
        guard.pending.iter().filter_map(|it| it.rests_until).min()
    };
    let Some(rested) = rested else {
        return wake.recv().is_ok();
    };
    let left = rested.saturating_duration_since(Instant::now());
    !matches!(
        wake.recv_timeout(left),
        Err(mpsc::RecvTimeoutError::Disconnected)
    )
}

struct InFlight {
    serial: u64,
    demand: Arc<Demand>,
    started: Instant,
    cancel_sent: Option<Instant>,
}

// Pipeline latency includes waiting behind earlier requests. Sample interest
// before recovery or delivery, and never log while holding the queue lock.
fn record_work(
    pid: &AtomicU32,
    queue: &Mutex<Queue>,
    started: Instant,
    demand: &Demand,
    result: &Result<Reply, Error>,
) {
    let elapsed = started.elapsed();
    if elapsed < Duration::from_millis(100) && !matches!(result, Err(_) | Ok(Reply::Failed { .. }))
    {
        return;
    }
    let wanted = queue
        .lock()
        .unwrap()
        .active
        .front()
        .is_some_and(Batch::wanted);
    crate::app_log::interaction(|| {
        let (task, page) = match &demand.work {
            Work::Pdf(tile, _) if tile.preview => ("preview", tile.page),
            Work::Pdf(tile, _) => ("pdf", tile.page),
            Work::Prepare(page, _) => ("prepare", *page),
            Work::Djvu { preview: true } => {
                ("preview", demand.key.as_ref().map_or(0, |key| key.page))
            }
            Work::Djvu { .. } => ("djvu", demand.key.as_ref().map_or(0, |key| key.page)),
            Work::Text(_) => ("text", 0),
            Work::DjvuText(_) => ("djvu_text", 0),
            Work::Measure(page, _) => ("measure", *page),
            Work::Release => ("release", 0),
        };
        let outcome = match result {
            Err(error) if error.code == "cancelled" => "cancelled",
            Err(error) if error.code == "timeout" => "timeout",
            Err(_) => "error",
            Ok(Reply::Failed { error, .. }) if error.code == "cancelled" => "cancelled",
            Ok(Reply::Failed { .. }) => "failed",
            Ok(Reply::Released) => "ready",
            Ok(_) if !wanted => "discarded",
            Ok(_) => "ready",
        };
        crate::app_log::Event::EngineWork {
            engine: pid.load(Ordering::Relaxed),
            task,
            page,
            elapsed_ms: elapsed.as_millis() as u64,
            wanted,
            outcome,
        }
    });
}

fn can_pipeline(demand: &Demand, session: &Session) -> bool {
    match &demand.work {
        Work::Djvu { .. } | Work::Prepare(..) => true,
        Work::Pdf(_, appearances) => {
            appearances.is_empty() && session.rejected_appearance().is_none()
        }
        _ => false,
    }
}

fn send_pipelined_tile(session: &mut Session, demand: &Demand, serial: u64) -> Result<(), Error> {
    match &demand.work {
        Work::Pdf(tile, _) => session.render_pipelined(TileRequest {
            generation: serial,
            slice: tile.slice.clone(),
            ..*tile
        }),
        Work::Prepare(page, slice) => session.prepare_pipelined(serial, *page, slice.clone()),
        Work::Djvu { .. } => session
            .render_djvu_pipelined(viewport_djvu::request(demand.key.as_ref().unwrap(), serial)),
        _ => Err(Error::new("protocol", "non-pipelined work")),
    }
}

fn reply_matches(demand: &Demand, serial: u64, reply: &Reply) -> bool {
    match (&demand.work, reply) {
        (_, Reply::Failed { .. }) | (Work::Release, Reply::Released) => true,
        (
            Work::Text(_) | Work::DjvuText(_) | Work::Prepare(..) | Work::Measure(..),
            Reply::Data { generation, .. },
        ) => *generation == serial,
        (Work::Pdf(tile, _), Reply::Tile(answer) | Reply::PartialTile(answer)) => {
            answer.generation == serial
                && (answer.width, answer.height) == (tile.width, tile.height)
        }
        (Work::Djvu { .. }, Reply::DjvuTile(answer)) => {
            answer.generation == serial
                && demand
                    .key
                    .as_ref()
                    .is_some_and(|key| key.rect == answer.rect)
        }
        _ => false,
    }
}

/// Maximum pipelined tile requests the shared reader keeps in flight on one
/// view process: viewport tiles cap at 2 while the separate thumbnail lane
/// pipelines up to 1/2/4 renders by tier (B1, B4 SB-T4).
const PIPELINE_DEPTH: usize = 4;

fn run(
    mut session: Session,
    grant: &Grant,
    djvu_restart: Option<DjvuRestart>,
    queue: &Mutex<Queue>,
    wake: mpsc::Receiver<()>,
    pid: &AtomicU32,
    restart_requested: &AtomicBool,
) {
    let max_in_flight = PIPELINE_DEPTH;
    let mut serial = 0u64;
    let mut in_flight: VecDeque<InFlight> = VecDeque::new();
    // Whether the last start gave a process.
    let mut running = true;
    // Ends the process that failed with `error` and starts another where that is safe.
    let replace = |session: &mut Session, error: &Error| match &djvu_restart {
        _ if error.code == "closed" => Err(error.clone()),
        None => start_again(session, grant, queue, restart_requested),
        // Cancel an abandoned DjVu decode like a PDF one after
        // re-verifying the index and every sibling witness (V-R17).
        Some(djvu) if error.code == "cancelled" => {
            restart_djvu(session, grant, djvu).map_err(|_| error.clone())
        }
        Some(_) => Err(error.clone()),
    };
    let publish_restart = |session: &Session| {
        let engine = session.process_id().unwrap_or_default();
        let previous_engine = pid.swap(engine, Ordering::Release);
        crate::app_log::interaction(|| crate::app_log::Event::EngineRestart {
            engine,
            previous_engine,
        });
    };
    let ends = |error: &Error| djvu_restart.is_some() || error.code == "closed";
    while wait(&wake, queue) {
        loop {
            if !running {
                {
                    let mut guard = queue.lock().unwrap();
                    guard.release_when_idle = false;
                    guard.clean = true;
                }
                let asked = restart_requested.swap(false, Ordering::AcqRel);
                if !asked && queue.lock().unwrap().pending.is_empty() {
                    break;
                }
                if let Err(error) = start_again(&mut session, grant, queue, restart_requested) {
                    stop(&mut session, queue, pid, &error, ends(&error));
                    if ends(&error) {
                        return;
                    }
                    break;
                }
                running = true;
                publish_restart(&session);
            }
            // Only a file that is still the one opened can be opened again.
            // Otherwise the running process and what it drew stay.
            if restart_requested.swap(false, Ordering::AcqRel)
                && match &djvu_restart {
                    None => grant.recheck(),
                    Some(djvu) => recheck_djvu(grant, &djvu.components),
                }
                .is_ok()
            {
                let restarted = match &djvu_restart {
                    None => start_again(&mut session, grant, queue, restart_requested),
                    Some(djvu) => restart_djvu(&mut session, grant, djvu),
                };
                in_flight.clear();
                if let Err(error) = restarted {
                    stop(&mut session, queue, pid, &error, ends(&error));
                    if ends(&error) {
                        return;
                    }
                    running = false;
                    break;
                }
                publish_restart(&session);
                queue.lock().unwrap().requeue_active();
            }
            // Fill the pipeline with eligible tile requests up to max_in_flight.
            let mut send_error: Option<Error> = None;
            while in_flight.len() < max_in_flight {
                let next_demand = {
                    let mut guard = queue.lock().unwrap();
                    // A request that lost a process goes alone, so the next loss is its own.
                    // Do not pipeline thumbnails behind already in-flight work: if the user
                    // navigates before the current request finishes, still-wanted previews
                    // already on the engine pipe would hold the engine ahead of the new page.
                    let eligible = guard.ready().is_some_and(|index| {
                        let batch = &guard.pending[index];
                        batch.failures == 0
                            && can_pipeline(&batch.demand, &session)
                            && (in_flight.is_empty() || !batch.demand.is_preview())
                    });
                    if max_in_flight > 1 && eligible {
                        guard.next()
                    } else {
                        None
                    }
                };
                let Some(demand) = next_demand else { break };
                serial += 1;
                if let Err(error) = send_pipelined_tile(&mut session, &demand, serial) {
                    send_error = Some(error);
                    in_flight.push_back(InFlight {
                        serial,
                        demand,
                        started: Instant::now(),
                        cancel_sent: None,
                    });
                    break;
                }
                in_flight.push_back(InFlight {
                    serial,
                    demand,
                    started: Instant::now(),
                    cancel_sent: None,
                });
            }

            if !in_flight.is_empty() {
                let front_serial = in_flight.front().unwrap().serial;
                session.set_generation_floor(front_serial);
                let result = if let Some(error) = send_error {
                    Err(error)
                } else {
                    wait_pipelined(&mut session, &mut in_flight, queue)
                };
                if crate::app_log::interactions_enabled() {
                    let front = in_flight.front().unwrap();
                    record_work(pid, queue, front.started, &front.demand, &result);
                }
                let mut result = result;
                if let (Some(djvu), Ok(Reply::DjvuTile(tile))) = (&djvu_restart, &mut result) {
                    tile.counters.epoch = djvu.epoch;
                }
                if let Err(error) = &result {
                    let error = error.clone();
                    if let Err(error) = replace(&mut session, &error) {
                        in_flight.clear();
                        stop(&mut session, queue, pid, &error, ends(&error));
                        if ends(&error) {
                            return;
                        }
                        running = false;
                        break;
                    }
                    publish_restart(&session);
                    let _ = in_flight.pop_front();
                    let (front_batch, rest) = {
                        let mut guard = queue.lock().unwrap();
                        let front = guard.active.pop_front().unwrap();
                        let rest: Vec<Batch> = guard.active.drain(..).collect();
                        (front, rest)
                    };
                    in_flight.clear();
                    // Re-queue still-wanted pipelined entries onto the fresh session.
                    let mut guard = queue.lock().unwrap();
                    if error.code == "cancelled" && !front_batch.wanted() {
                        deliver(
                            front_batch.demand.work.kind(),
                            front_batch.views,
                            result,
                            None,
                        );
                    } else {
                        guard.lost_process(front_batch, &error);
                    }
                    for batch in rest.into_iter().rev() {
                        if batch.wanted() {
                            guard.pending.push_front(batch);
                        } else {
                            deliver(
                                batch.demand.work.kind(),
                                batch.views,
                                Err(error.clone()),
                                None,
                            );
                        }
                    }
                    continue;
                }
                let _ = in_flight.pop_front();
                let batch = queue.lock().unwrap().active.pop_front().unwrap();
                deliver(batch.demand.work.kind(), batch.views, result, None);
                continue;
            }

            // Single-request serialized path (in_flight == 1, text reads, appearances, release).
            let Some(demand) = queue.lock().unwrap().next_or_idle_release() else {
                break;
            };
            serial += 1;
            let started = crate::app_log::interactions_enabled().then(Instant::now);
            let mut result = execute(&mut session, &demand, serial, queue);
            if let Some(started) = started {
                record_work(pid, queue, started, &demand, &result);
            }
            if let (Some(djvu), Ok(Reply::DjvuTile(tile))) = (&djvu_restart, &mut result) {
                tile.counters.epoch = djvu.epoch;
            }
            let rejected = session.rejected_appearance().map(str::to_owned);
            if let Err(error) = &result {
                if let Err(error) = replace(&mut session, error) {
                    stop(&mut session, queue, pid, &error, ends(&error));
                    if ends(&error) {
                        return;
                    }
                    running = false;
                    break;
                }
                publish_restart(&session);
            }
            let mut guard = queue.lock().unwrap();
            let batch = guard.active.pop_front().unwrap();
            guard.answer(batch, result, rejected);
        }
    }
    let _ = session.close();
}

/// Collects serials from `in_flight` that can safely be cancelled via the
/// engine's cumulative `Cancel { generation }` command (R04.3): only the
/// contiguous unwanted prefix is eligible, stopping at the first still-wanted
/// slot so an earlier wanted decode is never cancelled.
fn pipelined_cancel_serials(in_flight: &mut VecDeque<InFlight>, queue: &Queue) -> Vec<u64> {
    let mut serials = Vec::new();
    for (index, item) in in_flight.iter_mut().enumerate() {
        let unwanted = queue.active.get(index).is_none_or(|batch| !batch.wanted());
        if !unwanted {
            break;
        }
        if item.cancel_sent.is_none() {
            serials.push(item.serial);
            item.cancel_sent = Some(Instant::now());
        }
    }
    serials
}

fn wait_pipelined(
    session: &mut Session,
    in_flight: &mut VecDeque<InFlight>,
    queue: &Mutex<Queue>,
) -> Result<Reply, Error> {
    let handle_reply = |in_flight: &VecDeque<InFlight>,
                        result: Result<Reply, Error>|
     -> Result<Option<Reply>, Error> {
        match result? {
            Reply::Opened | Reply::DjvuOpened(_) | Reply::Released => Ok(None),
            answer => {
                let front = in_flight.front().expect("non-empty pipeline");
                if reply_matches(&front.demand, front.serial, &answer) {
                    Ok(Some(answer))
                } else {
                    Err(Error::new(
                        "protocol",
                        "The engine answered a different request",
                    ))
                }
            }
        }
    };
    loop {
        if let Some(result) = session.try_next() {
            if let Some(answer) = handle_reply(in_flight, result)? {
                return Ok(answer);
            }
            continue;
        }
        let (to_cancel, drain) = {
            let guard = queue.lock().unwrap();
            if guard.closed {
                return Err(closed());
            }
            let front = in_flight.front().expect("non-empty pipeline");
            let drain = guard.cancel_drain(&front.demand);
            (pipelined_cancel_serials(in_flight, &guard), drain)
        };
        for serial in to_cancel {
            let _ = session.cancel(serial);
        }
        let front = in_flight.front().expect("non-empty pipeline");
        let mut wait = match TIMEOUT.checked_sub(front.started.elapsed()) {
            Some(left) if !left.is_zero() => left,
            _ => return Err(Error::new("timeout", "The view process did not answer")),
        };
        if let Some(sent_at) = front.cancel_sent {
            let elapsed = sent_at.elapsed();
            if elapsed >= drain {
                return Err(Error::new("cancelled", "No view still needs this decode"));
            }
            wait = wait.min(drain - elapsed);
        }
        if let Some(result) = session.next_or_wake(wait)
            && let Some(answer) = handle_reply(in_flight, result)?
        {
            return Ok(answer);
        }
    }
}

/// Wait only while an operation is outstanding. Give an unwanted PDF or DjVu
/// tile decode a brief chance to drain after sending `Cancel`, then restart
/// before returning its reservation (V-R05, V-R17).
fn execute(
    session: &mut Session,
    demand: &Demand,
    serial: u64,
    queue: &Mutex<Queue>,
) -> Result<Reply, Error> {
    let deadline = Instant::now() + TIMEOUT;
    let cancellable = matches!(demand.work, Work::Pdf(..) | Work::Djvu { .. });
    let mut cancel_sent: Option<Instant> = None;
    let handle_reply = |result: Result<Reply, Error>| -> Result<Option<Reply>, Error> {
        match result? {
            Reply::Opened | Reply::DjvuOpened(_) => Ok(None),
            Reply::Released if !matches!(demand.work, Work::Release) => Ok(None),
            answer => Ok(Some(answer)),
        }
    };
    let mut next = |session: &mut Session| loop {
        if let Some(result) = session.try_next() {
            if let Some(answer) = handle_reply(result)? {
                return Ok(answer);
            }
            continue;
        }
        let (is_closed, drain) = {
            let guard = queue.lock().unwrap();
            let drain = if cancellable && guard.active.front().is_none_or(|batch| !batch.wanted()) {
                Some(guard.cancel_drain(demand))
            } else {
                None
            };
            (guard.closed, drain)
        };
        if is_closed {
            return Err(closed());
        }
        let mut wait = match deadline.checked_duration_since(Instant::now()) {
            Some(left) if !left.is_zero() => left,
            _ => return Err(Error::new("timeout", "The view process did not answer")),
        };
        if let Some(drain) = drain {
            let sent_at = *cancel_sent.get_or_insert_with(|| {
                let _ = session.cancel(serial);
                Instant::now()
            });
            let elapsed = sent_at.elapsed();
            if elapsed >= drain {
                return Err(Error::new("cancelled", "No view still needs this decode"));
            }
            wait = wait.min(drain - elapsed);
        }
        if let Some(result) = session.next_or_wake(wait)
            && let Some(answer) = handle_reply(result)?
        {
            return Ok(answer);
        }
    };
    match &demand.work {
        Work::Pdf(tile, appearances) => {
            let previews: Vec<(&str, &str)> = appearances
                .iter()
                .map(|a| (a.digest.as_str(), a.document.as_str()))
                .collect();
            while !session.prepare_appearances(&previews)? {
                if session.rejected_appearance().is_some() {
                    return Ok(Reply::Failed {
                        generation: Some(serial),
                        error: Error::new("preview", "The preview was rejected"),
                    });
                }
                match next(session)? {
                    Reply::Interned(_) => {}
                    failed @ Reply::Failed { .. } => return Ok(failed),
                    _ => return Err(Error::new("protocol", "Expected a preview acknowledgement")),
                }
            }
            session.render(TileRequest {
                generation: serial,
                slice: tile.slice.clone(),
                ..*tile
            })?;
        }
        Work::Djvu { .. } => {
            session.render_djvu(viewport_djvu::request(demand.key.as_ref().unwrap(), serial))?
        }
        Work::Prepare(page, slice) => session.prepare_pipelined(serial, *page, slice.clone())?,
        Work::Text(query) => session.read_viewer_data(serial, query.clone())?,
        Work::DjvuText(task) => session.read_djvu(serial, task.clone())?,
        Work::Measure(_, picture) => session.measure(serial, picture.clone())?,
        Work::Release => session.release()?,
    }
    let reply = next(session)?;
    if reply_matches(demand, serial, &reply) {
        Ok(reply)
    } else {
        Err(Error::new(
            "protocol",
            "The engine answered a different request",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::Tile,
        ledger::{Ledger, Policy},
        tiles::{Delivery, Tiles},
    };
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    fn key(document: u64) -> TileKey {
        TileKey {
            document,
            revision: "one".into(),
            exact_placement: false,
            appearance: 1,
            page: 3,
            rotation: 0,
            scale: 1.0_f64.to_bits(),
            raster: (612, 792),
            rect: [0, 0, 1, 1],
        }
    }

    fn demand() -> Demand {
        Demand {
            optional_base: false,
            work: Work::Pdf(
                TileRequest {
                    generation: 0,
                    page: 3,
                    matrix: [1., 0., 0., 1., 0., 0.],
                    width: 1,
                    height: 1,
                    exact_placement: false,
                    exact_scans: false,
                    preview: false,
                    view: None,
                    opaque: true,
                    slice: json!({"intent":"display"}),
                },
                Vec::new(),
            ),
            key: Some(key(0)),
        }
    }

    fn interest(generation: u64) -> (Interest, mpsc::Receiver<Message>) {
        let (sender, receiver) = mpsc::channel();
        (
            Interest {
                sender: Arc::new(sender),
                generation,
                wanted: true,
                text_box: None,
                spans: Vec::new(),
            },
            receiver,
        )
    }

    fn raster() -> Result<Reply, Error> {
        Ok(Reply::Tile(Tile {
            generation: 104,
            width: 1,
            height: 1,
            reused: false,
            fonts: None,
            pixels: vec![55, 44, 33, 255],
        }))
    }

    #[test]
    fn closing_the_first_subscriber_does_not_cancel_the_second() {
        let mut queue = Queue::default();
        let (a, first) = interest(10);
        let (b, second) = interest(3);
        let address = a.sender.clone();
        queue.submit(demand(), a);
        queue.next().unwrap();
        queue.submit(demand(), b);
        assert!(queue.pending.is_empty());
        drop(first);
        queue.withdraw(&address, None, None);
        let batch = queue.active.pop_front().unwrap();
        assert!(batch.wanted());
        deliver(batch.demand.work.kind(), batch.views, raster(), None);
        let Reply::Tile(answer) = second.try_recv().unwrap().reply.unwrap() else {
            panic!()
        };
        assert_eq!(answer.generation, 3);
        assert_eq!(answer.pixels, [55, 44, 33, 255]);
        assert!(second.try_recv().is_err());
    }

    /// A row is drawn as one picture, but each of its cells is wanted or left on its own.
    #[test]
    fn a_row_read_ahead_is_one_request_that_fills_its_cells() {
        let cell = |document, x, width| TileKey {
            raster: (3, 1),
            rect: [x, 0, width, 1],
            ..key(document)
        };
        let ask = || {
            let mut ask = demand();
            ask.key = Some(cell(0, 0, 3));
            ask
        };
        let mut ledger = Ledger::new(Policy {
            read_ahead: true,
            read_ahead_pages: 1,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u8>::default();
        let visible = TileKey { page: 2, ..key(1) };
        let row = [0, 1, 2].map(|x| cell(1, x, 1));
        tiles.plan_ahead(vec![visible.clone()], row.to_vec(), &mut ledger);
        assert_eq!(tiles.next_request(1, &ledger), Some(visible.clone()));
        tiles.delivered(1, true, &mut ledger);
        tiles.uploaded(&visible, 0, &mut ledger);
        let first = tiles.next_ahead_request(2, &ledger).unwrap();
        assert_eq!(tiles.take_row(first), cell(1, 0, 3));
        assert_eq!(tiles.in_flight_len(), 1);

        let mut queue = Queue::default();
        let (mut view, replies) = interest(2);
        view.spans = tiles.spans(2);
        let sender = view.sender.clone();
        queue.submit(ask(), view);
        // Another pane waits for the same row.
        let (mut other, other_replies) = interest(7);
        other.spans = tiles.spans(2);
        queue.submit(ask(), other);
        assert_eq!(queue.pending.len(), 1);
        queue.next().unwrap();

        // The middle cell is no longer wanted here.
        let rest = vec![row[0].clone(), row[2].clone()];
        tiles.plan_ahead(vec![visible], rest, &mut ledger);
        queue.withdraw(&sender, Some(&tiles.reader_plan()), None);
        let batch = queue.active.pop_front().unwrap();
        assert!(batch.views.iter().all(|view| view.wanted));
        let picture = Reply::Tile(Tile {
            generation: 9,
            width: 3,
            height: 1,
            reused: false,
            fonts: None,
            pixels: [[1; 4], [2; 4], [3; 4]].concat(),
        });
        deliver(batch.demand.work.kind(), batch.views, Ok(picture), None);
        let cells = |replies: &mpsc::Receiver<Message>| {
            let message = replies.try_recv().unwrap();
            Message::cells(message.reply, &message.spans)
                .into_iter()
                .map(|reply| match reply {
                    Ok(Reply::Tile(tile)) => (tile.generation, tile.width, tile.pixels),
                    _ => panic!(),
                })
                .collect::<Vec<_>>()
        };
        let row_of = |view| [1, 2, 3].map(|colour| (view, 1, vec![colour; 4]));
        assert_eq!(cells(&other_replies), row_of(7));
        let mine = cells(&replies);
        assert_eq!(mine, row_of(2));
        let filled: Vec<_> = mine
            .iter()
            .map(|_| tiles.delivered(2, true, &mut ledger))
            .collect();
        assert_eq!(
            filled,
            [
                Delivery::Ready(row[0].clone()),
                Delivery::Stale,
                Delivery::Ready(row[2].clone()),
            ]
        );
        assert_eq!(tiles.in_flight_len(), 0);
        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn last_departure_cancels_once_and_reserves_a_fresh_request_on_return() {
        let mut queue = Queue::default();
        let mut ledger = Ledger::new(Policy::CONSTRAINED);
        let mut receivers = vec![];
        for local in [4, 15] {
            let mut tiles = Tiles::<()>::default();
            tiles.plan(vec![key(local)], &mut ledger);
            let tile = tiles.next_request(local, &ledger).unwrap();
            let (view, receiver) = interest(local);
            receivers.push((view.sender.clone(), receiver, tiles, local));
            queue.submit(demand(), view);
            assert!(asks_for(&key(0), &tile));
        }
        assert_eq!(queue.pending.len(), 1);
        queue.next().unwrap();
        for (sender, _, _, local) in &receivers {
            queue.withdraw(sender, Some(&[key(*local)]), None);
        }
        assert!(queue.active.front().unwrap().wanted());
        for (sender, rx, tiles, _) in &mut receivers {
            tiles.plan(vec![], &mut ledger);
            queue.withdraw(sender, Some(&[]), None);
            queue.withdraw(sender, Some(&[]), None);
            assert!(rx.try_recv().is_err());
        }
        assert_eq!(ledger.leases(), 2);
        assert!(!queue.active.front().unwrap().wanted());
        let (later, returned) = interest(16);
        queue.submit(demand(), later);
        assert_eq!(queue.pending.len(), 1);
        let batch = queue.active.pop_front().unwrap();
        deliver(batch.demand.work.kind(), batch.views, raster(), None);
        for (_, rx, mut tiles, local) in receivers {
            let Reply::Failed {
                generation: Some(generation),
                error,
            } = rx.try_recv().unwrap().reply.unwrap()
            else {
                panic!()
            };
            assert_eq!(generation, local);
            assert_eq!(error.code, "cancelled");
            assert_eq!(
                tiles.delivered(generation, false, &mut ledger),
                Delivery::Stale
            );
            assert!(rx.try_recv().is_err());
        }
        assert!(ledger.is_empty());
        assert!(returned.try_recv().is_err());
        queue.next().unwrap();
        let batch = queue.active.pop_front().unwrap();
        deliver(batch.demand.work.kind(), batch.views, raster(), None);
        assert!(matches!(
            returned.try_recv().unwrap().reply,
            Ok(Reply::Tile(Tile { generation: 16, .. }))
        ));
    }

    #[test]
    fn revisions_transforms_and_exact_edit_payloads_stay_separate() {
        let original = demand();
        let mut other = demand();
        other.key.as_mut().unwrap().revision = "two".into();
        assert!(!original.shared_with(&other));
        let mut other = demand();
        other.key.as_mut().unwrap().rotation = 90;
        assert!(!original.shared_with(&other));
        let mut edited = demand();
        let Work::Pdf(tile, _) = &mut edited.work else {
            panic!()
        };
        tile.slice["edit"] = json!(12);
        assert!(!original.shared_with(&edited));
        let mut queue = Queue::default();
        let (a, _) = interest(1);
        let (b, second) = interest(2);
        let sender = b.sender.clone();
        queue.submit(original, a);
        queue.submit(edited, b);
        assert_eq!(queue.pending.len(), 2);
        queue.withdraw(&sender, Some(&[]), None);
        assert_eq!(queue.pending.len(), 1);
        assert!(matches!(
            second.try_recv().unwrap().reply,
            Ok(Reply::Failed {
                generation: Some(2),
                ..
            })
        ));
    }

    #[test]
    fn recheck_djvu_accepts_unchanged_siblings_and_refuses_mutated_ones() {
        let dir =
            std::env::temp_dir().join(format!("evb-reader-djvu-recheck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let index = dir.join("index.djvu");
        let sibling = dir.join("page1.djvu");
        std::fs::write(&index, b"AT&TFORMindex").unwrap();
        std::fs::write(&sibling, b"AT&TFORMpage1").unwrap();
        let grant = Grant::acquire(index).unwrap();
        let fact = crate::store::witness::path_fact(&sibling)
            .unwrap()
            .expect("sibling fact");
        let components = vec![(
            crate::engine::ComponentGrant {
                name: "page1.djvu".into(),
                path: sibling.clone(),
            },
            fact,
        )];
        recheck_djvu(&grant, &components).expect("unchanged sibling must pass");
        std::fs::write(&sibling, b"AT&TFORMpage1-mutated").unwrap();
        let error = recheck_djvu(&grant, &components).unwrap_err();
        assert_eq!(error.code, "stale-revision");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restart_asks_again_in_order_and_answers_every_abandoned_request() {
        let mut queue = Queue::default();
        let (first, _first) = interest(1);
        let (gone, gone_replies) = interest(2);
        let (last, _last) = interest(3);
        let gone_view = gone.sender.clone();
        for (page, view) in [(1, first), (2, gone), (3, last)] {
            let mut demand = demand();
            demand.key.as_mut().unwrap().page = page;
            queue.submit(demand, view);
            queue.next();
        }
        queue.withdraw(&gone_view, None, None);
        queue.requeue_active();
        assert!(queue.active.is_empty());
        let pages: Vec<u32> = queue
            .pending
            .iter()
            .map(|batch| batch.demand.key.as_ref().unwrap().page)
            .collect();
        assert_eq!(pages, [1, 3]);
        // Its view holds the tile's memory until this answer.
        assert!(gone_replies.try_recv().is_ok());
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_restart_draws_the_same_page_and_spares_the_reader_of_a_changed_file() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/release/packaged-core-smoke.pdf");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart.pdf");
        std::fs::copy(fixture, &path).unwrap();
        let opened =
            crate::viewport::Opened::open(path.clone(), None, Readers::default(), None).unwrap();
        let reader = opened.reader.clone();
        let (client, replies) = reader.subscribe();
        let request = |generation| {
            let mut key = key(1);
            (key.page, key.rect) = (1, [0, 0, 612, 792]);
            let Work::Pdf(tile, _) = demand().work else {
                unreachable!()
            };
            let tile = TileRequest {
                generation,
                page: 1,
                width: 612,
                height: 792,
                ..tile
            };
            client.render(key, tile, vec![], vec![]).unwrap();
            replies.recv_timeout(Duration::from_secs(30)).unwrap()
        };
        let draw = |generation| match request(generation).reply.unwrap() {
            Reply::Tile(tile) => tile.pixels,
            other => panic!("expected the page, got {other:?}"),
        };
        let before = draw(1);
        let first = reader.pid();
        reader.restart();
        assert!(
            before == draw(2),
            "the page looks different after a restart"
        );
        let second = reader.pid();
        assert_ne!(first, second);

        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, b"% changed"))
            .unwrap();
        reader.restart();
        // Round-trip a non-rendering Release so the worker handles the refused
        // restart before we check the kept engine PID.
        client.release().unwrap();
        let Ok(Reply::Released) = replies.recv_timeout(Duration::from_secs(30)).unwrap().reply
        else {
            panic!("expected Released after refused restart");
        };
        assert_eq!(reader.pid(), second);
        let Ok(Reply::Failed { error, .. }) = request(3).reply else {
            panic!("expected stale-revision on a fresh render of a changed file");
        };
        assert_eq!(error.code, "stale-revision");
        assert_eq!(reader.pid(), second);
    }

    /// Page 1 as `reader` draws it.
    fn first_page(reader: &Arc<Reader>) -> Vec<u8> {
        let (client, replies) = reader.subscribe();
        let mut key = key(1);
        (key.page, key.rect) = (1, [0, 0, 612, 792]);
        let Work::Pdf(tile, _) = demand().work else {
            unreachable!()
        };
        let tile = TileRequest {
            generation: 1,
            page: 1,
            width: 612,
            height: 792,
            ..tile
        };
        client.render(key, tile, vec![], vec![]).unwrap();
        let message = replies.recv_timeout(Duration::from_secs(30)).unwrap();
        let Reply::Tile(tile) = message.reply.unwrap() else {
            panic!("expected the page")
        };
        tile.pixels.to_vec()
    }

    /// One page, filled with `color`. Every colour of the same length gives a file of the same length.
    fn colored(color: &str) -> Vec<u8> {
        let fill = format!("{color} rg 0 0 612 792 re f");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{fill}\nendstream", fill.len()),
        ];
        let mut pdf = "%PDF-1.7\n".to_owned();
        let mut table = "xref\n0 5\n0000000000 65535 f \n".to_owned();
        for (index, object) in objects.iter().enumerate() {
            table += &format!("{:010} 00000 n \n", pdf.len());
            pdf += &format!("{} 0 obj\n{object}\nendobj\n", index + 1);
        }
        let at = pdf.len();
        pdf += &table;
        pdf += &format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{at}\n%%EOF\n");
        pdf.into_bytes()
    }

    #[test]
    fn reopen_proof_counts_whole_reads_on_takeover() {
        use crate::store::drill::testing;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("takeover.pdf");
        let bytes = colored("1 0 0");
        std::fs::write(&path, &bytes).unwrap();
        for weak in [false, true] {
            testing::let_time_pass();
            if weak {
                testing::no_file_ids();
            }
            let readers = Readers::default();
            let held = readers.inert_pdf_pages(path.clone(), Vec::new());
            testing::take_read();
            let grant = Grant::acquire(path.clone()).unwrap();
            let lasting = grant.lasting;
            let found = readers.find(&grant, &held.revision);
            let read = testing::take_read();
            testing::clear();
            assert_eq!(
                found.is_some_and(|reader| Arc::ptr_eq(&held.reader, &reader)),
                lasting
            );
            assert_eq!(read, 0);
        }
    }

    #[test]
    fn reopen_proof_rejects_a_write_after_the_comparison() {
        use crate::store::drill::testing;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("after-check.pdf");
        std::fs::write(&path, colored("1 0 0")).unwrap();
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        let readers = Readers::default();
        let held = readers.inert_pdf_pages(path.clone(), Vec::new());
        let grant = Grant::acquire(path.clone()).unwrap();
        std::fs::write(&path, colored("0 0 1")).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        testing::stop_clock();
        let result = crate::application::open_queued(Ok(grant), readers, None);
        testing::clear();
        assert!(!result.is_ok_and(|opened| Arc::ptr_eq(&held.reader, &opened.reader)));
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn explicit_reopen_draws_a_fresh_tile_after_touch(cx: &mut gpui::TestAppContext) {
        use crate::workspace::session;
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("touch.pdf");
        std::fs::write(&path, colored("1 0 0")).unwrap();
        let readers = cx.update(|cx| {
            session::tests::test_session(cx);
            cx.global::<session::Session>().readers.clone()
        });
        let show = |cx: &mut gpui::TestAppContext| {
            let opened = crate::application::open_queued(
                Grant::acquire(path.clone()),
                readers.clone(),
                None,
            )
            .map_err(|e| e.error)
            .unwrap();
            cx.update(|cx| session::present(opened, false, cx));
            cx.run_until_parked();
            cx.read(|cx| {
                let w = session::workspaces(cx)[0].read(cx).unwrap();
                let v = w.active_viewer().unwrap().read(cx);
                (
                    v.shared().unwrap().clone(),
                    v.document.as_ref().unwrap().reader.clone(),
                )
            })
        };
        let (owner, old) = show(cx);
        let edits = cx.read(|cx| owner.read(cx).edits.clone().unwrap());
        edits.remember_content(4096);
        let expected = first_page(&old);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        let (current, reader) = show(cx);
        assert_eq!(owner, current);
        assert!(first_page(&reader) == expected);
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn reopen_proof_cannot_give_a_transient_reader_the_original_history(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::session;
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coarse.pdf");
        let readers = cx.update(|cx| {
            session::tests::test_session(cx);
            cx.global::<session::Session>().readers.clone()
        });
        let put = |color| {
            std::fs::write(&path, colored(color)).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
                .unwrap();
        };
        let open = || {
            crate::application::open_queued(Grant::acquire(path.clone()), readers.clone(), None)
                .map_err(|e| e.error)
                .unwrap()
        };
        let show = |opened, cx: &mut gpui::TestAppContext| {
            cx.update(|cx| session::present(opened, false, cx));
            cx.run_until_parked();
            cx.read(|cx| {
                let w = session::workspaces(cx)[0].read(cx).unwrap();
                let v = w.active_viewer().unwrap().read(cx);
                (
                    v.shared().unwrap().clone(),
                    v.document.as_ref().unwrap().reader.clone(),
                )
            })
        };
        crate::store::drill::testing::no_file_ids();
        crate::store::drill::testing::stop_clock();
        put("1 0 0");
        let (owner, old) = show(open(), cx);
        cx.read(|cx| {
            owner
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .remember_content(4096)
        });
        let expected = first_page(&old);
        put("0 0 1");
        let other = open();
        assert!(first_page(&other.reader) != expected);
        let transient = other.reader.clone();
        put("1 0 0");
        let (current, reader) = show(other, cx);
        crate::store::drill::testing::clear();
        assert!(!Arc::ptr_eq(&transient, &reader));
        assert_eq!(owner, current);
        assert!(first_page(&reader) == expected);
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn explicit_reopen_draws_new_bytes_at_the_same_size_and_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("revised.pdf");
        let readers = Readers::default();
        use crate::store::drill::testing;
        testing::no_file_ids();
        testing::stop_clock();
        let put = |color| {
            std::fs::write(&path, colored(color)).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
                .unwrap();
        };
        put("1 0 0");
        let red =
            crate::application::open_queued(Grant::acquire(path.clone()), readers.clone(), None)
                .map_err(|e| e.error)
                .unwrap();
        let pixels = first_page(&red.reader);
        let next = Grant::acquire(path.clone()).unwrap();
        put("0 0 1");
        let blue = crate::application::open_queued(Ok(next), readers, None)
            .map_err(|e| e.error)
            .unwrap();
        testing::clear();
        assert!(first_page(&blue.reader) != pixels);
    }

    /// Extract can write over a PDF that is open. On a share without file ids the new file then has the name,
    /// the size and the time of the old one, but its reader shows the new pages.
    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_draws_the_new_pages_of_a_file_written_over_an_open_one() {
        use crate::store::{drill, witness};
        drill::testing::no_file_ids();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pages.pdf");
        let time = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let put = |bytes: &[u8]| {
            let staged = dir.path().join("staged.pdf");
            std::fs::write(&staged, bytes).unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(&staged);
            file.and_then(|file| file.set_modified(time)).unwrap();
            std::fs::rename(&staged, &path).unwrap();
            witness::path_fact(&path).unwrap()
        };
        let open = |readers: &Readers, written: Option<&str>| {
            let mut grant = Grant::acquire(path.clone()).unwrap();
            if let Some(content) = written {
                grant = grant.just_written(content);
            }
            crate::viewport::Opened::from_grant(grant, None, readers.clone(), None).unwrap()
        };
        let (red, blue) = (colored("1 0 0"), colored("0 0 1"));
        let readers = Readers::default();
        let before = put(&blue);
        let content = witness::content_of_path(&path, blue.len() as u64).unwrap();
        assert_eq!(put(&red), before, "the metadata tells them apart");
        let old = open(&readers, None);
        // Another file had the name for the moment between the check of the bytes and the open.
        let wrong = open(&readers, Some(&content));
        let red = first_page(&old.reader);
        assert!(red == first_page(&wrong.reader));
        assert_eq!(put(&blue), before);

        let new = open(&readers, Some(&content));
        let blue = first_page(&new.reader);
        assert!(blue != red, "the new file shows the old pages");
        assert!(blue == first_page(&open(&Readers::default(), None).reader));
        // Stamps that prove nothing never share a reader, and the old tab keeps its pages.
        let next = open(&readers, None);
        assert!(!Arc::ptr_eq(&next.reader, &new.reader));
        assert!(blue == first_page(&next.reader));
        assert!(red == first_page(&old.reader));
        drill::testing::clear();
    }

    /// A reader of `path` whose session refuses its next `refused` starts.
    fn refusing(
        path: &std::path::Path,
        mut session: Session,
        refused: usize,
    ) -> (Arc<Reader>, Arc<AtomicUsize>) {
        let left = Arc::new(AtomicUsize::new(refused));
        session.refuse_starts(left.clone());
        let grant = Grant::acquire(path.to_path_buf()).unwrap();
        let reader = Readers::default()
            .register(
                grant,
                "one".into(),
                Vec::new(),
                Arc::from([]),
                None,
                None,
                session,
                None,
            )
            .unwrap();
        (reader, left)
    }

    const TRIES: usize = START_PAUSES.len() + 1;

    #[test]
    fn a_refused_start_is_tried_a_few_times_for_each_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refused.pdf");
        std::fs::write(&path, b"%PDF").unwrap();
        let ended = Session::from_replies(Vec::new());
        let (reader, left) = refusing(&path, ended, 100);
        let (client, replies) = reader.subscribe();
        for asked in 1..=2 {
            client.read_viewer_data(asked, json!({}), None).unwrap();
            let answer = replies.recv_timeout(Duration::from_secs(30)).unwrap();
            assert_eq!(answer.reply.unwrap_err().code, "refused-in-test");
            assert_eq!(client.process_id(), 0);
            assert!(client.answers());
            // Nothing more is tried until somebody asks.
            thread::sleep(Duration::from_millis(300));
            assert_eq!(left.load(Ordering::Acquire), 100 - TRIES * asked as usize);
        }
    }

    #[test]
    fn a_tile_that_ends_its_process_rests_and_is_refused_in_the_end() {
        let mut queue = Queue::default();
        let (view, replies) = interest(7);
        queue.submit(demand_for(1, false), view);
        queue.submit(demand_for(2, false), interest(8).0);
        let ended = Error::new("exited", "gone");
        let page = |demand: Arc<Demand>| demand.view_page().unwrap();
        let mut rests = Vec::new();
        assert_eq!(page(queue.next().unwrap()), 1);
        for _ in &START_PAUSES {
            let batch = queue.active.pop_front().unwrap();
            let before = Instant::now();
            queue.lost_process(batch, &ended);
            assert!(replies.try_recv().is_err(), "it is asked again");
            let resting = queue.pending.iter_mut().find(|it| it.failures > 0);
            let until = resting.unwrap().rests_until.as_mut().unwrap();
            rests.push(until.duration_since(before));
            // Page 2 goes on meanwhile.
            assert_eq!(page(queue.next().unwrap()), 2);
            assert!(queue.next().is_none());
            queue.pending[0].rests_until = Some(Instant::now());
            queue.pending.push_back(queue.active.pop_front().unwrap());
            assert_eq!(page(queue.next().unwrap()), 1);
        }
        assert!(rests.is_sorted() && rests[0] >= START_PAUSES[0]);
        let batch = queue.active.pop_front().unwrap();
        queue.lost_process(batch, &ended);
        let Ok(Reply::Failed { generation, error }) = replies.try_recv().unwrap().reply else {
            panic!("the page is refused")
        };
        assert_eq!(generation, Some(7));
        assert!(crate::viewport::health::permanent_refusal(&error.code));
        // Retry is a new request with all its tries.
        queue.submit(demand_for(1, false), interest(9).0);
        assert_eq!(queue.pending.back().unwrap().failures, 0);
    }

    /// A read that failed leaves its process alive, and a changed file gets no new one.
    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_of_a_changed_file_does_not_outlive_its_failed_read() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/release/packaged-core-smoke.pdf");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("changed.pdf");
        std::fs::copy(fixture, &path).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let session = Session::open(path.clone(), revision).unwrap();
        let old = session.process_id().unwrap();
        let engine = session.replies_for_test();
        let (reader, _) = refusing(&path, session, 0);
        let (client, replies) = reader.subscribe();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, b"% changed"))
            .unwrap();
        // The reader gives the process up as after a timeout, which takes a minute.
        let Ok(Reply::Tile(mut wrong)) = raster() else {
            unreachable!()
        };
        wrong.generation = u64::MAX;
        engine
            .send(crate::engine::ReplyEvent::Reply(1, Ok(Reply::Tile(wrong))))
            .unwrap();
        for asked in 1..=2 {
            client.read_viewer_data(asked, json!({}), None).unwrap();
            let answer = replies.recv_timeout(Duration::from_secs(30)).unwrap();
            assert_eq!(answer.reply.unwrap_err().code, "revision");
            assert_eq!(reader.pid(), None);
            assert!(!crate::job_check::alive(old), "the old process goes on");
            assert!(client.answers());
        }
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_draws_again_after_its_start_was_refused() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/release/packaged-core-smoke.pdf");
        let revision = crate::engine::file_revision(&fixture).unwrap();
        let session = Session::open(fixture.clone(), revision).unwrap();
        let (reader, left) = refusing(&fixture, session, 0);
        let (client, replies) = reader.subscribe();
        let draw = |generation| {
            let mut key = key(1);
            key.page = 1;
            let Work::Pdf(tile, _) = demand().work else {
                unreachable!()
            };
            let tile = TileRequest {
                generation,
                page: 1,
                ..tile
            };
            client.render(key, tile, vec![], vec![]).unwrap();
            replies.recv_timeout(Duration::from_secs(30)).unwrap().reply
        };
        assert!(matches!(draw(1), Ok(Reply::Tile(_))));
        // Refused once: the same request is drawn after a pause.
        left.store(1, Ordering::Release);
        reader.restart();
        assert!(matches!(draw(2), Ok(Reply::Tile(_))));
        assert_eq!(left.load(Ordering::Acquire), 0);
        // Refused to the end: the next request starts a process.
        left.store(TRIES, Ordering::Release);
        reader.restart();
        assert_eq!(draw(3).unwrap_err().code, "refused-in-test");
        assert_eq!(reader.pid(), None);
        assert!(matches!(draw(4), Ok(Reply::Tile(_))));
        assert!(reader.pid().is_some());
    }

    #[test]
    fn an_abandoned_scan_decode_finishes_instead_of_restarting_the_engine() {
        let mut queue = Queue::default();
        let (view, _replies) = interest(1);
        let sender = view.sender.clone();
        queue.submit(demand(), view);
        let mut in_flight = VecDeque::from([InFlight {
            serial: 1,
            demand: queue.next().unwrap(),
            started: Instant::now(),
            cancel_sent: None,
        }]);
        queue.withdraw(&sender, Some(&[]), None);
        let mut session = Session::from_replies(Vec::new());
        let (cancel_tx, cancel_rx) = mpsc::channel();
        session.on_cancel(cancel_tx);
        let engine = session.replies_for_test();
        let decode = thread::spawn(move || {
            assert_eq!(cancel_rx.recv_timeout(Duration::from_secs(30)).unwrap(), 1);
            let Ok(Reply::Tile(mut tile)) = raster() else {
                unreachable!()
            };
            tile.generation = 1;
            engine
                .send(crate::engine::ReplyEvent::Reply(1, Ok(Reply::Tile(tile))))
                .unwrap();
        });
        // An error here makes the reader kill the process and its prepared pages.
        assert!(wait_pipelined(&mut session, &mut in_flight, &Mutex::new(queue)).is_ok());
        decode.join().unwrap();
    }

    fn demand_for(page: u32, preview: bool) -> Demand {
        let mut demand = demand();
        demand.key.as_mut().unwrap().page = page;
        if let Work::Pdf(tile, _) = &mut demand.work {
            (tile.page, tile.preview) = (page, preview);
        }
        demand
    }

    fn prepare_ahead(queue: &mut Queue, page: u32) {
        let demand = Demand {
            key: None,
            work: Work::Prepare(page, json!({"intent":"display"})),
            optional_base: false,
        };
        queue.submit(demand, interest(0).0);
    }

    #[test]
    fn a_page_read_ahead_stays_for_its_view_and_yields_to_another_page() {
        let mut queue = Queue::default();
        prepare_ahead(&mut queue, 1);
        queue.next().unwrap();
        let prepared = |queue: &Queue| queue.active.front().unwrap().wanted();
        queue.submit(demand_for(2, true), interest(1).0);
        assert!(prepared(&queue), "a thumbnail");
        let (view, _replies) = interest(2);
        let sender = view.sender.clone();
        queue.submit(demand_for(1, false), view);
        queue.submit(demand_for(2, false), interest(3).0);
        assert!(prepared(&queue), "its own view still waits");
        // The view jumps.
        queue.withdraw(&sender, Some(&[]), None);
        queue.submit(demand_for(3, false), interest(4).0);
        assert!(!prepared(&queue));
        let abandoned = queue.active.front().unwrap().demand.clone();
        assert_eq!(queue.cancel_drain(&abandoned), CANCEL_DRAIN);
    }

    #[test]
    fn a_reader_let_go_ends_the_page_it_reads() {
        let mut queue = Queue::default();
        prepare_ahead(&mut queue, 1);
        let mut in_flight = VecDeque::from([InFlight {
            serial: 1,
            demand: queue.next().unwrap(),
            started: Instant::now(),
            cancel_sent: None,
        }]);
        queue.closed = true;
        // An error makes the worker drop the session, which kills the engine.
        let mut session = Session::from_replies(Vec::new());
        let ended = wait_pipelined(&mut session, &mut in_flight, &Mutex::new(queue));
        assert_eq!(ended.unwrap_err().code, "closed");
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_prepares_the_first_page_and_ends_with_its_reader() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/release/packaged-core-smoke.pdf");
        let readers = Readers::default();
        let opened = crate::viewport::Opened::open(fixture, None, readers.clone(), None).unwrap();
        opened.prepare_first_page(&[]);
        let (client, replies) = opened.reader.subscribe();
        let Work::Pdf(tile, _) = demand().work else {
            unreachable!()
        };
        let mut key = key(1);
        key.page = 1;
        client
            .render(key, TileRequest { page: 1, ..tile }, vec![], vec![])
            .unwrap();
        let reply = replies.recv_timeout(Duration::from_secs(30)).unwrap().reply;
        assert!(matches!(reply, Ok(Reply::Tile(Tile { reused: true, .. }))));
        drop((client, opened));
        assert!(readers.entries.lock().unwrap()[0].upgrade().is_none());
    }

    /// Killing the engine drops its prepared pages, so an abandoned decode is
    /// cut short only for somebody who waits for another page.
    #[test]
    fn only_a_view_waiting_for_another_page_cuts_an_abandoned_decode_short() {
        let drain = |waiting: &[(u32, bool)]| {
            let mut queue = Queue::default();
            let (view, _replies) = interest(1);
            let sender = view.sender.clone();
            queue.submit(demand_for(1, false), view);
            let abandoned = queue.next().unwrap();
            queue.withdraw(&sender, Some(&[]), None);
            for (page, preview) in waiting {
                let (view, _replies) = interest(2);
                queue.submit(demand_for(*page, *preview), view);
            }
            queue.cancel_drain(&abandoned)
        };
        assert_eq!(drain(&[]), IDLE_CANCEL_DRAIN);
        assert_eq!(drain(&[(2, true)]), IDLE_CANCEL_DRAIN, "a thumbnail");
        assert_eq!(drain(&[(2, false)]), CANCEL_DRAIN);
        assert_eq!(drain(&[(2, false), (1, false)]), IDLE_CANCEL_DRAIN);
    }

    fn djvu_demand_for(page: u32, preview: bool) -> Demand {
        let mut key = key(1);
        key.page = page;
        Demand {
            key: Some(key),
            work: Work::Djvu { preview },
            optional_base: false,
        }
    }

    #[test]
    fn moving_to_another_row_keeps_only_the_running_djvu_conversion() {
        let mut queue = Queue::default();
        let (view, _replies) = interest(1);
        let sender = view.sender.clone();
        let mut first = djvu_demand_for(3, false);
        first.key.as_mut().unwrap().document = 0;
        queue.submit(first, view);
        let mut flight = VecDeque::from([InFlight {
            serial: 1,
            demand: queue.next().unwrap(),
            started: Instant::now(),
            cancel_sent: None,
        }]);
        let mut row = key(1);
        row.rect[1] = 1;
        queue.withdraw(&sender, Some(std::slice::from_ref(&row)), Some(&row));
        assert!(pipelined_cancel_serials(&mut flight, &queue).is_empty());

        row.page += 1;
        queue.withdraw(&sender, Some(std::slice::from_ref(&row)), Some(&row));
        assert_eq!(pipelined_cancel_serials(&mut flight, &queue), [1]);
    }

    #[test]
    fn a_sharp_pane_yields_its_old_djvu_row_to_another_pane() {
        check_djvu_rows(false);
    }

    #[test]
    fn a_sharp_first_page_does_not_cancel_the_second_pages_djvu_conversion() {
        check_djvu_rows(true);
    }

    fn check_djvu_rows(straddling: bool) {
        let mut ledger = Ledger::new(Policy::CONSTRAINED);
        let mut tiles = Tiles::<()>::default();
        let ready = key(1);
        tiles.plan(vec![ready.clone()], &mut ledger);
        let requested = tiles.next_request(1, &ledger).unwrap();
        tiles.delivered(1, true, &mut ledger);
        tiles.uploaded(&requested, (), &mut ledger);
        let mut following = ready.clone();
        following.page += 1;
        let mut queue = Queue::default();
        let (view, _rx) = interest(2);
        let sender = view.sender.clone();
        let mut old = djvu_demand_for(
            if straddling {
                following.page
            } else {
                ready.page
            },
            false,
        );
        let tile = old.key.as_mut().unwrap();
        tile.document = 0;
        tile.rect[1] = 1;
        queue.submit(old, view);
        let mut flight = VecDeque::from([InFlight {
            serial: 2,
            demand: queue.next().unwrap(),
            started: Instant::now(),
            cancel_sent: None,
        }]);
        let mut visible = vec![ready];
        if straddling {
            visible.push(following);
        } else {
            queue.submit(djvu_demand_for(following.page, false), interest(3).0);
        }
        queue.withdraw(&sender, Some(&visible), tiles.first_unmet(&visible));
        assert_eq!(
            pipelined_cancel_serials(&mut flight, &queue).is_empty(),
            straddling
        );
    }

    #[test]
    fn djvu_cancel_drain_matches_pdf_grace_rule() {
        let drain = |abandoned_preview: bool, waiting: &[(u32, bool)]| {
            let mut queue = Queue::default();
            let (view, _replies) = interest(1);
            let sender = view.sender.clone();
            queue.submit(djvu_demand_for(1, abandoned_preview), view);
            let abandoned = queue.next().unwrap();
            queue.withdraw(&sender, Some(&[]), None);
            for (page, preview) in waiting {
                let (view, _replies) = interest(2);
                queue.submit(djvu_demand_for(*page, *preview), view);
            }
            queue.cancel_drain(&abandoned)
        };
        assert_eq!(drain(false, &[]), IDLE_CANCEL_DRAIN);
        assert_eq!(drain(false, &[(2, true)]), IDLE_CANCEL_DRAIN, "a thumbnail");
        assert_eq!(drain(false, &[(2, false)]), CANCEL_DRAIN);
        assert_eq!(drain(false, &[(2, false), (1, false)]), IDLE_CANCEL_DRAIN);
        assert_eq!(
            drain(true, &[(2, true)]),
            CANCEL_DRAIN,
            "an abandoned thumbnail yields to another thumbnail"
        );
    }

    #[test]
    fn visible_page_jumps_ahead_of_pending_thumbnails() {
        let mut queue = Queue::default();
        queue.submit(djvu_demand_for(41, true), interest(1).0);
        queue.submit(djvu_demand_for(42, true), interest(2).0);
        queue.submit(djvu_demand_for(50, false), interest(3).0);
        let first = queue.next().unwrap();
        assert_eq!(first.view_page(), Some(50));
        let second = queue.next().unwrap();
        assert_eq!(second.key.as_ref().unwrap().page, 41);
    }

    #[test]
    fn withdrawing_tiles_and_thumbnails_leaves_the_same_clients_text_read() {
        let mut queue = Queue::default();
        let (text, rx) = interest(5);
        let sender = text.sender.clone();
        for preview in [false, true] {
            queue.submit(
                djvu_demand_for(if preview { 42 } else { 41 }, preview),
                Interest {
                    sender: sender.clone(),
                    generation: 5,
                    wanted: true,
                    text_box: None,
                    spans: Vec::new(),
                },
            );
        }
        queue.submit(
            Demand {
                key: None,
                work: Work::DjvuText(serde_json::json!({"page":1})),
                optional_base: false,
            },
            text,
        );
        queue.withdraw(&sender, Some(&[]), None);
        assert_eq!(rx.try_recv().unwrap().kind, RequestKind::Tile);
        assert_eq!(rx.try_recv().unwrap().kind, RequestKind::Tile);
        assert!(rx.try_recv().is_err());
        assert_eq!(queue.next().unwrap().work.kind(), RequestKind::Text);
    }

    #[test]
    fn text_overtaking_preview_carries_text_kind_on_failure() {
        let mut queue = Queue::default();
        let (thumb_view, thumb_rx) = interest(5);
        let (text_view, text_rx) = interest(5);
        queue.submit(djvu_demand_for(41, true), thumb_view);
        queue.submit(
            Demand {
                key: None,
                work: Work::DjvuText(serde_json::json!({"page": 1})),
                optional_base: false,
            },
            text_view,
        );
        // Text overtakes the queued thumbnail even though both share generation 5.
        let first = queue.next().unwrap();
        assert_eq!(first.work.kind(), RequestKind::Text);
        let batch = queue.active.pop_front().unwrap();
        queue.answer(
            batch,
            Ok(Reply::Failed {
                generation: Some(99),
                error: Error::new("unsupported", "no text"),
            }),
            None,
        );
        let text_msg = text_rx.try_recv().unwrap();
        assert_eq!(text_msg.kind, RequestKind::Text);
        assert!(matches!(
            text_msg.reply,
            Ok(Reply::Failed {
                generation: Some(5),
                ..
            })
        ));
        assert!(thumb_rx.try_recv().is_err());

        // The queued thumbnail stays owned as Tile when answered or cancelled.
        let second = queue.next().unwrap();
        assert_eq!(second.work.kind(), RequestKind::Tile);
        let batch = queue.active.pop_front().unwrap();
        queue.answer(
            batch,
            Ok(Reply::Failed {
                generation: Some(100),
                error: Error::new("cancelled", "moved"),
            }),
            None,
        );
        let thumb_msg = thumb_rx.try_recv().unwrap();
        assert_eq!(thumb_msg.kind, RequestKind::Tile);
        assert!(matches!(
            thumb_msg.reply,
            Ok(Reply::Failed {
                generation: Some(5),
                ..
            })
        ));
    }

    #[test]
    fn abandoned_djvu_decode_cancels_cooperatively_without_restart() {
        let mut queue = Queue::default();
        let (view, _replies) = interest(1);
        let sender = view.sender.clone();
        queue.submit(djvu_demand_for(1, false), view);
        let abandoned = queue.next().unwrap();
        queue.withdraw(&sender, Some(&[]), None);
        queue.submit(djvu_demand_for(2, false), interest(2).0);
        let mut in_flight = VecDeque::from([InFlight {
            serial: 1,
            demand: abandoned,
            started: Instant::now(),
            cancel_sent: None,
        }]);
        let mut session = Session::from_replies(Vec::new());
        let (cancel_tx, cancel_rx) = mpsc::channel();
        session.on_cancel(cancel_tx);
        let engine = session.replies_for_test();
        let cancel_reply = thread::spawn(move || {
            assert_eq!(cancel_rx.recv_timeout(Duration::from_secs(30)).unwrap(), 1);
            engine
                .send(crate::engine::ReplyEvent::Reply(
                    1,
                    Ok(Reply::Failed {
                        generation: Some(1),
                        error: Error::new("cancelled", "The request was cancelled"),
                    }),
                ))
                .unwrap();
        });
        let reply = wait_pipelined(&mut session, &mut in_flight, &Mutex::new(queue));
        assert!(
            matches!(
                reply,
                Ok(Reply::Failed {
                    generation: Some(1),
                    ref error,
                }) if error.code == "cancelled"
            ),
            "cooperative cancel must return Ok(Failed) so the worker keeps the engine alive: got {reply:?}"
        );
        cancel_reply.join().unwrap();
    }

    #[test]
    fn pipelined_cancel_never_cancels_past_an_earlier_still_wanted_slot() {
        let mut queue = Queue::default();
        let (a, _rx_a) = interest(1);
        let (b, _rx_b) = interest(2);
        let (c, _rx_c) = interest(3);
        let sender_a = a.sender.clone();
        let sender_b = b.sender.clone();
        queue.submit(demand_for(1, false), a);
        queue.submit(demand_for(2, false), b);
        queue.submit(demand_for(3, false), c);

        let mut in_flight = VecDeque::new();
        for serial in [2u64, 3, 4] {
            let d = queue.next().unwrap();
            in_flight.push_back(InFlight {
                demand: d,
                serial,
                started: Instant::now(),
                cancel_sent: None,
            });
        }
        // Withdraw the middle slot (serial 3) while serial 2 is still wanted.
        queue.withdraw(&sender_b, Some(&[]), None);
        assert!(queue.active[0].wanted());
        assert!(!queue.active[1].wanted());
        assert!(queue.active[2].wanted());

        // Engine `Cancel { generation }` is cumulative (<= N), so cancelling serial 3
        // would also cancel the still-wanted serial 2 (R04.3).
        let cancelled = pipelined_cancel_serials(&mut in_flight, &queue);
        assert!(
            cancelled.is_empty(),
            "must not emit cumulative Cancel past an earlier still-wanted slot: got {cancelled:?}"
        );

        // Once the front slot (serial 2) also becomes unwanted, cancelling the contiguous
        // unwanted prefix [2, 3] is safe and must stop before wanted slot 4.
        queue.withdraw(&sender_a, Some(&[]), None);
        let cancelled_prefix = pipelined_cancel_serials(&mut in_flight, &queue);
        assert_eq!(cancelled_prefix, vec![2, 3]);
        assert!(in_flight[2].cancel_sent.is_none());
    }

    #[test]
    fn shared_reader_optional_base_never_queues_ahead_of_ordinary_work() {
        let mut queue = Queue::default();
        let mut base = demand_for(1, false);
        base.optional_base = true;
        queue.submit(demand_for(2, false), interest(10).0);
        assert!(!queue.try_submit_base(base, interest(11).0));
        assert_eq!(queue.pending.len(), 1);
        assert_eq!(queue.next().unwrap().key.as_ref().unwrap().page, 2);
        queue.active.clear();

        let mut base = demand_for(1, false);
        base.optional_base = true;
        let (base_view, replies) = interest(12);
        assert!(queue.try_submit_base(base, base_view));
        let mut other_base = demand_for(3, false);
        other_base.optional_base = true;
        assert!(!queue.try_submit_base(other_base, interest(13).0));
        queue.submit(demand_for(4, false), interest(14).0);
        assert_eq!(queue.pending.len(), 1);
        assert_eq!(queue.next().unwrap().key.as_ref().unwrap().page, 4);
        let cancelled = replies.try_recv().unwrap();
        assert!(matches!(
            cancelled.reply,
            Ok(Reply::Failed {
                generation: Some(12),
                ..
            })
        ));
    }

    #[test]
    fn active_optional_base_is_withdrawn_for_another_panes_visible_or_text_work() {
        let mut queue = Queue::default();
        let mut base = demand_for(1, false);
        base.optional_base = true;
        assert!(queue.try_submit_base(base, interest(1).0));
        let active = queue.next().unwrap();
        assert!(active.optional_base);
        let mut shared = demand_for(1, false);
        shared.optional_base = true;
        assert!(queue.try_submit_base(shared, interest(2).0));
        assert_eq!(queue.active.len(), 1);
        assert_eq!(queue.active[0].views.len(), 2);
        queue.submit(
            Demand {
                key: None,
                work: Work::Text(json!({})),
                optional_base: false,
            },
            interest(3).0,
        );
        assert!(!queue.active[0].wanted());
        assert!(matches!(queue.next().unwrap().work, Work::Text(_)));
    }

    #[test]
    fn a_running_whole_page_ends_for_a_tile_of_its_page_and_yields_to_another_page() {
        let mut queue = Queue::default();
        let mut base = demand_for(1, false);
        base.optional_base = true;
        assert!(queue.try_submit_base(base, interest(1).0));
        queue.next().unwrap();
        queue.submit(demand_for(1, false), interest(2).0);
        assert!(queue.active[0].wanted());
        queue.submit(demand_for(2, false), interest(3).0);
        assert!(!queue.active[0].wanted());
    }

    #[test]
    fn idle_release_never_withdraws_running_base_and_waits_until_idle() {
        let mut queue = Queue::default();
        // Start an optional whole-page base render (simulates an active shown-page
        // base or DjVu conversion in progress).
        let (base_interest, _rx) = interest(1);
        let sender = base_interest.sender.clone();
        let mut base_demand = demand_for(1, false);
        base_demand.optional_base = true;
        let base_key = base_demand.key.clone().unwrap();
        assert!(queue.try_submit_base(base_demand, base_interest));
        let _active = queue.next().expect("optional base starts");
        assert!(queue.active[0].wanted());

        // Withdrawing non-visible tiles while keeping viewport + visible base plan
        // and requesting an idle release MUST NOT mark the running base unwanted.
        queue.withdraw(&sender, Some(&[base_key]), None);
        assert!(queue.request_idle_release(false));
        assert!(
            queue.active[0].wanted(),
            "idle release must never withdraw a running optional base or conversion"
        );
        assert!(
            queue.next_or_idle_release().is_none(),
            "idle release must wait until active work finishes"
        );
        // Duplicate release request while already pending is coalesced.
        assert!(!queue.request_idle_release(false));

        // Once the active conversion completes and queue is idle, release runs.
        let _ = queue.active.pop_front();
        let release_demand = queue
            .next_or_idle_release()
            .expect("idle release fires once active work finishes");
        assert!(matches!(release_demand.work, Work::Release));
        let _ = queue.active.pop_front();
        assert!(queue.clean);
        assert!(!queue.request_idle_release(false));

        // Later work marks the reader dirty again so a subsequent release runs.
        queue.submit(demand_for(2, false), interest(2).0);
        assert!(!queue.clean);
        assert!(queue.request_idle_release(false));
        let work = queue
            .next_or_idle_release()
            .expect("pending work runs first");
        assert!(
            !matches!(work.work, Work::Release),
            "pending work must finish before idle release"
        );
        let _ = queue.active.pop_front();
        assert!(matches!(
            queue.next_or_idle_release().unwrap().work,
            Work::Release
        ));
    }

    /// The engine cancels only work nobody wants. If it cancels work a view
    /// still wants, that work rests like after a lost process and is asked
    /// again a few times, then its view hears of a failure: it never spins.
    /// A view that withdrew hears "cancelled".
    #[test]
    fn a_cancellation_of_wanted_work_rests_and_never_spins() {
        let cancelled = || Err(Error::new("cancelled", "interrupted"));
        let mut queue = Queue::default();
        let (view, replies) = interest(1);
        queue.submit(demand_for(1, false), view);
        for _ in &START_PAUSES {
            queue.next().unwrap();
            let batch = queue.active.pop_front().unwrap();
            queue.answer(batch, cancelled(), None);
            assert!(replies.try_recv().is_err(), "its view waits");
            let waiting = queue.pending.front_mut().unwrap();
            assert!(waiting.rests_until.is_some(), "it rests");
            waiting.rests_until = None;
        }
        queue.next().unwrap();
        let batch = queue.active.pop_front().unwrap();
        queue.answer(batch, cancelled(), None);
        assert!(queue.pending.is_empty());
        assert!(matches!(
            replies.try_recv().unwrap().reply,
            Ok(Reply::Failed { error, .. }) if error.code == "process-lost"
        ));

        let (view, replies) = interest(2);
        let sender = view.sender.clone();
        queue.submit(demand_for(2, false), view);
        queue.next().unwrap();
        queue.withdraw(&sender, Some(&[]), None);
        let batch = queue.active.pop_front().unwrap();
        queue.answer(batch, cancelled(), None);
        assert!(queue.pending.is_empty());
        assert!(matches!(
            replies.try_recv().unwrap().reply,
            Ok(Reply::Failed { error, .. }) if error.code == "cancelled"
        ));
    }

    #[test]
    fn withdraw_wakes_wait_pipelined_and_sends_cancel_without_polling_delay() {
        let queue = Arc::new(Mutex::new(Queue::default()));
        let (view, _replies) = interest(1);
        let sender = view.sender.clone();
        let active = {
            let mut guard = queue.lock().unwrap();
            guard.submit(demand_for(6, false), view);
            guard.next().unwrap()
        };
        let mut session = Session::from_replies(Vec::new());
        let waker = session.waker();
        let engine = session.replies_for_test();
        let (cancel_tx, cancel_rx) = mpsc::channel();
        session.on_cancel(cancel_tx);
        let mut in_flight = VecDeque::from([InFlight {
            serial: 1,
            demand: active,
            started: Instant::now(),
            cancel_sent: None,
        }]);
        let waiter_queue = queue.clone();
        let waiter =
            thread::spawn(move || wait_pipelined(&mut session, &mut in_flight, &waiter_queue));

        // Withdraw active decode and wake the waiting reader: Cancel must arrive promptly
        // rather than waiting on a long timeout or polling cadence.
        queue.lock().unwrap().withdraw(&sender, Some(&[]), None);
        waker.wake();
        assert_eq!(cancel_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);

        let Ok(Reply::Tile(mut tile)) = raster() else {
            unreachable!()
        };
        tile.generation = 1;
        engine
            .send(crate::engine::ReplyEvent::Reply(1, Ok(Reply::Tile(tile))))
            .unwrap();
        assert!(waiter.join().unwrap().is_ok());
    }

    #[test]
    fn shared_reader_retires_abandoned_lease_only_on_its_own_cancellation_not_newer_local_reply() {
        let mut queue = Queue::default();
        let (tx_a, rx_a) = mpsc::channel();
        let sender_a = Arc::new(tx_a);
        let (tx_b, rx_b) = mpsc::channel();
        let sender_b = Arc::new(tx_b);

        let policy = Policy {
            in_flight: 2,
            ..Policy::for_memory(Some(8 << 30))
        };
        let mut ledger_a = Ledger::new(policy);
        let mut ledger_b = Ledger::new(policy);
        let mut tiles_a = Tiles::<u32>::default();
        let mut tiles_b = Tiles::<u32>::default();

        let make_key = |doc: u64, page: u32| {
            let mut k = key(doc);
            k.page = page;
            k
        };
        let x_b = make_key(2, 1);
        let x_a = make_key(1, 1);
        let y_a = make_key(1, 2);
        let x_bytes = x_a.bytes();
        let y_bytes = y_a.bytes();

        // Pane B queues tile X first on the shared reader.
        tiles_b.plan(vec![x_b.clone()], &mut ledger_b);
        assert_eq!(
            tiles_b.next_visible_request(1, &ledger_b),
            Some(x_b.clone())
        );
        queue.submit(
            demand_for(1, false),
            Interest {
                sender: sender_b.clone(),
                generation: 1,
                wanted: true,
                text_box: None,
                spans: Vec::new(),
            },
        );

        // Before the reader drains, Pane A requests Y (local gen 1) then X (local gen 2).
        // A's request for X joins B's earlier batch, so shared reader order is X, Y while
        // Pane A's local generation order is Y (1), X (2).
        tiles_a.plan(vec![y_a.clone(), x_a.clone()], &mut ledger_a);
        assert_eq!(
            tiles_a.next_visible_request(1, &ledger_a),
            Some(y_a.clone())
        );
        queue.submit(
            demand_for(2, false),
            Interest {
                sender: sender_a.clone(),
                generation: 1,
                wanted: true,
                text_box: None,
                spans: Vec::new(),
            },
        );
        assert_eq!(
            tiles_a.next_visible_request(2, &ledger_a),
            Some(x_a.clone())
        );
        queue.submit(
            demand_for(1, false),
            Interest {
                sender: sender_a.clone(),
                generation: 2,
                wanted: true,
                text_box: None,
                spans: Vec::new(),
            },
        );

        // Controlled pipeline pops X first, then Y.
        let active_x = queue.next().expect("X enters pipeline first");
        let active_y = queue.next().expect("Y enters pipeline second");
        assert_eq!(active_x.view_page(), Some(1));
        assert_eq!(active_y.view_page(), Some(2));
        assert_eq!(queue.active.len(), 2);

        // Pane A turns away from Y to X: Y is withdrawn and its lease detached,
        // while Y is still active in the shared reader.
        let keep = tiles_a.invalidate_for_turn(1..=1, &mut ledger_a);
        assert_eq!(keep, vec![x_a.clone()]);
        queue.withdraw(&sender_a, Some(&keep), None);
        tiles_a.plan(vec![x_a.clone()], &mut ledger_a);
        assert_eq!(tiles_a.in_flight_len(), 2);
        assert_eq!(ledger_a.cpu(), x_bytes + y_bytes);
        assert!(rx_a.try_recv().is_err(), "active Y is still running");

        // Shared reader answers X first: Pane A receives local gen 2 while Y (gen 1)
        // is still running. Y's abandoned lease must remain charged.
        let batch_x = queue.active.pop_front().expect("X batch");
        deliver(batch_x.demand.work.kind(), batch_x.views, raster(), None);

        let msg_b = rx_b.try_recv().expect("Pane B receives X");
        assert!(matches!(
            msg_b.reply,
            Ok(Reply::Tile(Tile { generation: 1, .. }))
        ));
        assert_eq!(
            tiles_b.delivered(1, true, &mut ledger_b),
            Delivery::Ready(x_b.clone())
        );

        let msg_a_x = rx_a.try_recv().expect("Pane A receives X");
        let Ok(Reply::Tile(Tile { generation: 2, .. })) = msg_a_x.reply else {
            panic!("expected tile reply for Pane A local generation 2");
        };
        assert_eq!(
            tiles_a.delivered(2, true, &mut ledger_a),
            Delivery::Ready(x_a.clone())
        );
        tiles_a.uploaded(&x_a, 2, &mut ledger_a);
        assert_eq!(
            tiles_a.in_flight_len(),
            1,
            "Y must remain in flight after newer local generation X completes"
        );
        assert_eq!(tiles_a.pending(1), Some(&y_a));
        assert_eq!(
            ledger_a.cpu(),
            x_bytes + y_bytes,
            "Y's detached lease must stay charged until Y's own reply or cancellation"
        );

        // Now Y finishes/cancels on the shared reader: Pane A gets its own cancellation
        // for generation 1, releasing Y's lease exactly once.
        let batch_y = queue.active.pop_front().expect("Y batch");
        deliver(
            batch_y.demand.work.kind(),
            batch_y.views,
            Err(Error::new("cancelled", "No view still needs this decode")),
            None,
        );
        let msg_a_y = rx_a.try_recv().expect("Pane A receives Y cancellation");
        assert!(matches!(
            msg_a_y.reply,
            Ok(Reply::Failed {
                generation: Some(1),
                ref error,
            }) if error.code == "cancelled"
        ));
        assert_eq!(tiles_a.cancelled(1, &mut ledger_a), Delivery::Stale);
        assert_eq!(tiles_a.in_flight_len(), 0);
        assert_eq!(
            ledger_a.cpu(),
            x_bytes,
            "Y's lease released exactly once on its own cancellation"
        );
        assert_eq!(
            tiles_a.cancelled(1, &mut ledger_a),
            Delivery::Unexpected,
            "duplicate cancellation is a no-op"
        );
        assert_eq!(ledger_a.cpu(), x_bytes);

        tiles_a.close(&mut ledger_a);
        tiles_a.frame_painted(&mut ledger_a);
        tiles_a.frame_painted(&mut ledger_a);
        tiles_b.close(&mut ledger_b);
        tiles_b.frame_painted(&mut ledger_b);
        tiles_b.frame_painted(&mut ledger_b);
        assert!(ledger_a.is_empty());
        assert!(ledger_b.is_empty());
    }

    #[test]
    fn many_fast_turns_with_shared_queue_and_close_leave_ledger_empty() {
        let mut queue = Queue::default();
        let (tx, rx) = mpsc::channel();
        let sender = Arc::new(tx);
        let mut ledger = Ledger::new(Policy {
            in_flight: 2,
            thumbnail_in_flight: 2,
            ..Policy::for_memory(Some(8 << 30))
        });
        let mut tiles = Tiles::<u32>::default();
        let mut next_gen = 0u64;

        let make_key = |page: u32, x: u32| {
            let mut k = key(1);
            k.page = page;
            k.rect = [x, 0, 512, 512];
            k
        };
        let make_thumb = |page: u32| {
            let mut k = key(1);
            k.page = page;
            k.scale = 0.25_f64.to_bits();
            k.rect = [0, 0, 128, 128];
            k
        };
        let drain_messages = |rx: &mpsc::Receiver<Message>,
                              tiles: &mut Tiles<u32>,
                              ledger: &mut Ledger| {
            while let Ok(msg) = rx.try_recv() {
                match msg.reply {
                    Ok(Reply::Tile(tile)) => {
                        if let Delivery::Ready(k) = tiles.delivered(tile.generation, true, ledger) {
                            tiles.uploaded(&k, tile.generation as u32, ledger);
                            tiles.painted(&k, ledger);
                        }
                    }
                    Ok(Reply::Failed {
                        generation: Some(generation),
                        error,
                    }) => {
                        if error.code == "cancelled" {
                            let _ = tiles.cancelled(generation, ledger);
                        } else {
                            let _ = tiles.delivered(generation, false, ledger);
                        }
                    }
                    other => panic!("unexpected message reply in controlled queue test: {other:?}"),
                }
            }
        };

        // 24 rapid page turns including quick reversals and interleaved rail thumbnails.
        let sequence: [u32; 24] = [
            1, 2, 3, 2, 3, 4, 5, 6, 5, 6, 7, 8, 9, 10, 9, 11, 12, 13, 14, 15, 14, 16, 17, 18,
        ];
        for (step, &page) in sequence.iter().enumerate() {
            let keep = tiles.invalidate_for_turn(page..=page, &mut ledger);
            queue.withdraw(&sender, Some(&keep), None);
            drain_messages(&rx, &mut tiles, &mut ledger);

            let vp = vec![make_key(page, 0), make_key(page, 512)];
            let rail = vec![make_thumb(page)];
            tiles.plan_with_rail(vp, rail, Vec::new(), Vec::new(), &mut ledger);

            while let Some(k) = {
                let candidate = next_gen + 1;
                tiles.next_visible_request(candidate, &ledger).map(|k| {
                    next_gen = candidate;
                    (k, candidate)
                })
            } {
                let (tile_key, generation) = k;
                let mut d = demand_for(tile_key.page, false);
                let mut qkey = tile_key.clone();
                qkey.document = 0;
                d.key = Some(qkey);
                queue.submit(
                    d,
                    Interest {
                        sender: sender.clone(),
                        generation,
                        wanted: true,
                        text_box: None,
                        spans: Vec::new(),
                    },
                );
            }
            if let Some(thumb_key) = {
                let candidate = next_gen + 1;
                tiles.next_rail_request(candidate, &ledger).map(|k| {
                    next_gen = candidate;
                    (k, candidate)
                })
            } {
                let (tile_key, generation) = thumb_key;
                let mut d = demand_for(tile_key.page, true);
                let mut qkey = tile_key.clone();
                qkey.document = 0;
                d.key = Some(qkey);
                queue.submit(
                    d,
                    Interest {
                        sender: sender.clone(),
                        generation,
                        wanted: true,
                        text_box: None,
                        spans: Vec::new(),
                    },
                );
            }

            // Advance pipeline partially so active + abandoned + pending work overlap.
            while queue.active.len() < 2 {
                if queue.next().is_none() {
                    break;
                }
            }
            if step % 3 == 0
                && let Some(batch) = queue.active.pop_front()
            {
                deliver(batch.demand.work.kind(), batch.views, raster(), None);
            } else if step % 3 == 1
                && let Some(batch) = queue.active.pop_back()
            {
                let reply = if batch.wanted() {
                    Ok(Reply::Failed {
                        generation: None,
                        error: Error::new("cancelled", "abandoned"),
                    })
                } else {
                    Err(Error::new("cancelled", "abandoned"))
                };
                deliver(batch.demand.work.kind(), batch.views, reply, None);
            }
            drain_messages(&rx, &mut tiles, &mut ledger);
            tiles.frame_painted(&mut ledger);
        }

        // Drain every remaining active/queued batch BEFORE close to prove no
        // abandoned viewport or rail lease leaked across the 24 rapid turns.
        while queue.next().is_some() {}
        while let Some(batch) = queue.active.pop_front() {
            deliver(batch.demand.work.kind(), batch.views, raster(), None);
        }
        drain_messages(&rx, &mut tiles, &mut ledger);
        assert_eq!(
            tiles.in_flight_len(),
            0,
            "every viewport and abandoned lease must retire via its own reply or cancellation"
        );
        assert_eq!(
            tiles.rail_in_flight_len(),
            0,
            "every rail thumbnail lease must retire via its own reply or cancellation"
        );

        // Start one final turn leaving active work in flight, then close and drain.
        let keep = tiles.invalidate_for_turn(19..=19, &mut ledger);
        queue.withdraw(&sender, Some(&keep), None);
        tiles.plan_with_rail(
            vec![make_key(19, 0), make_key(19, 512)],
            vec![make_thumb(19)],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        let candidate = next_gen + 1;
        if let Some(tile_key) = tiles.next_visible_request(candidate, &ledger) {
            next_gen = candidate;
            let mut d = demand_for(tile_key.page, false);
            let mut qkey = tile_key;
            qkey.document = 0;
            d.key = Some(qkey);
            queue.submit(
                d,
                Interest {
                    sender: sender.clone(),
                    generation: next_gen,
                    wanted: true,
                    text_box: None,
                    spans: Vec::new(),
                },
            );
            let _ = queue.next();
        }
        queue.withdraw(&sender, None, None);
        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        while let Some(batch) = queue.active.pop_front() {
            deliver(batch.demand.work.kind(), batch.views, raster(), None);
        }
        drain_messages(&rx, &mut tiles, &mut ledger);

        assert_eq!(tiles.in_flight_len(), 0);
        assert_eq!(tiles.rail_in_flight_len(), 0);
        assert!(
            ledger.is_empty(),
            "ledger must be empty after many fast turns and close: cpu={} gpu={}",
            ledger.cpu(),
            ledger.gpu()
        );
    }
}
