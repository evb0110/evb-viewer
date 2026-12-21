//! One engine per open revision. A view owns a subscription, not the
//! request which happened to start a decode. Only the worker touches the
//! pipe. It never holds the queue lock across IO, pixel copies or a restart.
use super::{Error, Grant, PageBox, Reply, Session, TileKey, TileRequest};
use crate::{
    pilot_edit::Appearance,
    store::lease::ReadLease,
    viewport_djvu::{self, Djvu},
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(60);

/// Cold opens and checkpoint restores can race. Keep weak entries so the
/// last tab, including a failed or cancelled open, releases the process.
#[derive(Clone, Default)]
pub(crate) struct Readers(Arc<Mutex<Vec<Weak<Reader>>>>);

pub(super) struct Reader {
    grant: Grant,
    revision: String,
    pub pages: Vec<PageBox>,
    pub catalog: Option<crate::engine::PdfCatalog>,
    pub djvu: Option<Djvu>,
    queue: Arc<Mutex<Queue>>,
    wake: mpsc::SyncSender<()>,
    pid: Arc<AtomicU32>,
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
        let grant = Grant::acquire(path.clone()).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut reader = Reader::inert(grant, pages);
        Arc::get_mut(&mut reader).unwrap().revision = revision;
        // The registry skips retired readers (pid zero).
        reader.pid.store(INERT_PID, Ordering::Release);
        self.0.lock().unwrap().push(Arc::downgrade(&reader));
        super::Opened::open(path, None, self.clone(), None).unwrap()
    }

    pub(super) fn find(&self, grant: &Grant, revision: &str) -> Option<Arc<Reader>> {
        let mut readers = self.0.lock().unwrap();
        readers.retain(|reader| reader.strong_count() != 0);
        readers
            .iter()
            .filter_map(Weak::upgrade)
            .find(|reader| reader.matches(grant, revision))
    }

    pub(super) fn register(
        &self,
        grant: Grant,
        revision: String,
        pages: Vec<PageBox>,
        djvu: Option<Djvu>,
        session: Session,
        lease: Option<Arc<ReadLease>>,
    ) -> Result<Arc<Reader>, Error> {
        // Resolve /OpenAction on the open worker, before the first frame and
        // outside the registry lock. All linked views share this revision.
        let catalog = if djvu.is_none() {
            crate::engine::read_pdf_catalog(&grant.path).ok()
        } else {
            None
        };
        let mut readers = self.0.lock().unwrap();
        if let Some(reader) = readers
            .iter()
            .filter_map(Weak::upgrade)
            .find(|reader| reader.matches(&grant, &revision))
        {
            return Ok(reader);
        }
        let (wake, receiver) = mpsc::sync_channel(1);
        let queue = Arc::new(Mutex::new(Queue::default()));
        let pid = Arc::new(AtomicU32::new(session.process_id().unwrap_or_default()));
        let reader = Arc::new(Reader {
            grant: grant.clone(),
            revision,
            pages,
            catalog,
            djvu,
            queue: queue.clone(),
            wake,
            pid: pid.clone(),
        });
        let pdf = reader.djvu.is_none();
        thread::Builder::new()
            .name("evb-document-reader".into())
            .spawn(move || {
                run(session, &grant, pdf, &queue, receiver, &pid);
                drop(lease);
            })?;
        readers.push(Arc::downgrade(&reader));
        Ok(reader)
    }
}

impl Reader {
    fn matches(&self, grant: &Grant, revision: &str) -> bool {
        self.revision == revision && self.grant.same_document(grant)
            && self.djvu.is_some() == crate::djvu::is_djvu(&grant.path)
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

    /// Inert reader without an engine process for headless viewport tests.
    #[cfg(test)]
    pub(super) fn inert(grant: Grant, pages: Vec<PageBox>) -> Arc<Self> {
        let (wake, _) = mpsc::sync_channel(1);
        Arc::new(Self {
            grant,
            revision: "test".into(),
            pages,
            catalog: None,
            djvu: None,
            queue: Arc::new(Mutex::new(Queue::default())),
            wake,
            pid: Arc::new(AtomicU32::new(0)),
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
    Djvu,
    Text(Value),
    /// A `djvu-read` task on the open DjVu document (M16 search zones).
    DjvuText(Value),
    Release,
}

struct Demand {
    key: Option<TileKey>,
    work: Work,
}

impl Demand {
    fn shared_with(&self, other: &Self) -> bool {
        self.key.is_some()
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
    active: Option<Batch>,
    pending: VecDeque<Batch>,
}

impl Queue {
    fn submit(&mut self, demand: Demand, view: Interest) {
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
    }

    fn next(&mut self) -> Option<Arc<Demand>> {
        self.active = self.pending.pop_front();
        self.active.as_ref().map(|batch| batch.demand.clone())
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
        self.reader.pid.load(Ordering::Acquire)
    }

    pub fn plan(&self, plan: &[TileKey]) {
        self.reader
            .queue
            .lock()
            .unwrap()
            .withdraw(&self.sender, Some(plan));
    }

    fn submit(&self, work: Work, mut key: Option<TileKey>, generation: u64) -> Result<(), Error> {
        // The reader already identifies the document. This field is just
        // the view's local open sequence and can differ across windows.
        if let Some(key) = &mut key {
            key.document = 0;
        }
        let mut queue = self.reader.queue.lock().unwrap();
        if self.process_id() == 0 {
            return Err(Error::new("ended", "The document reader stopped"));
        }
        queue.submit(
            Demand { key, work },
            Interest {
                sender: self.sender.clone(),
                generation,
                wanted: true,
            },
        );
        match self.reader.wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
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

fn run(
    mut session: Session,
    grant: &Grant,
    pdf: bool,
    queue: &Mutex<Queue>,
    wake: mpsc::Receiver<()>,
    pid: &AtomicU32,
) {
    let mut serial = 0;
    while wake.recv().is_ok() {
        loop {
            let demand = queue.lock().unwrap().next();
            let Some(demand) = demand else { break };
            serial += 1;
            let result = execute(&mut session, &demand, serial, queue, pdf);
            let rejected = session.rejected_appearance().map(str::to_owned);
            if let Err(error) = &result {
                // Sibling grants can't prove an indirect DjVu stayed at the
                // same epoch. Only PDF may restart on the pinned revision.
                if !pdf || grant.recheck().and_then(|()| session.restart()).is_err() {
                    drop(session);
                    pid.store(0, Ordering::Release);
                    let mut queue = queue.lock().unwrap();
                    let active = queue.active.take();
                    for batch in active.into_iter().chain(queue.pending.drain(..)) {
                        deliver(batch.views, Err(error.clone()), None);
                    }
                    return;
                }
                pid.store(session.process_id().unwrap_or_default(), Ordering::Release);
            }
            let batch = queue.lock().unwrap().active.take().unwrap();
            deliver(batch.views, result, rejected);
        }
    }
    let _ = session.close();
}

/// Wait only while an operation is outstanding. Give an unwanted PDF a
/// short chance to drain, then restart before returning its reservation.
fn execute(
    session: &mut Session,
    demand: &Demand,
    serial: u64,
    queue: &Mutex<Queue>,
    pdf: bool,
) -> Result<Reply, Error> {
    let deadline = Instant::now() + TIMEOUT;
    let next = |session: &mut Session| loop {
        if let Some(result) = session.next(Duration::from_millis(75)) {
            match result? {
                Reply::Opened => continue,
                Reply::Released if !matches!(demand.work, Work::Release) => continue,
                answer => return Ok(answer),
            }
        }
        if pdf
            && queue
                .lock()
                .unwrap()
                .active
                .as_ref()
                .is_none_or(|batch| !batch.wanted())
        {
            return Err(Error::new("cancelled", "No view still needs this decode"));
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
        Work::Text(query) => session.read_viewer_data(serial, query.clone())?,
        Work::DjvuText(task) => session.read_djvu(serial, task.clone())?,
        Work::Release => session.release()?,
    }
    let reply = next(session)?;
    let matches = match (&demand.work, &reply) {
        (_, Reply::Failed { .. }) | (Work::Release, Reply::Released) => true,
        (Work::Text(_) | Work::DjvuText(_), Reply::Data { generation, .. }) => {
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
    };
    if matches {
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
            work: Work::Pdf(
                TileRequest {
                    generation: 0,
                    page: 3,
                    matrix: [1., 0., 0., 1., 0., 0.],
                    width: 1,
                    height: 1,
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
        let batch = queue.active.take().unwrap();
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
        assert!(queue.active.as_ref().unwrap().wanted());
        for (sender, rx, tiles, _) in &mut receivers {
            tiles.plan(vec![], &mut ledger);
            queue.withdraw(sender, Some(&[]));
            queue.withdraw(sender, Some(&[]));
            assert!(rx.try_recv().is_err());
        }
        assert_eq!(ledger.leases(), 2);
        assert!(!queue.active.as_ref().unwrap().wanted());
        let (later, returned) = interest(16);
        queue.submit(demand(), later);
        assert_eq!(queue.pending.len(), 1);
        deliver(queue.active.take().unwrap().views, raster(), None);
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
        deliver(queue.active.take().unwrap().views, raster(), None);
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
}
