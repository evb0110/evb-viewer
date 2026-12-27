//! Work on the user's files that no job supervisor drives.
//!
//! A network drive can hold a call for good. On the shared executor a few such calls take every worker, and
//! then no document opens and no window draws. Here each piece of work has a thread of its own, and their
//! number is limited. What waits in one folder never takes the places of another one: a folder cannot
//! have all of them, and work that takes long gives its place up while it goes on.
pub(crate) mod volume;

use crate::store::gate;
use futures::{FutureExt as _, channel::oneshot};
use gpui::BackgroundExecutor;
use std::{
    collections::VecDeque,
    future::Future,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Mutex, PoisonError},
    task::{Context, Poll},
    thread,
    time::{Duration, Instant},
};

/// Work that runs longer than this no longer keeps other work waiting.
const LONG: Duration = Duration::from_secs(2);
/// All threads, whatever they wait for.
const MOST: usize = 64;
/// Those of them that only files on a disk of this computer get (`volume::is_local`). Silent drives never
/// have them all, however many folders they show.
const RESERVE: usize = 16;
/// How many files at once are asked where they are.
const ASKED: usize = 4;
/// An answer that does not come takes a thread for good, but its place only for as long as `LONG`. These are all
/// such threads.
const MOST_ASKED: usize = 32;

/// Whether a call runs in the folder of a user's file or in a document's own local store lane.
pub(crate) enum Lane {
    Folder(PathBuf),
    Local(PathBuf),
}

impl From<PathBuf> for Lane {
    fn from(file: PathBuf) -> Self {
        Self::Folder(file)
    }
}

type Work = Box<dyn FnOnce() + Send>;

struct Running {
    id: u64,
    folder: PathBuf,
    since: Instant,
    #[cfg(windows)]
    thread: Option<thread::JoinHandle<()>>,
}

/// A folder with a file that is asked now where it is.
struct Asked {
    folder: PathBuf,
    since: Instant,
    #[cfg(windows)]
    thread: Option<thread::JoinHandle<()>>,
}

struct Waiting {
    id: u64,
    file: PathBuf,
    folder: PathBuf,
    work: Work,
    place: Place,
}

/// Asked only once the last places are given out. Nothing but `Local` gets one of those.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Unknown,
    Local,
    Elsewhere,
}

struct Lanes {
    is_local: fn(&Path) -> bool,
    next: u64,
    /// How many can run at once before the first takes long.
    places: usize,
    long: Duration,
    waiting: VecDeque<Waiting>,
    running: Vec<Running>,
    asked: Vec<Asked>,
    /// A thread looks again when the next one of `running` has taken long.
    is_watched: bool,
}

impl Lanes {
    const fn new(places: usize, long: Duration, is_local: fn(&Path) -> bool) -> Self {
        Self {
            is_local,
            next: 0,
            places,
            long,
            waiting: VecDeque::new(),
            running: Vec::new(),
            asked: Vec::new(),
            is_watched: false,
        }
    }

    fn take(&mut self) -> Option<(u64, PathBuf, Place, Work)> {
        let fresh = self.running.iter();
        let fresh = fresh.filter(|run| run.since.elapsed() < self.long).count();
        if self.running.len() >= MOST || fresh >= self.places {
            return None;
        }
        let in_folder = |folder: &Path| {
            let running = self.running.iter();
            running.filter(|run| run.folder == folder).count()
        };
        let is_reserved = self.running.len() >= MOST - RESERVE;
        let place = (0..self.waiting.len()).find(|&place| {
            if in_folder(&self.waiting[place].folder) + 1 >= self.places {
                return false;
            }
            !is_reserved || self.waiting[place].place == Place::Local
        })?;
        let Waiting {
            id,
            file,
            folder,
            work,
            place,
        } = self.waiting.remove(place)?;
        self.running.push(Running {
            id,
            folder,
            since: Instant::now(),
            #[cfg(windows)]
            thread: None,
        });
        Some((id, file, place, work))
    }

    fn wait(&mut self, lane: Lane, work: Work) -> u64 {
        let (file, place) = match lane {
            Lane::Folder(file) => (file, Place::Unknown),
            Lane::Local(file) => (file, Place::Local),
        };
        self.next += 1;
        let id = self.next;
        self.waiting.push_back(Waiting {
            id,
            folder: folder(file.clone()),
            file,
            work,
            place,
        });
        id
    }

    /// What has to be asked where it is, as only the last places are left.
    fn ask(&mut self) -> Option<(u64, PathBuf, PathBuf)> {
        let asked = &self.asked;
        let fresh = (asked.iter())
            .filter(|asked| asked.since.elapsed() < self.long)
            .count();
        if self.running.len() < MOST - RESERVE || fresh >= ASKED || asked.len() >= MOST_ASKED {
            return None;
        }
        let is_asked = |folder: &Path| asked.iter().any(|asked| asked.folder == folder);
        let next = (self.waiting.iter())
            .find(|next| next.place == Place::Unknown && !is_asked(&next.folder))?;
        let next = (next.id, next.file.clone(), next.folder.clone());
        self.asked.push(Asked {
            folder: next.2.clone(),
            since: Instant::now(),
            #[cfg(windows)]
            thread: None,
        });
        Some(next)
    }

    /// When the next of `running` or `asked` gives its place up.
    fn next_free(&self) -> Option<Duration> {
        let running = self.running.iter().map(|run| run.since);
        let since = running.chain(self.asked.iter().map(|asked| asked.since));
        since
            .filter_map(|since| self.long.checked_sub(since.elapsed()))
            .min()
    }
}

static LANES: Mutex<Lanes> = Mutex::new(Lanes::new(0, LONG, volume::is_local));

fn lock(lanes: &Mutex<Lanes>) -> std::sync::MutexGuard<'_, Lanes> {
    lanes.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file alone in its folder counts as one, so a path without a folder has its own place too.
fn folder(file: PathBuf) -> PathBuf {
    file.parent().map(Path::to_owned).unwrap_or(file)
}

fn submit(lanes: &'static Mutex<Lanes>, lane: Lane, work: Work) -> u64 {
    let id = lock(lanes).wait(lane, work);
    start(lanes);
    id
}

/// Starts what has a place.
fn start(lanes: &'static Mutex<Lanes>) {
    let mut held = lock(lanes);
    // The app ends, and `let_go` gives up what runs by now.
    if gate::is_closed() {
        return;
    }
    if held.places == 0 {
        // As many as the shared executor would run, and enough that three silent places leave one.
        held.places = thread::available_parallelism().map_or(4, |cores| cores.get().clamp(4, 16));
    }
    while let Some((id, file, place, work)) = held.take() {
        let cell = std::sync::Arc::new(Mutex::new(Some(work)));
        let given = cell.clone();
        let thread = thread::Builder::new()
            .name("evb-file".into())
            .spawn(move || {
                let work = given.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(work) = work {
                    work();
                }
                lock(lanes).running.retain(|run| run.id != id);
                start(lanes);
            });
        match thread {
            #[cfg(windows)]
            Ok(thread) => {
                if let Some(run) = held.running.iter_mut().find(|run| run.id == id) {
                    run.thread = Some(thread);
                }
            }
            #[cfg(not(windows))]
            Ok(_) => {}
            Err(error) => {
                // The next start tries again: when another thread ends, or below.
                stderr_line!("evb-viewer-next: no thread for work on a file: {error}");
                held.running.retain(|run| run.id != id);
                let work = cell.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(work) = work {
                    let folder = folder(file.clone());
                    held.waiting.push_front(Waiting {
                        id,
                        file,
                        folder,
                        work,
                        place,
                    });
                }
                break;
            }
        }
    }
    // Links are read for the answer, and a disk that fails or is overlaid can hold that for good: so never
    // under the lock.
    let is_local = held.is_local;
    while let Some((id, file, folder)) = held.ask() {
        let asked = folder.clone();
        let asker = thread::Builder::new()
            .name("evb-file-place".into())
            .spawn(move || {
                let is_local = is_local(&file);
                let mut held = lock(lanes);
                held.asked.retain(|it| it.folder != asked);
                if let Some(next) = held.waiting.iter_mut().find(|next| next.id == id) {
                    next.place = if is_local {
                        Place::Local
                    } else {
                        Place::Elsewhere
                    };
                }
                drop(held);
                start(lanes);
            });
        match asker {
            #[cfg(windows)]
            Ok(thread) => {
                if let Some(asked) = held.asked.iter_mut().find(|it| it.folder == folder) {
                    asked.thread = Some(thread);
                }
            }
            #[cfg(not(windows))]
            Ok(_) => {}
            Err(_) => {
                held.asked.retain(|it| it.folder != folder);
                break;
            }
        }
    }
    if held.waiting.is_empty() || held.is_watched {
        return;
    }
    let wait = held.next_free().unwrap_or(held.long);
    let watch = thread::Builder::new()
        .name("evb-file-watch".into())
        .stack_size(128 << 10)
        .spawn(move || {
            thread::sleep(wait + Duration::from_millis(10));
            lock(lanes).is_watched = false;
            start(lanes);
        });
    held.is_watched = watch.is_ok();
}

/// Cancels a queued job before it is admitted to a worker thread.
#[derive(Clone, Copy)]
pub(crate) struct Cancel(Option<(&'static Mutex<Lanes>, u64)>);

impl Cancel {
    /// Removes the job from the queue if not yet admitted, dropping captures off the calling
    /// thread and outside the lock. Returns `true` iff it never ran and never will.
    pub(crate) fn cancel(&self) -> bool {
        Self::cancel_all(&[*self])
    }

    /// Close or Quit must not cancel the first document if another started writing.
    /// Linked views can name the same queue entry more than once.
    pub(crate) fn cancel_all(batch: &[Self]) -> bool {
        let Some(first) = batch.first() else {
            return true;
        };
        let Some((lanes, _)) = first.0 else {
            return false;
        };
        let removed = {
            let mut held = lock(lanes);
            let mut indices = Vec::with_capacity(batch.len());
            for cancel in batch {
                let Some((owner, id)) = cancel.0 else {
                    return false;
                };
                if !std::ptr::eq(owner, lanes) {
                    return false;
                }
                let Some(index) = held.waiting.iter().position(|w| w.id == id) else {
                    return false;
                };
                indices.push(index);
            }
            indices.sort_unstable();
            indices.dedup();
            indices
                .into_iter()
                .rev()
                .map(|i| held.waiting.remove(i).unwrap())
                .collect::<Vec<_>>()
        };
        crate::worker::run("evb-file-drop", move |_| drop(removed));
        true
    }

    pub(crate) fn is_queued(&self) -> bool {
        self.0
            .is_some_and(|(lanes, id)| lock(lanes).waiting.iter().any(|w| w.id == id))
    }
}

pub(crate) struct Cancellable<T>(Pin<Box<dyn Future<Output = Option<T>> + Send>>, Cancel);

impl<T> Future for Cancellable<T> {
    type Output = Option<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let out = self.0.as_mut().poll(cx);
        if out.is_ready() {
            self.1.0 = None;
        }
        out
    }
}

impl<T> Drop for Cancellable<T> {
    fn drop(&mut self) {
        self.1.cancel();
    }
}

/// The result of `run`. Dropped, it takes back work that has not begun.
pub(crate) struct Answer<T>(Cancellable<T>);

impl<T> Answer<T> {
    fn immediate<F: Future<Output = T> + Send + 'static>(future: F) -> Self {
        Self(Cancellable(
            Box::pin(async move { Some(future.await) }),
            Cancel(None),
        ))
    }

    pub(crate) fn cancellable(self) -> (Cancel, Cancellable<T>) {
        (self.0.1, self.0)
    }
}

impl<T> Future for Answer<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        Pin::new(&mut self.0)
            .poll(cx)
            .map(|done| done.expect("work on a file ended without an answer"))
    }
}

/// Runs `work`, which uses `lane`, on a thread of its own. The window thread and the shared
/// executor never touch a file of the user themselves.
pub(crate) fn run<T: Send + 'static>(
    lane: impl Into<Lane>,
    executor: &BackgroundExecutor,
    work: impl FnOnce() -> T + Send + 'static,
) -> Answer<T> {
    let lane = lane.into();
    #[cfg(test)]
    if let Some(lanes) = TEST_LANES.with(std::cell::Cell::get) {
        return run_on(lanes, lane, work);
    }
    // GPUI's test scheduler does not wait for other threads.
    if cfg!(test) {
        return Answer::immediate(executor.spawn(async move { work() }));
    }
    run_on(&LANES, lane, work)
}

fn run_on<T: Send + 'static>(
    lanes: &'static Mutex<Lanes>,
    lane: Lane,
    work: impl FnOnce() -> T + Send + 'static,
) -> Answer<T> {
    let (tx, rx) = oneshot::channel();
    let work = Box::new(move || {
        if !tx.is_canceled() {
            let _ = tx.send(panic::catch_unwind(AssertUnwindSafe(work)));
        }
    });
    let id = submit(lanes, lane, work);
    answer(rx, Cancel(Some((lanes, id))))
}

fn answer<T: Send + 'static>(
    rx: oneshot::Receiver<thread::Result<T>>,
    cancel: Cancel,
) -> Answer<T> {
    let fut = Box::pin(async move {
        rx.await
            .ok()
            .map(|done| done.unwrap_or_else(|panic| panic::resume_unwind(panic)))
    });
    Answer(Cancellable(fut, cancel))
}

/// The threads of `run_apart`, for `let_go`.
#[cfg(windows)]
static APART: Mutex<Vec<thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// Runs `work` on a thread of its own at once, whatever else waits. For the drafts and the Save of a document:
/// they are written while every place is taken, and there is never more than one of each for a document.
pub(crate) fn run_apart<T: Send + 'static>(
    executor: &BackgroundExecutor,
    work: impl FnOnce() -> T + Send + 'static,
) -> Answer<T> {
    if cfg!(test) {
        return Answer::immediate(executor.spawn(async move { work() }));
    }
    #[cfg(windows)]
    let mut apart = APART.lock().unwrap_or_else(PoisonError::into_inner);
    // The app ends, and `let_go` gives up what runs by now. Nobody waits for an answer any more.
    if gate::is_closed() {
        return Answer::immediate(std::future::pending());
    }
    let (tx, rx) = oneshot::channel();
    let work = move || {
        let _ = tx.send(panic::catch_unwind(AssertUnwindSafe(work)));
    };
    let cell = std::sync::Arc::new(Mutex::new(Some(work)));
    let given = cell.clone();
    let take = |cell: &Mutex<Option<_>>| cell.lock().unwrap_or_else(PoisonError::into_inner).take();
    let thread = thread::Builder::new()
        .name("evb-apart".into())
        .spawn(move || {
            if let Some(work) = take(&given) {
                work();
            }
        });
    match thread {
        #[cfg(windows)]
        Ok(thread) => {
            apart.retain(|thread| !thread.is_finished());
            apart.push(thread);
        }
        #[cfg(not(windows))]
        Ok(_) => {}
        Err(_) => {
            if let Some(work) = take(&cell) {
                executor.spawn(async move { work() }).detach();
            }
        }
    }
    answer(rx, Cancel(None))
}

/// As `run` for work nobody waits for.
pub(crate) fn run_detached(
    lane: impl Into<Lane>,
    executor: &BackgroundExecutor,
    work: impl FnOnce() + Send + 'static,
) {
    let lane = lane.into();
    #[cfg(test)]
    if let Some(lanes) = TEST_LANES.with(std::cell::Cell::get) {
        submit(lanes, lane, Box::new(work));
        return;
    }
    if cfg!(test) {
        executor.spawn(async move { work() }).detach();
        return;
    }
    submit(&LANES, lane, Box::new(work));
}

/// Whether the drive of `file` says anything about it within `limit`.
pub(crate) async fn answers(file: &Path, limit: Duration, executor: &BackgroundExecutor) -> bool {
    let path = file.to_owned();
    let mut asked = run(path.clone(), executor, move || {
        drop(crate::store::witness::path_fact(&path));
    })
    .fuse();
    let mut limit = executor.timer(limit).fuse();
    futures::select_biased! {
        () = asked => true,
        () = limit => false,
    }
}

/// Windows ends a process only when its last request to a dead share has ended. The app ends now, so these
/// requests are given up. The gate is closed before, so that no thread begins after this.
#[cfg(windows)]
pub(crate) fn let_go() {
    let lanes = lock(&LANES);
    let running = lanes.running.iter().map(|run| &run.thread);
    let asked = lanes.asked.iter().map(|asked| &asked.thread);
    for thread in running.chain(asked).flatten() {
        crate::store::reach::let_go(thread);
    }
    drop(lanes);
    for thread in APART.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        crate::store::reach::let_go(thread);
    }
    // What these wait for can be a question on a thread of its own.
    crate::store::reach::let_all_go();
}

#[cfg(test)]
thread_local! {
    static TEST_LANES: std::cell::Cell<Option<&'static Mutex<Lanes>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::sync::mpsc;

    pub(crate) struct Guard {
        lanes: &'static Mutex<Lanes>,
        previous: Option<&'static Mutex<Lanes>>,
        held: Vec<mpsc::Sender<()>>,
    }

    impl Guard {
        pub(crate) fn new(places: usize, long: Duration) -> Self {
            let lanes = Box::leak(Box::new(Mutex::new(Lanes::new(places, long, |_| true))));
            let previous = TEST_LANES.with(|cell| cell.replace(Some(lanes)));
            Self {
                lanes,
                previous,
                held: Vec::new(),
            }
        }

        pub(crate) fn hold(&mut self, file: PathBuf) {
            let (begun, begins) = mpsc::channel();
            let (end, ended) = mpsc::channel::<()>();
            submit(
                self.lanes,
                Lane::Folder(file),
                Box::new(move || {
                    let _ = begun.send(());
                    let _ = ended.recv();
                }),
            );
            begins
                .recv_timeout(Duration::from_secs(10))
                .expect("held folder call began");
            self.held.push(end);
        }

        pub(crate) fn waiting_count(&self) -> usize {
            lock(self.lanes).waiting.len()
        }

        pub(crate) fn release(&mut self) {
            self.held.clear();
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            self.held.clear();
            TEST_LANES.with(|cell| cell.set(self.previous));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const SOON: Duration = Duration::from_secs(20);

    fn lanes(places: usize, long: Duration) -> &'static Mutex<Lanes> {
        Box::leak(Box::new(Mutex::new(Lanes::new(places, long, |file| {
            file.starts_with("/near")
        }))))
    }

    /// Work on `file` that hangs until the sender goes, and tells that it has begun.
    fn hang(
        lanes: &'static Mutex<Lanes>,
        file: &str,
        begun: &mpsc::Sender<()>,
    ) -> mpsc::Sender<()> {
        let (end, ended) = mpsc::channel::<()>();
        let begun = begun.clone();
        let work = move || {
            let _ = begun.send(());
            let _ = ended.recv();
        };
        submit(lanes, Lane::Folder(PathBuf::from(file)), Box::new(work));
        end
    }

    #[test]
    fn a_folder_that_does_not_answer_leaves_a_place_for_the_others() {
        let lanes = lanes(4, Duration::from_secs(3600));
        let (begun, begins) = mpsc::channel();
        let held: Vec<_> = (0..9)
            .map(|n| hang(lanes, &format!("/far/{n}.pdf"), &begun))
            .collect();
        for _ in 0..3 {
            begins.recv_timeout(SOON).unwrap();
        }
        let near = run_on(lanes, Lane::Folder(PathBuf::from("/near/a.pdf")), || 7);
        assert_eq!(futures::executor::block_on(near), 7);
        assert!(begins.try_recv().is_err());
        // What waited goes on when the folder answers.
        drop(held);
        for _ in 3..9 {
            begins.recv_timeout(SOON).unwrap();
        }
    }

    #[test]
    fn work_that_takes_long_gives_its_place_up() {
        let lanes = lanes(2, Duration::from_millis(50));
        let (begun, begins) = mpsc::channel();
        let held: Vec<_> = (0..6)
            .map(|n| hang(lanes, &format!("/far{n}/a.pdf"), &begun))
            .collect();
        let near = run_on(lanes, Lane::Folder(PathBuf::from("/near/a.pdf")), || 7);
        assert_eq!(futures::executor::block_on(near), 7);
        assert_eq!(begins.iter().take(6).count(), 6);
        drop(held);
    }

    /// One share that never answers can show more folders than there are threads.
    #[test]
    fn a_silent_share_never_has_all_threads() {
        let lanes = lanes(MOST, Duration::from_millis(50));
        let (begun, begins) = mpsc::channel();
        let held: Vec<_> = (0..MOST + 6)
            .map(|n| hang(lanes, &format!("/far/{n}/a.pdf"), &begun))
            .collect();
        for _ in 0..MOST - RESERVE {
            begins.recv_timeout(SOON).unwrap();
        }
        // chance-ok: nothing tells that no more threads start; a short pause can only miss one
        thread::sleep(Duration::from_millis(300));
        assert_eq!(lock(lanes).running.len(), MOST - RESERVE);
        let near = hang(lanes, "/near/a.pdf", &begun);
        begins.recv_timeout(SOON).unwrap();
        drop((near, held));
    }

    /// The question where a file is can hang too, on a disk that fails or under an overlay.
    #[test]
    fn a_question_that_hangs_stops_no_other_file() {
        let lanes: &'static Mutex<Lanes> = Box::leak(Box::new(Mutex::new(Lanes::new(
            MOST,
            Duration::from_millis(50),
            |file| {
                while file.starts_with("/hangs") {
                    thread::park();
                }
                file.starts_with("/near")
            },
        ))));
        let (begun, begins) = mpsc::channel();
        let mut held: Vec<_> = (0..MOST)
            .map(|n| hang(lanes, &format!("/far/{n}/a.pdf"), &begun))
            .collect();
        for _ in 0..MOST - RESERVE {
            begins.recv_timeout(SOON).unwrap();
        }
        // Twice as many folders as are asked at once, each with two files.
        for n in 0..ASKED * 4 {
            let file = format!("/hangs/{}/{n}.pdf", n % (ASKED * 2));
            held.push(hang(lanes, &file, &begun));
        }
        let near = hang(lanes, "/near/a.pdf", &begun);
        begins.recv_timeout(SOON).unwrap();
        assert_eq!(lock(lanes).running.len(), MOST - RESERVE + 1);
        assert_eq!(lock(lanes).asked.len(), ASKED * 2);
        // A file that waits is still taken back, and a place that is free again still goes to the next one.
        drop(held.drain(..2));
        begins.recv_timeout(SOON).unwrap();
        drop((near, held));
    }

    #[test]
    fn an_answer_nobody_wants_takes_back_the_work_that_waits() {
        let lanes = lanes(2, Duration::from_secs(3600));
        let (begun, begins) = mpsc::channel();
        let held = hang(lanes, "/far/a.pdf", &begun);
        begins.recv_timeout(SOON).unwrap();
        let (done, ran) = mpsc::channel();
        let sent = done.clone();
        drop(run_on(
            lanes,
            Lane::Folder(PathBuf::from("/far/b.pdf")),
            move || {
                let _ = sent.send("dropped");
            },
        ));
        let last = run_on(
            lanes,
            Lane::Folder(PathBuf::from("/far/c.pdf")),
            move || {
                let _ = done.send("last");
            },
        );
        drop(held);
        futures::executor::block_on(last);
        assert_eq!(ran.iter().collect::<Vec<_>>(), ["last"]);
    }

    #[test]
    fn batch_cancel_keeps_every_result_if_another_worker_won() {
        let lanes = lanes(4, Duration::from_secs(3600));
        let (begun, begins) = mpsc::channel();
        let held: Vec<_> = (0..3)
            .map(|n| hang(lanes, &format!("/far/{n}.pdf"), &begun))
            .collect();
        for _ in 0..3 {
            begins.recv_timeout(SOON).unwrap();
        }
        let queued = || run_on(lanes, Lane::Folder("/far/result.pdf".into()), || 42).cancellable();
        let (second, running) = queued();
        let (first, keep) = queued();
        assert!(first.is_queued() && second.is_queued());
        // Hold a worker so admission of a later batch is deterministic.
        let (started, start) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (third, blocked) = run_on(lanes, Lane::Folder("/far/third.pdf".into()), move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
        })
        .cancellable();
        assert!(Cancel::cancel_all(&[first, first, second]));
        assert_eq!(futures::executor::block_on(keep), None);
        assert_eq!(futures::executor::block_on(running), None);
        let (last, result) = queued();
        let mut held = held;
        drop(held.pop());
        start.recv_timeout(SOON).unwrap();
        assert!(!Cancel::cancel_all(&[last, third]));
        assert!(last.is_queued());
        release.send(()).unwrap();
        assert_eq!(futures::executor::block_on(blocked), Some(()));
        assert_eq!(futures::executor::block_on(result), Some(42));
    }

    #[test]
    fn cancel_removes_waiting_entry_and_drops_captures_outside_lock_before_release() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        struct Probe {
            lanes: &'static Mutex<Lanes>,
            dropped: mpsc::Sender<()>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                // Acquiring the scheduler lock inside Drop proves captures are dropped outside it.
                let _ = lock(self.lanes).waiting.len();
                let _ = self.dropped.send(());
            }
        }

        let lanes = lanes(4, Duration::from_secs(3600));
        let (begun, begins) = mpsc::channel();
        let held: Vec<_> = (0..3)
            .map(|n| hang(lanes, &format!("/far/{n}.pdf"), &begun))
            .collect();
        for _ in 0..3 {
            begins.recv_timeout(SOON).unwrap();
        }

        let (dropped_tx, dropped_rx) = mpsc::channel();
        let ran = Arc::new(AtomicUsize::new(0));
        for round in 0..5 {
            let probe = Probe {
                lanes,
                dropped: dropped_tx.clone(),
            };
            let ran_worker = ran.clone();
            let answer = run_on(
                lanes,
                Lane::Folder(PathBuf::from("/far/doc4.pdf")),
                move || {
                    let _probe = probe;
                    ran_worker.fetch_add(1, Ordering::SeqCst);
                },
            );
            if round % 2 == 0 {
                let (cancel, fut) = answer.cancellable();
                assert!(cancel.is_queued());
                assert!(
                    cancel.cancel(),
                    "round {round} must cancel before admission"
                );
                assert!(!cancel.cancel(), "second cancel must return false");
                assert!(futures::executor::block_on(fut).is_none());
            } else {
                drop(answer);
            }
            assert_eq!(
                lock(lanes).waiting.len(),
                0,
                "cancelled round {round} must not linger in waiting"
            );
            dropped_rx
                .recv_timeout(SOON)
                .expect("captures must drop before releasing held calls");
        }

        drop(held);
        let tail = run_on(lanes, Lane::Folder(PathBuf::from("/far/tail.pdf")), || 9);
        assert_eq!(futures::executor::block_on(tail), 9);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn cancel_returns_before_capture_drop_finishes() {
        let lanes = lanes(4, Duration::from_secs(3600));
        let (begun, begins) = mpsc::channel();
        let held: Vec<_> = (0..3)
            .map(|n| hang(lanes, &format!("/far/{n}.pdf"), &begun))
            .collect();
        for _ in 0..3 {
            begins.recv_timeout(SOON).unwrap();
        }

        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (dropped_tx, dropped_rx) = mpsc::channel::<()>();
        struct SlowDrop {
            release: mpsc::Receiver<()>,
            dropped: mpsc::Sender<()>,
        }
        impl Drop for SlowDrop {
            fn drop(&mut self) {
                let _ = self.release.recv_timeout(Duration::from_secs(2));
                let _ = self.dropped.send(());
            }
        }
        let slow = SlowDrop {
            release: release_rx,
            dropped: dropped_tx,
        };
        let (cancel, fut) = run_on(
            lanes,
            Lane::Folder(PathBuf::from("/far/doc4.pdf")),
            move || {
                let _slow = slow;
            },
        )
        .cancellable();

        let (returned_tx, returned_rx) = mpsc::channel();
        let caller = thread::spawn(move || {
            let _ = returned_tx.send(cancel.cancel());
        });
        let cancelled = returned_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("cancel() must return without waiting for capture Drop");
        assert!(cancelled);
        assert_eq!(lock(lanes).waiting.len(), 0);
        assert!(dropped_rx.try_recv().is_err());

        let _ = release_tx.send(());
        dropped_rx
            .recv_timeout(SOON)
            .expect("capture must finish dropping after signal");
        assert!(futures::executor::block_on(fut).is_none());
        caller.join().unwrap();
        drop(held);
    }

    #[test]
    fn cancel_at_admission_has_exactly_one_winner() {
        use std::sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
        };

        let lanes = lanes(2, Duration::from_secs(3600));
        for _ in 0..40 {
            let (begun, begins) = mpsc::channel();
            let held = hang(lanes, "/far/hold.pdf", &begun);
            begins.recv_timeout(SOON).unwrap();

            let ran = Arc::new(AtomicUsize::new(0));
            let ran_worker = ran.clone();
            let (cancel, fut) = run_on(
                lanes,
                Lane::Folder(PathBuf::from("/far/race.pdf")),
                move || {
                    ran_worker.fetch_add(1, Ordering::SeqCst);
                    42
                },
            )
            .cancellable();

            let barrier = Arc::new(Barrier::new(2));
            let b2 = barrier.clone();
            let releaser = thread::spawn(move || {
                b2.wait();
                drop(held);
            });
            barrier.wait();
            let cancelled = cancel.cancel();
            releaser.join().unwrap();

            let outcome = futures::executor::block_on(fut);
            if cancelled {
                assert_eq!(outcome, None);
                assert_eq!(ran.load(Ordering::SeqCst), 0);
            } else {
                assert_eq!(outcome, Some(42));
                assert_eq!(ran.load(Ordering::SeqCst), 1);
            }
            assert_eq!(lock(lanes).waiting.len(), 0);
        }
    }

    #[test]
    fn explicit_local_lane_uses_reserved_places_under_congestion() {
        let lanes = lanes(MOST, Duration::from_millis(50));
        let (begun, begins) = mpsc::channel();
        let held: Vec<_> = (0..MOST + 4)
            .map(|n| hang(lanes, &format!("/far/{n}/a.pdf"), &begun))
            .collect();
        for _ in 0..MOST - RESERVE {
            begins.recv_timeout(SOON).unwrap();
        }
        // Synthetic relative path fails `is_local`, yet `Lane::Local` still gets a reserved place.
        let local = run_on(
            lanes,
            Lane::Local(PathBuf::from("document-42/store")),
            || 123,
        );
        assert_eq!(futures::executor::block_on(local), 123);
        drop(held);
    }
}
