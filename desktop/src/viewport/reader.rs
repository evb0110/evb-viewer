//! One engine per open revision, and a second one for the previews of a PDF
//! while they are drawn. A view owns a subscription, not the request which
//! happened to start a decode. Only its worker touches a pipe, and it never
//! holds the queue lock across IO, pixel copies or a restart.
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
/// How long the preview process waits for more work before it ends.
const PREVIEW_IDLE: Duration = Duration::from_secs(30);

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
}

pub(super) struct Reader {
    grant: Grant,
    revision: String,
    pages: std::sync::RwLock<Vec<PageBox>>,
    viewport_pages: Arc<[u32]>,
    pub catalog: Option<crate::engine::PdfCatalog>,
    pub djvu: Option<Djvu>,
    lane: Lane,
    /// A slow thumbnail would hold up the page in view for as long as it
    /// takes, because the engine answers one request at a time.
    previews: Option<Lane>,
    /// A page was asked for, so none is prepared ahead any more.
    asked: AtomicBool,
}

/// The asking side of one worker and its engine process. Lock the previews
/// before the document's own queue, never the other way round.
struct Lane {
    queue: Arc<Mutex<Queue>>,
    wake: mpsc::SyncSender<()>,
    pid: Arc<AtomicU32>,
    restart_requested: Arc<AtomicBool>,
}

/// The other side of a `Lane`.
struct Worker {
    queue: Arc<Mutex<Queue>>,
    wake: mpsc::Receiver<()>,
    pid: Arc<AtomicU32>,
    restart_requested: Arc<AtomicBool>,
}

impl Lane {
    fn new(pid: u32) -> (Self, Worker) {
        let (wake, receiver) = mpsc::sync_channel(1);
        let lane = Self {
            queue: Arc::default(),
            wake,
            pid: Arc::new(AtomicU32::new(pid)),
            restart_requested: Arc::default(),
        };
        let worker = Worker {
            queue: lane.queue.clone(),
            wake: receiver,
            pid: lane.pid.clone(),
            restart_requested: lane.restart_requested.clone(),
        };
        (lane, worker)
    }

    fn restart(&self) {
        self.restart_requested.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }
}

/// Nobody can ask for a page again. A worker ends a request under way with
/// its process instead of waiting for it.
impl Drop for Reader {
    fn drop(&mut self) {
        for lane in self.lanes() {
            if let Ok(mut queue) = lane.queue.lock() {
                queue.closed = true;
            }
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
        self.inert(path, pages, None)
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
        self.inert(path, vec![page], Some(catalog))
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
    ) -> super::Opened {
        let grant = Grant::acquire(path.clone()).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut reader = Reader::inert(grant, pages);
        let inner = Arc::get_mut(&mut reader).unwrap();
        inner.revision = revision;
        inner.catalog = catalog;
        // The registry skips retired readers (pid zero).
        reader.lane.pid.store(INERT_PID, Ordering::Release);
        self.entries.lock().unwrap().push(Arc::downgrade(&reader));
        super::Opened::open(path, None, self.clone(), None).unwrap()
    }

    pub(super) fn find(&self, grant: &Grant, revision: &str) -> Option<Arc<Reader>> {
        let mut readers = self.entries.lock().unwrap();
        readers.retain(|reader| reader.strong_count() != 0);
        readers
            .iter()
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
            .filter_map(Weak::upgrade)
            .find(|reader| reader.matches(&grant, &revision))
        {
            return Ok(reader);
        }
        let (lane, worker) = Lane::new(session.process_id().unwrap_or_default());
        // A DjVu reader keeps its page decoded for the tiles and thumbnails.
        let (previews, preview_worker) = djvu.is_none().then(|| Lane::new(0)).unzip();
        let page_count = pages.len();
        let reader = Arc::new(Reader {
            grant: grant.clone(),
            revision,
            pages: std::sync::RwLock::new(pages),
            viewport_pages,
            catalog,
            djvu,
            lane,
            previews,
            asked: AtomicBool::new(false),
        });
        let djvu_restart = reader.djvu.as_ref().map(|view| DjvuRestart {
            epoch: view.counters.epoch,
            page_count,
            components: view.components.clone(),
        });
        if let Some(worker) = preview_worker {
            let (reader, lease) = (Arc::downgrade(&reader), lease.clone());
            thread::Builder::new()
                .name("evb-preview-reader".into())
                .spawn(move || {
                    draw_previews(&reader, &worker, PREVIEW_IDLE);
                    drop(lease);
                })?;
        }
        thread::Builder::new()
            .name("evb-document-reader".into())
            .spawn(move || {
                if let Err(error) = run(session, &grant, djvu_restart, &worker, None) {
                    worker.pid.store(0, Ordering::Release);
                    let mut guard = worker.queue.lock().unwrap();
                    let queue = &mut *guard;
                    for batch in queue.active.drain(..).chain(queue.pending.drain(..)) {
                        deliver(batch.views, Err(error.clone()), None);
                    }
                }
                drop(lease);
            })?;
        readers.push(Arc::downgrade(&reader));
        Ok(reader)
    }
}

impl Reader {
    pub(super) fn pages(&self) -> Vec<PageBox> {
        self.pages.read().unwrap().clone()
    }

    pub(super) fn viewport_pages(&self) -> &[u32] {
        &self.viewport_pages
    }

    fn lanes(&self) -> impl Iterator<Item = &Lane> {
        self.previews.iter().chain([&self.lane])
    }

    pub(super) fn page_count(&self) -> usize {
        self.pages.read().unwrap().len()
    }

    /// Live OS process ID of the document's own `evb-engine view` process, if active.
    pub(crate) fn pid(&self) -> Option<u32> {
        let pid = self.lane.pid.load(Ordering::Acquire);
        (pid != 0).then_some(pid)
    }

    /// Count of in-flight and pending tile/text requests on this reader.
    pub(crate) fn active_requests(&self) -> usize {
        self.lanes()
            .map(|lane| {
                let queue = lane.queue.lock().unwrap();
                queue.active.len() + queue.pending.len()
            })
            .sum()
    }

    /// The pages of queued PDF tiles, and whether each is a preview.
    #[cfg(test)]
    pub(super) fn queued_tiles(&self) -> Vec<(u32, bool)> {
        let queue = self.lane.queue.lock().unwrap();
        queue
            .pending
            .iter()
            .filter_map(|batch| match &batch.demand.work {
                Work::Pdf(tile, _) => Some((tile.page, tile.preview)),
                _ => None,
            })
            .collect()
    }

    /// Requests a clean restart of the `evb-engine view` processes on their
    /// threads without disturbing the document's edits, page, or zoom.
    pub(crate) fn restart(&self) {
        self.lanes().for_each(Lane::restart);
    }

    /// Starts reading `page` before a view can ask for its tiles, which then
    /// name the same `slice`. A reader that already serves a view does nothing.
    pub(super) fn prepare_page(&self, page: u32, slice: Value) {
        if self.djvu.is_some() || self.asked.swap(true, Ordering::AcqRel) {
            return;
        }
        // The reader itself wants the page, so no view leaving can cancel it.
        let (sender, _) = mpsc::channel();
        self.lane.queue.lock().unwrap().submit(
            Demand {
                key: None,
                work: Work::Prepare(page, slice),
                optional_base: false,
            },
            Interest {
                sender: Arc::new(sender),
                generation: 0,
                wanted: true,
            },
        );
        let _ = self.lane.wake.try_send(());
    }

    /// Moves the previews to the document's own process, for good.
    fn take_over_previews(&self) {
        let Some(lane) = &self.previews else { return };
        let mut previews = lane.queue.lock().unwrap();
        previews.closed = true;
        previews.requeue_active();
        let mut queue = self.lane.queue.lock().unwrap();
        if self.pid().is_none() {
            let error = Error::new("ended", "The document reader stopped");
            for batch in previews.pending.drain(..) {
                deliver(batch.views, Err(error.clone()), None);
            }
            return;
        }
        queue.pending.append(&mut previews.pending);
        let _ = self.lane.wake.try_send(());
    }

    fn matches(&self, grant: &Grant, revision: &str) -> bool {
        self.revision == revision && self.grant.same_document(grant)
            && self.djvu.is_some() == crate::djvu::is_djvu(&grant.path)
            // An indirect index grants siblings relative to its own directory.
            && (self.djvu.is_none() || self.grant.path == grant.path)
            && self.lane.pid.load(Ordering::Acquire) != 0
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

    /// Inert reader without an engine process for headless viewport tests.
    #[cfg(test)]
    pub(super) fn inert(grant: Grant, pages: Vec<PageBox>) -> Arc<Self> {
        Arc::new(Self {
            grant,
            revision: "test".into(),
            pages: std::sync::RwLock::new(pages),
            viewport_pages: Arc::from([]),
            catalog: None,
            djvu: None,
            lane: Lane::new(0).0,
            previews: None,
            asked: AtomicBool::new(false),
        })
    }
}

pub(super) struct Message {
    pub reply: Result<Reply, Error>,
    pub rejected: Option<String>,
}

pub(super) struct Client {
    reader: Arc<Reader>,
    sender: Arc<mpsc::Sender<Message>>,
}

struct Interest {
    sender: Arc<mpsc::Sender<Message>>,
    generation: u64,
    wanted: bool,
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

struct Demand {
    key: Option<TileKey>,
    work: Work,
    optional_base: bool,
}

impl Demand {
    /// The PDF page this work reads, unless it is only for a preview.
    fn view_page(&self) -> Option<u32> {
        match &self.work {
            Work::Pdf(tile, _) if !tile.preview => Some(tile.page),
            Work::Prepare(page, _) => Some(*page),
            _ => None,
        }
    }

    /// Whether the preview process can draw it. The document's process holds
    /// the drafts a tile can name, and an underlay waits for its idle time.
    fn only_preview(&self) -> bool {
        !self.optional_base
            && matches!(&self.work, Work::Pdf(tile, drafts) if tile.preview && drafts.is_empty())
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
}

impl Batch {
    fn wanted(&self) -> bool {
        self.views.iter().any(|view| view.wanted)
    }
}

#[derive(Default)]
struct Queue {
    active: VecDeque<Batch>,
    pending: VecDeque<Batch>,
    /// The reader is gone, and with it everybody who could want a reply. Or
    /// this is the preview queue, and the document's process draws them.
    closed: bool,
}

impl Queue {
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
            self.pending.push_back(Batch {
                demand: Arc::new(demand),
                views: vec![view],
            });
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
        self.pending.push_back(Batch {
            demand: Arc::new(demand),
            views: vec![view],
        });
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

    fn next(&mut self) -> Option<Arc<Demand>> {
        let batch = self.pending.pop_front()?;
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
    }
}

fn same_tile(current: &TileKey, key: &TileKey) -> bool {
    let mut current = current.clone();
    current.document = 0;
    current == *key
}

impl Client {
    pub fn process_id(&self) -> u32 {
        self.reader.lane.pid.load(Ordering::Acquire)
    }

    fn withdraw(&self, plan: Option<&[TileKey]>) {
        // Previews first: they can move to the document's queue meanwhile.
        for lane in self.reader.lanes() {
            lane.queue.lock().unwrap().withdraw(&self.sender, plan);
        }
    }

    pub fn plan(&self, plan: &[TileKey]) {
        self.withdraw(Some(plan));
    }

    fn submit(&self, work: Work, key: Option<TileKey>, generation: u64) -> Result<(), Error> {
        self.submit_work(work, key, generation, false).map(|_| ())
    }

    fn submit_work(
        &self,
        work: Work,
        mut key: Option<TileKey>,
        generation: u64,
        optional_base: bool,
    ) -> Result<bool, Error> {
        // The reader already identifies the document. This field is just
        // the view's local open sequence and can differ across windows.
        if let Some(key) = &mut key {
            key.document = 0;
        }
        self.reader.asked.store(true, Ordering::Release);
        let demand = Demand {
            key,
            work,
            optional_base,
        };
        let view = Interest {
            sender: self.sender.clone(),
            generation,
            wanted: true,
        };
        if demand.only_preview()
            && let Some(lane) = &self.reader.previews
        {
            let mut queue = lane.queue.lock().unwrap();
            if !queue.closed {
                queue.submit(demand, view);
                let _ = lane.wake.try_send(());
                return Ok(true);
            }
        }
        let mut queue = self.reader.lane.queue.lock().unwrap();
        if self.process_id() == 0 {
            return Err(Error::new("ended", "The document reader stopped"));
        }
        if optional_base {
            if !queue.try_submit_base(demand, view) {
                return Ok(false);
            }
        } else {
            queue.submit(demand, view);
        }
        match self.reader.lane.wake.try_send(()) {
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
    ) -> Result<(), Error> {
        let generation = tile.generation;
        self.submit(Work::Pdf(tile, appearances), Some(key), generation)
    }

    pub fn render_djvu(&self, key: TileKey, generation: u64) -> Result<(), Error> {
        self.submit(Work::Djvu, Some(key), generation)
    }

    pub fn try_render_base(
        &self,
        key: TileKey,
        tile: TileRequest,
        appearances: Vec<Arc<Appearance>>,
    ) -> Result<bool, Error> {
        let generation = tile.generation;
        self.submit_work(Work::Pdf(tile, appearances), Some(key), generation, true)
    }

    pub fn try_render_djvu_base(&self, key: TileKey, generation: u64) -> Result<bool, Error> {
        self.submit_work(Work::Djvu, Some(key), generation, true)
    }

    pub fn read_viewer_data(&self, generation: u64, query: Value) -> Result<(), Error> {
        self.submit(Work::Text(query), None, generation)
    }

    pub fn read_djvu(&self, generation: u64, task: Value) -> Result<(), Error> {
        self.submit(Work::DjvuText(task), None, generation)
    }

    pub fn release(&self) -> Result<(), Error> {
        self.submit(Work::Release, None, 0)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.withdraw(None);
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
            Ok(Reply::Tile(tile)) => tile.generation = view.generation,
            Ok(Reply::DjvuTile(tile)) => tile.generation = view.generation,
            Ok(Reply::Data { generation, .. }) => *generation = view.generation,
            Ok(Reply::Failed { generation, .. }) => *generation = Some(view.generation),
            _ => {}
        }
        let _ = view.sender.send(Message {
            reply,
            rejected: rejected.clone(),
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
        (Work::Pdf(tile, _), Reply::Tile(answer)) => {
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

/// Answers the queue until nobody can ask, or for `idle` nobody did. After an
/// error the process is gone and the queue still holds what it owed.
fn run(
    mut session: Session,
    grant: &Grant,
    djvu_restart: Option<DjvuRestart>,
    worker: &Worker,
    idle: Option<Duration>,
) -> Result<(), Error> {
    let Worker {
        queue,
        wake,
        pid,
        restart_requested,
    } = worker;
    let max_in_flight = PIPELINE_DEPTH;
    let mut serial = 0u64;
    let mut in_flight: VecDeque<InFlight> = VecDeque::new();
    loop {
        loop {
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
                    None => session.restart(),
                    Some(djvu) => restart_djvu(&mut session, grant, djvu),
                };
                in_flight.clear();
                restarted?;
                pid.store(session.process_id().unwrap_or_default(), Ordering::Release);
                queue.lock().unwrap().requeue_active();
            }
            // Fill the pipeline with eligible tile requests up to max_in_flight.
            let mut send_error: Option<Error> = None;
            while in_flight.len() < max_in_flight {
                let next_demand = {
                    let mut guard = queue.lock().unwrap();
                    let eligible = guard
                        .pending
                        .front()
                        .is_some_and(|batch| can_pipeline(&batch.demand, &session));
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
                let mut result = result;
                if let (Some(djvu), Ok(Reply::DjvuTile(tile))) = (&djvu_restart, &mut result) {
                    tile.counters.epoch = djvu.epoch;
                }
                if let Err(error) = &result {
                    let error = error.clone();
                    let restarted = match &djvu_restart {
                        _ if error.code == "closed" => false,
                        // Only the document's own process reports a crash.
                        None if idle.is_some() && error.code != "cancelled" => false,
                        None => grant.recheck().and_then(|()| session.restart()).is_ok(),
                        Some(djvu) if error.code == "cancelled" => {
                            restart_djvu(&mut session, grant, djvu).is_ok()
                        }
                        Some(_) => false,
                    };
                    if !restarted {
                        return Err(error);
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
                    deliver(front_batch.views, result, None);
                    // Re-queue still-wanted pipelined entries onto the fresh session.
                    let mut guard = queue.lock().unwrap();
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
                let restarted = match &djvu_restart {
                    _ if error.code == "closed" => false,
                    None => grant.recheck().and_then(|()| session.restart()).is_ok(),
                    // Cancel an abandoned DjVu decode like a PDF one after
                    // re-verifying the index and every sibling witness (V-R17).
                    Some(djvu) if error.code == "cancelled" => {
                        restart_djvu(&mut session, grant, djvu).is_ok()
                    }
                    Some(_) => false,
                };
                if !restarted {
                    return Err(error.clone());
                }
                pid.store(session.process_id().unwrap_or_default(), Ordering::Release);
            }
            let batch = queue.lock().unwrap().active.pop_front().unwrap();
            deliver(batch.views, result, rejected);
        }
        let more = match idle {
            Some(idle) => wake.recv_timeout(idle).is_ok(),
            None => wake.recv().is_ok(),
        };
        if !more {
            break;
        }
    }
    let _ = session.close();
    Ok(())
}

/// Draws previews in a process of their own, which runs only while there are
/// some. When it cannot, the document's process draws them from then on.
fn draw_previews(reader: &Weak<Reader>, worker: &Worker, idle: Duration) {
    while worker.wake.recv().is_ok() {
        // There is no process to restart yet.
        worker.restart_requested.store(false, Ordering::Release);
        if worker.queue.lock().unwrap().pending.is_empty() {
            continue;
        }
        let Some((grant, revision)) = reader
            .upgrade()
            .map(|reader| (reader.grant.clone(), reader.revision.clone()))
        else {
            return;
        };
        let drawn = grant
            .recheck()
            .and_then(|()| Session::open(grant.path.clone(), revision))
            .and_then(|session| {
                let pid = session.process_id().unwrap_or_default();
                worker.pid.store(pid, Ordering::Release);
                run(session, &grant, None, worker, Some(idle))
            });
        worker.pid.store(0, Ordering::Release);
        if drawn.is_err() {
            if let Some(reader) = reader.upgrade() {
                reader.take_over_previews();
            }
            return;
        }
    }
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
    loop {
        if let Some(result) = session.next(POLL_STEP) {
            match result? {
                Reply::Opened | Reply::DjvuOpened(_) | Reply::Released => continue,
                answer => {
                    let front = in_flight.front().expect("non-empty pipeline");
                    if reply_matches(&front.demand, front.serial, &answer) {
                        return Ok(answer);
                    }
                    return Err(Error::new(
                        "protocol",
                        "The engine answered a different request",
                    ));
                }
            }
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
        if front
            .cancel_sent
            .is_some_and(|sent_at| sent_at.elapsed() >= drain)
        {
            return Err(Error::new("cancelled", "No view still needs this decode"));
        }
        if front.started.elapsed() >= TIMEOUT {
            return Err(Error::new("timeout", "The view process did not answer"));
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
        if let Some(result) = session.next(POLL_STEP) {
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
        let draw = |generation| {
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
            client.render(key, tile, Vec::new()).unwrap();
            let message = replies.recv_timeout(Duration::from_secs(30)).unwrap();
            let Reply::Tile(tile) = message.reply.unwrap() else {
                panic!("expected the page")
            };
            tile.pixels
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
        thread::sleep(Duration::from_millis(500));
        assert_eq!(reader.pid(), second);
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
        let engine = session.replies_for_test();
        let decode = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            let Ok(Reply::Tile(mut tile)) = raster() else {
                unreachable!()
            };
            tile.generation = 1;
            engine.send((1, Ok(Reply::Tile(tile)))).unwrap();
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
        queue.withdraw(&sender, Some(&[]));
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
            .render(key, TileRequest { page: 1, ..tile }, Vec::new())
            .unwrap();
        let reply = replies.recv_timeout(Duration::from_secs(30)).unwrap().reply;
        assert!(matches!(reply, Ok(Reply::Tile(Tile { reused: true, .. }))));
        drop((client, opened));
        assert!(readers.entries.lock().unwrap()[0].upgrade().is_none());
    }

    fn preview() -> (TileKey, TileRequest) {
        let Work::Pdf(tile, _) = demand().work else {
            unreachable!()
        };
        let mut key = key(1);
        key.page = 1;
        let tile = TileRequest {
            generation: 7,
            page: 1,
            preview: true,
            ..tile
        };
        (key, tile)
    }

    /// An open document without processes, its file and both workers.
    fn idle_reader(dir: &std::path::Path, file: &[u8]) -> (Arc<Reader>, Worker, Worker) {
        let path = dir.join("previews.pdf");
        std::fs::write(&path, file).unwrap();
        let mut reader = Reader::inert(Grant::acquire(path.clone()).unwrap(), Vec::new());
        let inner = Arc::get_mut(&mut reader).unwrap();
        inner.revision = crate::engine::file_revision(&path).unwrap();
        let (lane, worker) = Lane::new(INERT_PID);
        let (previews, preview_worker) = Lane::new(0);
        (inner.lane, inner.previews) = (lane, Some(previews));
        (reader, worker, preview_worker)
    }

    #[test]
    fn a_preview_never_waits_in_the_queue_of_the_page_in_view() {
        let dir = tempfile::tempdir().unwrap();
        let (reader, worker, previews) = idle_reader(dir.path(), b"one");
        let (client, _replies) = reader.subscribe();
        let (key, tile) = preview();
        client.render(key.clone(), tile, Vec::new()).unwrap();
        let page = TileRequest {
            preview: false,
            ..preview().1
        };
        client.render(key, page, Vec::new()).unwrap();
        assert_eq!(reader.queued_tiles(), [(1, false)]);
        assert_eq!(worker.queue.lock().unwrap().pending.len(), 1);
        assert_eq!(previews.queue.lock().unwrap().pending.len(), 1);
        assert_eq!(reader.active_requests(), 2);
        // A view that moves away or closes withdraws both.
        client.plan(&[]);
        assert_eq!(reader.active_requests(), 0);
    }

    #[test]
    fn the_document_process_draws_previews_that_have_none() {
        let dir = tempfile::tempdir().unwrap();
        let (reader, _worker, previews) = idle_reader(dir.path(), b"one");
        let (client, replies) = reader.subscribe();
        let (key, tile) = preview();
        client.render(key, tile, Vec::new()).unwrap();
        // No process may open a file that is not the one opened any more.
        std::fs::write(&reader.grant.path, b"changed").unwrap();
        draw_previews(&Arc::downgrade(&reader), &previews, Duration::ZERO);
        assert_eq!(reader.queued_tiles(), [(1, true)]);
        let (mut key, mut tile) = preview();
        (key.page, tile.page) = (2, 2);
        client.render(key, tile, Vec::new()).unwrap();
        assert_eq!(reader.queued_tiles(), [(1, true), (2, true)]);
        assert!(replies.try_recv().is_err(), "nothing was reported lost");
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_draws_a_preview_beside_the_page_and_ends_when_idle() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/release/packaged-core-smoke.pdf");
        let file = std::fs::read(&fixture).unwrap();
        let opened =
            crate::viewport::Opened::open(fixture, None, Readers::default(), None).unwrap();
        let reader = opened.reader.clone();
        let (client, replies) = reader.subscribe();
        let previews = reader.previews.as_ref().unwrap();
        assert_eq!(previews.pid.load(Ordering::Acquire), 0, "none yet");
        for _ in 0..2 {
            let (key, tile) = preview();
            client.render(key, tile, Vec::new()).unwrap();
            let reply = replies.recv_timeout(Duration::from_secs(30)).unwrap().reply;
            assert!(matches!(reply, Ok(Reply::Tile(Tile { generation: 7, .. }))));
            let pid = previews.pid.load(Ordering::Acquire);
            assert!(pid != 0 && Some(pid) != reader.pid());
            reader.restart();
        }
        // The same worker with no patience ends its process and starts another.
        let dir = tempfile::tempdir().unwrap();
        let (reader, _worker, worker) = idle_reader(dir.path(), &file);
        let running = reader.previews.as_ref().unwrap().pid.clone();
        let weak = Arc::downgrade(&reader);
        let ended = thread::spawn(move || draw_previews(&weak, &worker, Duration::ZERO));
        let (client, replies) = reader.subscribe();
        for _ in 0..2 {
            let (key, tile) = preview();
            client.render(key, tile, Vec::new()).unwrap();
            let reply = replies.recv_timeout(Duration::from_secs(30)).unwrap().reply;
            assert!(matches!(reply, Ok(Reply::Tile(_))));
            let since = Instant::now();
            while running.load(Ordering::Acquire) != 0 {
                assert!(since.elapsed() < Duration::from_secs(10), "still running");
                thread::sleep(POLL_STEP);
            }
        }
        drop((client, reader));
        ended.join().unwrap();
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
            queue.withdraw(&sender, Some(&[]));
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
            },
            interest(3).0,
        );
        assert!(!queue.active[0].wanted());
        assert!(matches!(queue.next().unwrap().work, Work::Text(_)));
    }
}
