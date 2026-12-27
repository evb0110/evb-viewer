//! One engine per open revision. A view owns a subscription, not the
//! request which happened to start a decode. Only the worker touches the
//! pipe. It never holds the queue lock across IO, pixel copies or a restart.
use super::{Error, Grant, PageBox, Reply, Session, TileKey, TileRequest};
use crate::{
    djvu::recheck as recheck_djvu,
    pilot_edit::Appearance,
    store::lease::ReadLease,
    viewport_djvu::{self, Djvu},
};
use serde_json::Value;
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
    pid: Arc<AtomicU32>,
    restart_requested: Arc<AtomicBool>,
    /// A page was asked for, so none is prepared ahead any more.
    asked: AtomicBool,
}

/// Nobody can ask for a page again. The worker ends a request under way with
/// its process instead of waiting for it.
impl Drop for Reader {
    fn drop(&mut self) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.closed = true;
            queue.wake_active();
        }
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
    fn inert(
        &self,
        path: std::path::PathBuf,
        pages: Vec<PageBox>,
        catalog: Option<crate::engine::PdfCatalog>,
        wake: Option<mpsc::SyncSender<()>>,
    ) -> super::Opened {
        let grant = Grant::acquire(path).unwrap();
        let revision = crate::engine::file_revision(&grant.path).unwrap();
        let mut reader = Reader::inert(grant.clone(), pages);
        let inner = Arc::get_mut(&mut reader).unwrap();
        inner.revision = revision;
        inner.catalog = catalog;
        inner.queue.lock().unwrap().closed = false;
        if let Some(wake) = wake {
            inner.wake = wake;
        }
        // The registry skips retired readers (pid zero).
        reader.pid.store(INERT_PID, Ordering::Release);
        self.entries.lock().unwrap().push(Arc::downgrade(&reader));
        super::Opened::from_grant(grant, None, self.clone(), None).unwrap()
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
        let queue = Arc::new(Mutex::new(Queue {
            waker: Some(session.waker()),
            ..Queue::default()
        }));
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
            pid: pid.clone(),
            restart_requested: restart_requested.clone(),
            asked: AtomicBool::new(false),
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

    /// The engine takes every queued request and answers none yet.
    #[cfg(test)]
    pub(super) fn hold_queued(&self) {
        let mut queue = self.queue.lock().unwrap();
        while queue.next().is_some() {}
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

    /// Requests a clean restart of the backing `evb-engine view` process on the
    /// reader thread without disturbing the document's edits, page, or zoom.
    pub(crate) fn restart(&self) {
        self.restart_requested.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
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
                urgent: false,
                rank: Rank::Forward,
            },
            Interest {
                sender: Arc::new(sender),
                generation: 0,
                wanted: true,
                kind: Kind::Tile,
            },
        );
        let _ = self.wake.try_send(());
    }

    fn matches(&self, grant: &Grant, revision: &str) -> bool {
        grant.written().is_none()
            && self.revision == revision
            && self.grant.same_document(grant)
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
            pid: Arc::new(AtomicU32::new(0)),
            restart_requested: Arc::new(AtomicBool::new(false)),
            asked: AtomicBool::new(false),
        })
    }
}

pub(super) struct Message {
    pub reply: Result<Reply, Error>,
    pub rejected: Option<String>,
    /// What was asked. A view numbers its tiles and its text reads apart, so
    /// only the kind tells whose answer a number is.
    pub kind: Kind,
}

/// The kind of request an answer belongs to. The process and the engine's
/// serial are checked before any answer leaves the worker: the session drops
/// replies of an older process, and `reply_matches` those of another serial.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A tile, an underlay, a thumbnail or a page read ahead.
    Tile,
    /// Text, structure, links or annotations of a page.
    Text,
    Release,
}

pub(super) struct Client {
    reader: Arc<Reader>,
    sender: Arc<mpsc::Sender<Message>>,
}

struct Interest {
    sender: Arc<mpsc::Sender<Message>>,
    generation: u64,
    wanted: bool,
    kind: Kind,
}

enum Work {
    /// A tile and the FreeText previews its slice names.
    Pdf(TileRequest, Vec<Arc<Appearance>>),
    /// A page read ahead of its tiles, with their slice options.
    Prepare(u32, Value),
    Djvu,
    Text(Value),
    /// A `djvu-read` task on the open DjVu document (M16 search zones).
    DjvuText(Value),
    Release,
}

impl Work {
    fn kind(&self) -> Kind {
        match self {
            Self::Pdf(..) | Self::Prepare(..) | Self::Djvu => Kind::Tile,
            Self::Text(_) | Self::DjvuText(_) => Kind::Text,
            Self::Release => Kind::Release,
        }
    }
}

/// What a tile is for, as its view says. The reader admits work at its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rank {
    Visible,
    Forward,
    Back,
    Thumbnail,
}

/// Text read by itself lets at most this many tiles pass, so the text of a
/// page in view never waits for ever, even beside a pane that keeps scrolling.
const TEXT_PASSES: u8 = 8;

struct Demand {
    key: Option<TileKey>,
    work: Work,
    optional_base: bool,
    /// A text read the reader's hand asked for. Tiles never pass it.
    urgent: bool,
    /// For a tile, what it is for. Other work ignores it.
    rank: Rank,
}

impl Demand {
    /// A text read that sharp tiles may pass while it has not started.
    fn yields_to_tiles(&self) -> bool {
        !self.urgent && self.work.kind() == Kind::Text
    }

    /// Work only for later: a thumbnail or an underlay. It never joins the
    /// pipe behind other work, so it cannot hold a place the page in view needs.
    fn speculative(&self) -> bool {
        self.optional_base || self.rank == Rank::Thumbnail
    }

    /// The place of this work in the queue, first to last: text the hand asked
    /// for, the tiles in view, the row ahead, text read by itself, the row
    /// behind, then thumbnails and underlays. `None`: it keeps its turn (a release).
    fn place(&self) -> Option<u8> {
        match self.work.kind() {
            Kind::Release => None,
            Kind::Text => Some(if self.urgent { 0 } else { 3 }),
            Kind::Tile if self.speculative() => Some(5),
            Kind::Tile => Some(match self.rank {
                Rank::Visible => 1,
                Rank::Forward => 2,
                Rank::Back => 4,
                Rank::Thumbnail => 5,
            }),
        }
    }

    /// The PDF page this work reads, unless it is only for a preview.
    fn view_page(&self) -> Option<u32> {
        match &self.work {
            Work::Pdf(tile, _) if !tile.preview => Some(tile.page),
            Work::Prepare(page, _) => Some(*page),
            _ => None,
        }
    }

    fn shared_with(&self, other: &Self) -> bool {
        self.optional_base == other.optional_base
            && self.key.is_some()
            && self.key == other.key
            && match (&self.work, &other.work) {
                (Work::Djvu, Work::Djvu) => true,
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
    /// How many requests went ahead of it while it waited.
    passed: u8,
    /// When it was asked for.
    since: Instant,
}

impl Batch {
    fn new(demand: Demand, view: Interest) -> Self {
        Self {
            demand: Arc::new(demand),
            views: vec![view],
            failures: 0,
            rests_until: None,
            passed: 0,
            since: Instant::now(),
        }
    }

    /// A tile of the page in view that has waited behind the engine longer than
    /// a short drain. Tiles asked for during quick turns are withdrawn before
    /// that, so only the page the reader stays on can end the process.
    fn blocked_in_view(&self) -> bool {
        self.demand.rank == Rank::Visible
            && !self.demand.speculative()
            && self.since.elapsed() >= CANCEL_DRAIN
    }

    /// Whether work at `place` may go ahead of this batch, which has not started.
    fn yields(&self, place: Option<u8>) -> bool {
        let text = self.demand.work.kind() == Kind::Text;
        matches!((place, self.demand.place()), (Some(new), Some(old)) if new < old)
            && !(text && self.passed >= TEXT_PASSES)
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
    /// Ends the worker's wait for the engine when the active work changes.
    waker: Option<crate::session::Waker>,
}

impl Queue {
    /// The worker waits for the engine only while something is active. Then
    /// it looks at the queue again at once instead of at its next poll.
    fn wake_active(&self) {
        if !self.active.is_empty()
            && let Some(waker) = &self.waker
        {
            waker.wake();
        }
    }

    /// Whether the next request can join the pipe behind `behind` active ones.
    /// Speculative work goes only into an empty pipe.
    fn ready_to_pipeline(&self, session: &Session, behind: usize) -> bool {
        self.ready().is_some_and(|index| {
            let batch = &self.pending[index];
            batch.failures == 0
                && (behind == 0 || !batch.demand.speculative())
                && can_pipeline(&batch.demand, session)
        })
    }

    fn submit(&mut self, demand: Demand, view: Interest) {
        // No ordinary demand joins or waits behind an optional base that has not
        // started. A running base gets the existing cumulative cancellation.
        for batch in self
            .active
            .iter_mut()
            .filter(|batch| batch.demand.optional_base)
        {
            batch.views.iter_mut().for_each(|view| view.wanted = false);
        }
        self.pending.retain(|batch| {
            if batch.demand.optional_base {
                batch.views.iter().for_each(Interest::cancel);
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
            self.admit(Batch::new(demand, view));
        }
        self.yield_prepared();
        self.wake_active();
    }

    /// Puts `batch` at its place: behind all waiting work it may not pass.
    fn admit(&mut self, batch: Batch) {
        let place = batch.demand.place();
        let index = (self.pending.iter())
            .rposition(|waiting| !waiting.yields(place))
            .map_or(0, |index| index + 1);
        for waiting in self.pending.range_mut(index..) {
            waiting.passed = waiting.passed.saturating_add(1);
        }
        self.pending.insert(index, batch);
    }

    /// The hand asks for the text read `generation` already sent: it goes first now.
    fn hurry_text(&mut self, sender: &Arc<mpsc::Sender<Message>>, generation: u64) {
        let Some(index) = self.pending.iter().position(|batch| {
            !batch.demand.urgent
                && batch.views.iter().any(|view| {
                    view.kind == Kind::Text
                        && view.generation == generation
                        && Arc::ptr_eq(&view.sender, sender)
                })
        }) else {
            return;
        };
        let mut batch = self.pending.remove(index).expect("found");
        if let Some(demand) = Arc::get_mut(&mut batch.demand) {
            demand.urgent = true;
        }
        self.admit(batch);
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

    /// The first request that does not rest.
    fn ready(&self) -> Option<usize> {
        let now = Instant::now();
        self.pending
            .iter()
            .position(|batch| batch.rests_until.is_none_or(|until| until <= now))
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
        deliver(batch.views, Ok(reply), None);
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
            _ => deliver(batch.views, result, rejected),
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
                batch.views.iter().for_each(Interest::cancel);
            }
        }
    }

    /// How long the engine may still work on `demand` after nobody wants it.
    /// Restarting drops every prepared page, so it is short only while tiles
    /// in view of another page really wait for it (`Batch::blocked_in_view`),
    /// never for read-ahead or for the tiles of a page the reader is passing.
    fn cancel_drain(&self, demand: &Demand) -> Duration {
        let (abandoned, preview) = match &demand.work {
            Work::Pdf(tile, _) => (tile.page, tile.preview),
            Work::Prepare(page, _) => (*page, false),
            _ => return CANCEL_DRAIN,
        };
        let mut other_page = false;
        for batch in self.active.iter().chain(&self.pending) {
            // A preview never hurries the page in view.
            if let Work::Pdf(tile, _) = &batch.demand.work
                && batch.wanted()
                && (!tile.preview || preview)
            {
                if tile.page == abandoned {
                    return IDLE_CANCEL_DRAIN;
                }
                other_page |= batch.blocked_in_view();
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
    fn withdraw(&mut self, sender: &Arc<mpsc::Sender<Message>>, plan: Option<&[TileKey]>) {
        for batch in self.active.iter_mut().chain(&mut self.pending) {
            if let Some(plan) = plan
                && batch
                    .demand
                    .key
                    .as_ref()
                    .is_none_or(|key| plan.iter().any(|current| same_tile(current, key)))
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
            batch.views.retain(|view| {
                if !view.wanted {
                    view.cancel();
                }
                view.wanted
            });
            !batch.views.is_empty()
        });
        self.wake_active();
    }

    /// The page in view changed. Text the reader's hand did not ask for and the
    /// engine has not begun leaves the queue, and its view asks again if it still
    /// wants it. Text the hand asked for stays, and so does a running read, which
    /// the engine cannot stop.
    fn part_text(&mut self, sender: &Arc<mpsc::Sender<Message>>) {
        self.pending.retain_mut(|batch| {
            if batch.demand.yields_to_tiles() {
                batch.views.retain(|view| {
                    let ours = Arc::ptr_eq(&view.sender, sender);
                    if ours {
                        view.cancel();
                    }
                    !ours
                });
            }
            !batch.views.is_empty()
        });
    }
}

fn same_tile(current: &TileKey, key: &TileKey) -> bool {
    let mut current = current.clone();
    current.document = 0;
    current == *key
}

impl Client {
    pub fn process_id(&self) -> u32 {
        self.reader.pid.load(Ordering::Acquire)
    }

    /// Whether a request can still be answered. A PDF without a process can: it starts one.
    pub fn answers(&self) -> bool {
        !self.reader.queue.lock().unwrap().closed
    }

    pub fn plan(&self, plan: &[TileKey]) {
        self.reader
            .queue
            .lock()
            .unwrap()
            .withdraw(&self.sender, Some(plan));
    }

    /// A turn: like `plan`, and text the hand did not ask for waits no longer.
    pub fn turn(&self, plan: &[TileKey]) {
        let mut queue = self.reader.queue.lock().unwrap();
        queue.part_text(&self.sender);
        queue.withdraw(&self.sender, Some(plan));
    }

    fn submit(
        &self,
        work: Work,
        key: Option<TileKey>,
        generation: u64,
        rank: Rank,
    ) -> Result<(), Error> {
        self.submit_work(work, key, generation, false, false, rank)
            .map(|_| ())
    }

    /// The hand asks for the text read `generation` already sent: it goes first now.
    pub fn hurry_text(&self, generation: u64) {
        let mut queue = self.reader.queue.lock().unwrap();
        queue.hurry_text(&self.sender, generation);
    }

    fn submit_work(
        &self,
        work: Work,
        mut key: Option<TileKey>,
        generation: u64,
        optional_base: bool,
        urgent: bool,
        rank: Rank,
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
        let view = Interest {
            sender: self.sender.clone(),
            generation,
            wanted: true,
            kind: work.kind(),
        };
        let demand = Demand {
            key,
            work,
            optional_base,
            urgent,
            rank,
        };
        if optional_base {
            if !queue.try_submit_base(demand, view) {
                return Ok(false);
            }
        } else {
            queue.submit(demand, view);
        }
        match self.reader.wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(true),
            Err(mpsc::TrySendError::Disconnected(())) => {
                Err(Error::new("ended", "The document reader stopped"))
            }
        }
    }

    pub fn render(
        &self,
        key: TileKey,
        tile: TileRequest,
        appearances: Vec<Arc<Appearance>>,
        rank: Rank,
    ) -> Result<(), Error> {
        let generation = tile.generation;
        self.submit(Work::Pdf(tile, appearances), Some(key), generation, rank)
    }

    pub fn render_djvu(&self, key: TileKey, generation: u64, rank: Rank) -> Result<(), Error> {
        self.submit(Work::Djvu, Some(key), generation, rank)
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
            false,
            Rank::Thumbnail,
        )
    }

    pub fn try_render_djvu_base(&self, key: TileKey, generation: u64) -> Result<bool, Error> {
        self.submit_work(
            Work::Djvu,
            Some(key),
            generation,
            true,
            false,
            Rank::Thumbnail,
        )
    }

    /// `urgent`: the reader's hand asked for it, so tiles never pass it.
    pub fn read_viewer_data(
        &self,
        generation: u64,
        query: Value,
        urgent: bool,
    ) -> Result<(), Error> {
        self.submit_work(
            Work::Text(query),
            None,
            generation,
            false,
            urgent,
            Rank::Visible,
        )
        .map(|_| ())
    }

    pub fn read_djvu(&self, generation: u64, task: Value, urgent: bool) -> Result<(), Error> {
        self.submit_work(
            Work::DjvuText(task),
            None,
            generation,
            false,
            urgent,
            Rank::Visible,
        )
        .map(|_| ())
    }

    pub fn release(&self) -> Result<(), Error> {
        self.submit(Work::Release, None, 0, Rank::Thumbnail)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.reader
            .queue
            .lock()
            .unwrap()
            .withdraw(&self.sender, None);
    }
}

impl Interest {
    fn cancel(&self) {
        let _ = self.sender.send(Message {
            reply: Ok(Reply::Failed {
                generation: Some(self.generation),
                error: Error::new("cancelled", "The view moved away"),
            }),
            rejected: None,
            kind: self.kind,
        });
    }
}

/// The pipe checked the raster once. Each interested view has already
/// reserved its own presentation bytes. Move the final copy without cloning.
fn deliver(views: Vec<Interest>, reply: Result<Reply, Error>, rejected: Option<String>) {
    let mut views = views
        .into_iter()
        .filter(|view| {
            if !view.wanted {
                view.cancel();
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
            reply,
            rejected: rejected.clone(),
            kind: view.kind,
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
    let q = &mut *guard;
    for batch in q.active.drain(..).chain(q.pending.drain(..)) {
        deliver(batch.views, Err(error.clone()), None);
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

fn can_pipeline(demand: &Demand, session: &Session) -> bool {
    match &demand.work {
        Work::Djvu | Work::Prepare(..) => true,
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
        Work::Djvu => session
            .render_djvu_pipelined(viewport_djvu::request(demand.key.as_ref().unwrap(), serial)),
        _ => Err(Error::new("protocol", "non-pipelined work")),
    }
}

fn reply_matches(demand: &Demand, serial: u64, reply: &Reply) -> bool {
    match (&demand.work, reply) {
        (_, Reply::Failed { .. }) | (Work::Release, Reply::Released) => true,
        (Work::Text(_) | Work::DjvuText(_) | Work::Prepare(..), Reply::Data { generation, .. }) => {
            *generation == serial
        }
        (Work::Pdf(tile, _), Reply::Tile(answer) | Reply::PartialTile(answer)) => {
            answer.generation == serial
                && (answer.width, answer.height) == (tile.width, tile.height)
        }
        (Work::Djvu, Reply::DjvuTile(answer)) => {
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
    let ends = |error: &Error| djvu_restart.is_some() || error.code == "closed";
    while wait(&wake, queue) {
        loop {
            if !running {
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
                pid.store(session.process_id().unwrap_or_default(), Ordering::Release);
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
                pid.store(session.process_id().unwrap_or_default(), Ordering::Release);
                queue.lock().unwrap().requeue_active();
            }
            // Fill the pipeline with eligible tile requests up to max_in_flight.
            let mut send_error: Option<Error> = None;
            while in_flight.len() < max_in_flight {
                let next_demand = {
                    let mut guard = queue.lock().unwrap();
                    // A request that lost a process goes alone, so the next loss is its own.
                    if max_in_flight > 1 && guard.ready_to_pipeline(&session, in_flight.len()) {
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
                let mut result = if let Some(error) = send_error {
                    Err(error)
                } else {
                    match wait_pipelined(&mut session, &mut in_flight, queue) {
                        // Room in the pipe for a request that came meanwhile.
                        Ok(None) => continue,
                        Ok(Some(reply)) => Ok(reply),
                        Err(error) => Err(error),
                    }
                };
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
                    pid.store(session.process_id().unwrap_or_default(), Ordering::Release);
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
                        deliver(front_batch.views, result, None);
                    } else {
                        guard.lost_process(front_batch, &error);
                    }
                    for batch in rest.into_iter().rev() {
                        if batch.wanted() {
                            guard.pending.push_front(batch);
                        } else {
                            deliver(batch.views, Err(error.clone()), None);
                        }
                    }
                    continue;
                }
                let _ = in_flight.pop_front();
                let batch = queue.lock().unwrap().active.pop_front().unwrap();
                deliver(batch.views, result, None);
                continue;
            }

            // Single-request serialized path (in_flight == 1, text reads, appearances, release).
            let demand = queue.lock().unwrap().next();
            let Some(demand) = demand else { break };
            serial += 1;
            let mut result = execute(&mut session, &demand, serial, queue);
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
                pid.store(session.process_id().unwrap_or_default(), Ordering::Release);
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
) -> Result<Option<Reply>, Error> {
    loop {
        if let Some(result) = session.next_or_wake(POLL_STEP) {
            match result? {
                Reply::Opened | Reply::DjvuOpened(_) | Reply::Released => continue,
                answer => {
                    let front = in_flight.front().expect("non-empty pipeline");
                    if reply_matches(&front.demand, front.serial, &answer) {
                        return Ok(Some(answer));
                    }
                    return Err(Error::new(
                        "protocol",
                        "The engine answered a different request",
                    ));
                }
            }
        }
        let (to_cancel, drain, room) = {
            let guard = queue.lock().unwrap();
            if guard.closed {
                return Err(closed());
            }
            let front = in_flight.front().expect("non-empty pipeline");
            let drain = guard.cancel_drain(&front.demand);
            let room = in_flight.len() < PIPELINE_DEPTH
                && guard.ready_to_pipeline(session, in_flight.len());
            (pipelined_cancel_serials(in_flight, &guard), drain, room)
        };
        for serial in to_cancel {
            let _ = session.cancel(serial);
        }
        // An overdue engine gets no more work: it is about to be ended.
        let front = in_flight.front().expect("non-empty pipeline");
        if front
            .cancel_sent
            .is_some_and(|sent_at| sent_at.elapsed() >= drain)
        {
            return Err(Error::new("cancelled", "No view still needs this decode"));
        }
        if front.started.elapsed() >= TIMEOUT {
            return Err(Error::new("timeout", "The view process did not answer"));
        }
        if room {
            return Ok(None);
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
    let cancellable = matches!(demand.work, Work::Pdf(..) | Work::Djvu);
    let mut cancel_sent: Option<Instant> = None;
    let mut next = |session: &mut Session| loop {
        if let Some(result) = session.next_or_wake(POLL_STEP) {
            match result? {
                Reply::Opened | Reply::DjvuOpened(_) => continue,
                Reply::Released if !matches!(demand.work, Work::Release) => continue,
                answer => return Ok(answer),
            }
        }
        if queue.lock().unwrap().closed {
            return Err(closed());
        }
        if cancellable
            && queue
                .lock()
                .unwrap()
                .active
                .front()
                .is_none_or(|batch| !batch.wanted())
        {
            match cancel_sent {
                None => {
                    let _ = session.cancel(serial);
                    cancel_sent = Some(Instant::now());
                }
                Some(sent_at)
                    if sent_at.elapsed() >= queue.lock().unwrap().cancel_drain(demand) =>
                {
                    return Err(Error::new("cancelled", "No view still needs this decode"));
                }
                Some(_) => {}
            }
        }
        if Instant::now() >= deadline {
            return Err(Error::new("timeout", "The view process did not answer"));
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
        Work::Djvu => {
            session.render_djvu(viewport_djvu::request(demand.key.as_ref().unwrap(), serial))?
        }
        Work::Prepare(page, slice) => session.prepare_pipelined(serial, *page, slice.clone())?,
        Work::Text(query) => session.read_viewer_data(serial, query.clone())?,
        Work::DjvuText(task) => session.read_djvu(serial, task.clone())?,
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
            urgent: false,
            rank: Rank::Visible,
            work: Work::Pdf(
                TileRequest {
                    generation: 0,
                    page: 3,
                    matrix: [1., 0., 0., 1., 0., 0.],
                    width: 1,
                    height: 1,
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
                kind: Kind::Tile,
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
        queue.withdraw(&address, None);
        let batch = queue.active.pop_front().unwrap();
        assert!(batch.wanted());
        deliver(batch.views, raster(), None);
        let Reply::Tile(answer) = second.try_recv().unwrap().reply.unwrap() else {
            panic!()
        };
        assert_eq!(answer.generation, 3);
        assert_eq!(answer.pixels, [55, 44, 33, 255]);
        assert!(second.try_recv().is_err());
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
            assert!(same_tile(&tile, &key(0)));
        }
        assert_eq!(queue.pending.len(), 1);
        queue.next().unwrap();
        for (sender, _, _, local) in &receivers {
            queue.withdraw(sender, Some(&[key(*local)]));
        }
        assert!(queue.active.front().unwrap().wanted());
        for (sender, rx, tiles, _) in &mut receivers {
            tiles.plan(vec![], &mut ledger);
            queue.withdraw(sender, Some(&[]));
            queue.withdraw(sender, Some(&[]));
            assert!(rx.try_recv().is_err());
        }
        assert_eq!(ledger.leases(), 2);
        assert!(!queue.active.front().unwrap().wanted());
        let (later, returned) = interest(16);
        queue.submit(demand(), later);
        assert_eq!(queue.pending.len(), 1);
        deliver(queue.active.pop_front().unwrap().views, raster(), None);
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
        deliver(queue.active.pop_front().unwrap().views, raster(), None);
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
        queue.withdraw(&sender, Some(&[]));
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
        queue.withdraw(&gone_view, None);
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
            client.render(key, tile, Vec::new(), Rank::Visible).unwrap();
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
        client.render(key, tile, Vec::new(), Rank::Visible).unwrap();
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
        // Its next view shares its reader, and the old tab keeps its pages.
        assert!(Arc::ptr_eq(&open(&readers, None).reader, &new.reader));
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
            client.read_viewer_data(asked, json!({}), false).unwrap();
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
        engine.send((1, Ok(Reply::Tile(wrong)))).unwrap();
        for asked in 1..=2 {
            client.read_viewer_data(asked, json!({}), false).unwrap();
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
            client.render(key, tile, Vec::new(), Rank::Visible).unwrap();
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
        queue.withdraw(&sender, Some(&[]));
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
            engine.send((1, Ok(Reply::Tile(tile)))).unwrap();
        });
        // An error here makes the reader kill the process and its prepared pages.
        assert!(matches!(
            wait_pipelined(&mut session, &mut in_flight, &Mutex::new(queue)),
            Ok(Some(_))
        ));
        decode.join().unwrap();
    }

    fn demand_for(page: u32, preview: bool) -> Demand {
        let mut demand = demand();
        demand.key.as_mut().unwrap().page = page;
        if let Work::Pdf(tile, _) = &mut demand.work {
            (tile.page, tile.preview) = (page, preview);
        }
        if preview {
            demand.rank = Rank::Thumbnail;
        }
        demand
    }

    fn prepare_ahead(queue: &mut Queue, page: u32) {
        let demand = Demand {
            key: None,
            work: Work::Prepare(page, json!({"intent":"display"})),
            optional_base: false,
            urgent: false,
            rank: Rank::Forward,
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
        queue.withdraw(&sender, Some(&[]));
        queue.submit(demand_for(3, false), interest(4).0);
        assert!(!prepared(&queue));
        let abandoned = queue.active.front().unwrap().demand.clone();
        assert_eq!(
            queue.cancel_drain(&abandoned),
            IDLE_CANCEL_DRAIN,
            "page 3 just came"
        );
        queue
            .pending
            .iter_mut()
            .for_each(|batch| batch.since -= CANCEL_DRAIN);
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

    /// The worker waiting for the engine sees a withdrawal or a new page at
    /// once. Without the wake each wait below would last an hour.
    #[test]
    fn a_withdrawal_or_a_new_page_ends_the_wait_for_the_engine_at_once() {
        let mut session = Session::from_replies(Vec::new());
        let queue = Mutex::new(Queue {
            waker: Some(session.waker()),
            ..Queue::default()
        });
        let hour = Duration::from_secs(3600);
        let (view, _replies) = interest(1);
        let sender = view.sender.clone();
        queue.lock().unwrap().submit(demand_for(1, false), view);
        let mut in_flight = VecDeque::from([InFlight {
            serial: 1,
            demand: queue.lock().unwrap().next().unwrap(),
            started: Instant::now(),
            cancel_sent: None,
        }]);
        queue.lock().unwrap().withdraw(&sender, Some(&[]));
        assert!(session.next_or_wake(hour).is_none(), "a withdrawal wakes");
        // The next page joins the pipe without waiting for the answer in front.
        queue
            .lock()
            .unwrap()
            .submit(demand_for(2, false), interest(2).0);
        assert!(matches!(
            wait_pipelined(&mut session, &mut in_flight, &queue),
            Ok(None)
        ));
        // A wait for a restarted process is never cut short by a wake.
        session.waker().wake();
        session.replies_for_test().send((1, raster())).unwrap();
        assert!(matches!(session.next(hour), Some(Ok(Reply::Tile(_)))));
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
            .render(
                key,
                TileRequest { page: 1, ..tile },
                Vec::new(),
                Rank::Visible,
            )
            .unwrap();
        let reply = replies.recv_timeout(Duration::from_secs(30)).unwrap().reply;
        assert!(matches!(reply, Ok(Reply::Tile(Tile { reused: true, .. }))));
        drop((client, opened));
        assert!(readers.entries.lock().unwrap()[0].upgrade().is_none());
    }

    /// Killing the engine drops its prepared pages, so an abandoned decode is
    /// cut short only for tiles in view of another page that have waited
    /// longer than the short drain: not for read-ahead, not for a thumbnail,
    /// and not for a page the reader passes in quick turns.
    #[test]
    fn only_a_page_in_view_kept_waiting_cuts_an_abandoned_decode_short() {
        let drain = |waiting: &[(u32, bool, Rank)], waited: Duration| {
            let mut queue = Queue::default();
            let (view, _replies) = interest(1);
            let sender = view.sender.clone();
            queue.submit(demand_for(1, false), view);
            let abandoned = queue.next().unwrap();
            queue.withdraw(&sender, Some(&[]));
            for (page, preview, rank) in waiting {
                let (view, _replies) = interest(2);
                let mut demand = demand_for(*page, *preview);
                demand.rank = *rank;
                queue.submit(demand, view);
            }
            queue
                .pending
                .iter_mut()
                .for_each(|batch| batch.since -= waited);
            queue.cancel_drain(&abandoned)
        };
        let view = Rank::Visible;
        assert_eq!(drain(&[], CANCEL_DRAIN), IDLE_CANCEL_DRAIN);
        let thumbnail = [(2, true, Rank::Thumbnail)];
        assert_eq!(drain(&thumbnail, CANCEL_DRAIN), IDLE_CANCEL_DRAIN);
        let ahead = [(2, false, Rank::Forward), (0, false, Rank::Back)];
        assert_eq!(drain(&ahead, CANCEL_DRAIN), IDLE_CANCEL_DRAIN, "read-ahead");
        let passing = Duration::from_millis(80);
        assert_eq!(drain(&[(2, false, view)], passing), IDLE_CANCEL_DRAIN);
        assert_eq!(drain(&[(2, false, view)], CANCEL_DRAIN), CANCEL_DRAIN);
        let back = [(2, false, view), (1, false, view)];
        assert_eq!(drain(&back, CANCEL_DRAIN), IDLE_CANCEL_DRAIN);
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
        queue.withdraw(&sender_b, Some(&[]));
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
        queue.withdraw(&sender_a, Some(&[]));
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
                urgent: false,
                rank: Rank::Visible,
            },
            interest(3).0,
        );
        assert!(!queue.active[0].wanted());
        assert!(matches!(queue.next().unwrap().work, Work::Text(_)));
    }

    /// A sharp tile goes ahead of a text read that has not started, but not
    /// ahead of one the reader's hand asked for. It passes a thumbnail of another page.
    #[test]
    fn sharp_tiles_pass_a_waiting_text_read_unless_the_hand_asked_for_it() {
        let read = |urgent| Demand {
            key: None,
            work: Work::Text(json!({})),
            optional_base: false,
            urgent,
            rank: Rank::Visible,
        };
        let order = |urgent| {
            let mut queue = Queue::default();
            queue.submit(demand_for(1, false), interest(1).0);
            queue.next().unwrap();
            queue.submit(read(urgent), interest(2).0);
            queue.submit(demand_for(3, true), interest(3).0);
            queue.submit(demand_for(2, false), interest(4).0);
            let order: Vec<&str> = queue
                .pending
                .iter()
                .map(|batch| match &batch.demand.work {
                    Work::Text(_) => "text",
                    Work::Pdf(tile, _) if tile.preview => "thumbnail",
                    _ => "tile",
                })
                .collect();
            order.join(" ")
        };
        assert_eq!(order(false), "tile text thumbnail");
        assert_eq!(order(true), "text tile thumbnail");
    }

    /// Work waits in one order whatever order it came in: text the hand asked
    /// for, the tiles in view, the row ahead, text read by itself, the row
    /// behind, thumbnails (a DjVu one too). A read the hand asks for after it
    /// was sent goes first at once, and text read by itself lets only a bounded
    /// number of tiles pass.
    #[test]
    fn work_waits_at_its_place_and_text_only_a_bounded_time() {
        let tile = |page, rank| {
            let mut demand = demand_for(page, false);
            demand.rank = rank;
            demand
        };
        let read = |urgent| Demand {
            key: None,
            work: Work::Text(json!({})),
            optional_base: false,
            urgent,
            rank: Rank::Visible,
        };
        let order = |queue: &Queue| {
            let names: Vec<String> = (queue.pending.iter())
                .map(|batch| match &batch.demand.work {
                    Work::Text(_) if batch.demand.urgent => "hand".to_owned(),
                    Work::Text(_) => "text".to_owned(),
                    _ => format!("{:?}", batch.demand.rank),
                })
                .collect();
            names.join(" ")
        };
        let (sender, _replies) = mpsc::channel();
        let sender = Arc::new(sender);
        let text = |generation| Interest {
            sender: sender.clone(),
            generation,
            wanted: true,
            kind: Kind::Text,
        };
        let mut queue = Queue::default();
        let mut djvu = tile(9, Rank::Thumbnail);
        djvu.work = Work::Djvu;
        queue.submit(djvu, interest(1).0);
        queue.submit(tile(4, Rank::Back), interest(2).0);
        queue.submit(read(false), text(7));
        queue.submit(tile(6, Rank::Forward), interest(3).0);
        queue.submit(tile(5, Rank::Visible), interest(4).0);
        assert_eq!(order(&queue), "Visible Forward text Back Thumbnail");
        queue.hurry_text(&sender, 7);
        assert_eq!(order(&queue), "hand Visible Forward Back Thumbnail");
        queue.submit(tile(3, Rank::Visible), interest(5).0);
        assert_eq!(order(&queue), "hand Visible Visible Forward Back Thumbnail");

        let mut queue = Queue::default();
        queue.submit(read(false), text(8));
        for page in 10..30 {
            queue.submit(tile(page, Rank::Visible), interest(6).0);
        }
        let waited = (queue.pending.iter())
            .position(|batch| matches!(batch.demand.work, Work::Text(_)))
            .unwrap();
        assert_eq!(waited, usize::from(TEXT_PASSES));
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
        queue.withdraw(&sender, Some(&[]));
        let batch = queue.active.pop_front().unwrap();
        queue.answer(batch, cancelled(), None);
        assert!(queue.pending.is_empty());
        assert!(matches!(
            replies.try_recv().unwrap().reply,
            Ok(Reply::Failed { error, .. }) if error.code == "cancelled"
        ));
    }

    /// A turn parts text the hand did not ask for from text it did: the first
    /// leaves the queue and its view hears so, the second stays, and so do a
    /// running read and the text of another view.
    #[test]
    fn a_turn_withdraws_waiting_text_unless_the_hand_asked_for_it() {
        let read = |urgent| Demand {
            key: None,
            work: Work::Text(json!({})),
            optional_base: false,
            urgent,
            rank: Rank::Visible,
        };
        let (sender, replies) = mpsc::channel();
        let sender = Arc::new(sender);
        let ours = |generation| Interest {
            sender: sender.clone(),
            generation,
            wanted: true,
            kind: Kind::Text,
        };
        let mut queue = Queue::default();
        queue.submit(read(false), ours(1));
        queue.next().unwrap();
        queue.submit(read(false), ours(2));
        queue.submit(read(true), ours(3));
        let (other, _other_replies) = interest(4);
        let other = Interest {
            kind: Kind::Text,
            ..other
        };
        queue.submit(read(false), other);
        queue.part_text(&sender);
        let waiting: Vec<u64> = (queue.pending.iter())
            .map(|batch| batch.views[0].generation)
            .collect();
        assert_eq!(waiting, [3, 4]);
        assert_eq!(queue.active.len(), 1, "the running read goes on");
        let withdrawn: Vec<Option<u64>> = replies
            .try_iter()
            .map(|message| match message.reply {
                Ok(Reply::Failed { generation, .. }) => generation,
                _ => None,
            })
            .collect();
        assert_eq!(withdrawn, [Some(2)]);
    }
}
