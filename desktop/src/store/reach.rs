//! Whether the drives of the user's files answer.
//!
//! The start reads the files that stored work belongs to before there is a window. A network drive that
//! never answers would hold every start for good, because such a read has no time limit of its own.
//!
//! `silent` asks all these files at once whether they are there, each on a thread of its own. It only
//! looks at the file and opens it for reading, which follows links and folders there and not before. A
//! file that is still in the cloud is not fetched for this question.
//!
//! A drive can answer that from memory and never deliver a byte. So what the start then does with a file
//! runs in `work`, on a thread that may stay behind. While it takes long, a second thread reads small
//! pieces from all over the file. As long as they come the drive works, and the work has all the time
//! it needs, also when the engine or this computer is what is slow. A file that is still on its way from the
//! cloud gives an error for a piece instead. The start does not wait for it, but it is not given up
//! (`is_arriving`): its tab opens when it has come. A thread that stayed behind changes
//! nothing any more. A drive can also go on to deliver while one change of a name never ends, so such a `step`
//! has the same limit for itself: `still_wanted` stops the thread at every change of a file (`fsio`), so it leaves a document as
//! a crash at that point would.
use super::{fsio, gate};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io::{self, Read as _, Seek as _, SeekFrom},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Ends when no file at all has made progress for this long, so many slow drives have time and many
/// dead ones cost this once.
pub(crate) const SILENCE: Duration = Duration::from_secs(10);
/// The same once a drive was found silent: the start has waited long enough for the first one.
const LATER: Duration = Duration::from_secs(2);
/// Between two pieces that show whether a drive still delivers.
const PULSE: Duration = Duration::from_millis(200);
const PIECE: u64 = 4096;
/// How long one question to the drive of an open document may hold up what the reader does (`within`).
pub(crate) const BRIEF: Duration = Duration::from_secs(2);

/// What did not answer in this process. It is not waited for again until `ask_again`, also when it answers
/// late: the start has gone on without it.
static SILENT: Mutex<BTreeMap<PathBuf, Left>> = Mutex::new(BTreeMap::new());

#[derive(Default)]
struct Left {
    /// The work that still waits for it.
    work: Vec<Weak<()>>,
    /// Its drive says something, but nothing that tells whether the bytes come.
    arrives: bool,
}

impl Left {
    fn waits(&self) -> bool {
        self.work.iter().any(|work| work.strong_count() > 0)
    }
}

/// The work of one thread that somebody waits for.
struct Work {
    /// Whether anyone still does.
    is_wanted: AtomicBool,
    /// The change of a name that the drive makes now, and since when.
    step: Mutex<Option<(PathBuf, Instant)>>,
    /// Files currently being read by this worker, watched by the pulse directly.
    reading: Mutex<Vec<PathBuf>>,
}

impl Work {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            is_wanted: AtomicBool::new(true),
            step: Mutex::new(None),
            reading: Mutex::new(Vec::new()),
        })
    }

    fn step(&self) -> std::sync::MutexGuard<'_, Option<(PathBuf, Instant)>> {
        self.step.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reading(&self) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
        self.reading.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The file whose name the drive has been changing for longer than `limit`.
    fn stuck(&self, limit: Duration) -> Option<PathBuf> {
        let step = self.step();
        let (file, since) = step.as_ref()?;
        (since.elapsed() >= limit).then(|| file.clone())
    }
}

thread_local! {
    /// The work of this thread, if anyone waits for it. None on every other thread.
    static WANTED: RefCell<Option<Arc<Work>>> = const { RefCell::new(None) };
}

/// Stands for one short call that changes a name on the drive of `file`: a rename, a link, a removal, the flush of
/// a folder. None of them says how far it is, so each has the time of a silent drive. A copy or the flush of a
/// file can take long and is none.
/// One inside another shows that the outer one moves on.
pub(super) struct Step(Option<(Arc<Work>, Option<PathBuf>)>);

pub(super) fn step(file: &Path) -> Step {
    Step(WANTED.with_borrow(Clone::clone).map(|work| {
        let outer = work.step().replace((file.to_owned(), Instant::now()));
        (work, outer.map(|(file, _)| file))
    }))
}

impl Drop for Step {
    fn drop(&mut self) {
        if let Some((work, outer)) = &mut self.0 {
            *work.step() = outer.take().map(|file| (file, Instant::now()));
        }
    }
}

/// Marks `file` as actively read on this worker so the pulse watches `file` itself.
pub(crate) struct Reading(Option<Arc<Work>>);

pub(crate) fn reading(file: &Path) -> Reading {
    let guard = Reading(WANTED.with_borrow(Clone::clone).inspect(|work| {
        work.reading().push(file.to_owned());
    }));
    #[cfg(test)]
    drills::read(file);
    guard
}

impl Drop for Reading {
    fn drop(&mut self) {
        if let Some(work) = self.0.take() {
            work.reading().pop();
        }
    }
}

/// The threads here that can be in a call to a drive, until they end. Whoever waits for one gives it up after its
/// limit, but the app can end before that.
static ASKING: Mutex<Vec<Arc<thread::JoinHandle<()>>>> = Mutex::new(Vec::new());

fn asking() -> std::sync::MutexGuard<'static, Vec<Arc<thread::JoinHandle<()>>>> {
    ASKING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts a thread that asks a drive. None begins once the app has ended.
fn spawn(
    thread: thread::Builder,
    work: impl FnOnce() + Send + 'static,
) -> io::Result<Arc<thread::JoinHandle<()>>> {
    let mut asking = asking();
    if gate::is_closed() {
        return Err(gate::refusal());
    }
    asking.retain(|thread| !thread.is_finished());
    let thread = Arc::new(thread.spawn(work)?);
    asking.push(thread.clone());
    Ok(thread)
}

/// Gives up what every thread here asks of a drive. The app ends now, and the gate is closed.
#[cfg(windows)]
pub(crate) fn let_all_go() {
    for thread in asking().iter() {
        let_go(thread);
    }
}

/// Who waits for the work of a thread.
pub(crate) struct Waiter(Option<Arc<Work>>);

pub(crate) fn waiter() -> Waiter {
    Waiter(WANTED.with_borrow(Clone::clone))
}

impl Waiter {
    /// The start has gone on without the thread.
    pub(crate) fn is_left(&self) -> bool {
        let wanted = self.0.as_ref();
        wanted.is_some_and(|wanted| !wanted.is_wanted.load(Ordering::SeqCst))
    }
}

/// Fails on a thread that stayed behind, which must not change anything, and on every thread once the app
/// has ended.
pub(crate) fn still_wanted() -> io::Result<()> {
    if gate::is_closed() {
        return Err(gate::refusal());
    }
    if waiter().is_left() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the start has gone on without this drive",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Probe {
    MetadataOnly,
    Metadata,
    ReadIfLinked,
    Read,
}

/// Those of `files` whose drive does not answer. A missing file and one that may not be read answer.
pub(crate) fn silent(files: impl IntoIterator<Item = PathBuf>) -> BTreeSet<PathBuf> {
    silent_with_probes(files.into_iter().map(|file| (file, Probe::Metadata)))
}

/// Probes each path in one parallel batch using its strongest requested `Probe` level.
pub(crate) fn silent_with_probes(
    files: impl IntoIterator<Item = (PathBuf, Probe)>,
) -> BTreeSet<PathBuf> {
    let mut modes = BTreeMap::new();
    for (file, probe) in files {
        let entry = modes.entry(file).or_insert(probe);
        *entry = (*entry).max(probe);
    }
    let (mut silent, ask): (BTreeSet<_>, BTreeSet<_>) = modes
        .keys()
        .cloned()
        .partition(|file| is_known_silent(file));
    if ask.is_empty() {
        return silent;
    }
    let found = asked_with(
        ask,
        |left| limit_for_all(left),
        move |file, progress| {
            look_file(file, modes[file], progress);
        },
    );
    for file in &found {
        leave_out(file, None, false);
    }
    silent.extend(found);
    silent
}

pub(crate) fn is_silent(file: &Path) -> bool {
    !silent([file.to_owned()]).is_empty()
}

/// Whether this start has found the drive of `file` silent. Asks nothing.
pub(crate) fn is_known_silent(file: &Path) -> bool {
    lock().contains_key(file)
}

pub(crate) fn silent_matching(keep: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    lock().keys().filter(|path| keep(path)).cloned().collect()
}

/// Whether `file` can still come, though the start did not wait for it: a file of the cloud on its way to this
/// computer looks like that. The work that wants it goes on (`is_waited_for`).
pub(crate) fn is_arriving(file: &Path) -> bool {
    lock().get(file).is_some_and(|left| left.arrives)
}

/// Whether an earlier work still waits for `file`.
pub(crate) fn is_waited_for(file: &Path) -> bool {
    lock().get(file).is_some_and(Left::waits)
}

/// The next question about `files` asks their drives again. Not while an earlier work still waits for one
/// of them: it could go on beside the new one.
pub(crate) fn ask_again(files: &[PathBuf]) -> bool {
    let mut silent = lock();
    let is_waiting = files
        .iter()
        .filter_map(|file| silent.get(file))
        .any(Left::waits);
    if !is_waiting {
        for file in files {
            silent.remove(file);
        }
    }
    !is_waiting
}

/// For a step that needs `file` and can wait for another start.
#[allow(dead_code, reason = "the recovery of interrupted exports uses it next")]
pub(crate) fn require(file: &Path) -> io::Result<()> {
    if is_silent(file) {
        let error = format!("the drive of {} does not answer", file.display());
        return Err(io::Error::new(io::ErrorKind::TimedOut, error));
    }
    Ok(())
}

/// What `work` finds, which uses `files`. None when one of their drives does not answer or stops to: the
/// work is given up then, wherever it is.
pub(crate) fn work<T: Send + 'static>(
    files: &[PathBuf],
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if files.is_empty() {
        return Some(work());
    }
    if !silent(files.iter().cloned()).is_empty() {
        return None;
    }
    // A test of anything else keeps its work on its own thread, where its hooks are.
    #[cfg(test)]
    if drills::limit().is_none() {
        return Some(work());
    }
    watched(files, limit_for_all(files), work)
        .map_err(|(file, work, arrives)| leave_out(&file, Some(work), arrives))
        .ok()
}

/// What `work` finds without the drives that do not answer: it is run again when one of `files`
/// stops answering. Returns `None` if a read outside `files` times out, rather than retrying
/// unboundedly.
pub(crate) fn without_silent<T: Send + 'static>(
    files: &[PathBuf],
    work: impl Fn() -> T + Clone + Send + 'static,
) -> Option<T> {
    loop {
        // Each round that finds nothing has found one more silent drive.
        let mut asked = files.to_vec();
        asked.retain(|file| !is_known_silent(file));
        if let Some(found) = self::work(&asked, work.clone()) {
            return Some(found);
        }
        if !asked.iter().any(|file| is_known_silent(file)) {
            return None;
        }
    }
}

/// What `work` finds, which uses `file`. None when it takes longer than `limit`: it is given up then. That
/// says nothing about the drive, which can be slow.
pub(crate) fn within<T: Send + 'static>(
    file: &Path,
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    #[cfg(test)]
    if drills::limit().is_none() {
        return Some(work());
    }
    let (tx, rx) = mpsc::channel();
    let wanted = Work::new();
    let asked = wanted.clone();
    #[cfg(test)]
    let file = file.to_owned();
    #[cfg(not(test))]
    let _ = file;
    let worker = spawn(
        thread::Builder::new().name("evb-within".into()),
        move || {
            WANTED.set(Some(asked));
            #[cfg(test)]
            {
                drills::wait(&file);
                drills::read(&file);
            }
            let _ = tx.send(panic::catch_unwind(AssertUnwindSafe(work)));
        },
    )
    .ok()?;
    let done = rx.recv_timeout(limit);
    wanted.is_wanted.store(false, Ordering::SeqCst);
    match done {
        Ok(done) => Some(done.unwrap_or_else(|panic| panic::resume_unwind(panic))),
        Err(_) => {
            let_go(&worker);
            None
        }
    }
}

/// What `work` finds, which reads `file`. None once its drive has delivered nothing for `silence`: it is
/// given up then. A slow drive that delivers has as long as it needs.
pub(crate) fn while_it_delivers<T: Send + 'static>(
    file: &Path,
    silence: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    #[cfg(test)]
    if drills::limit().is_none() {
        return Some(work());
    }
    watched(&[file.to_owned()], silence.min(limit_for(file)), work).ok()
}

/// Nothing in this start asks for `file` again.
pub(crate) fn give_up(file: &Path) {
    leave_out(file, None, false);
}

fn leave_out(file: &Path, work: Option<Weak<()>>, arrives: bool) {
    let why = if arrives {
        "which has not arrived"
    } else {
        "whose drive does not answer"
    };
    stderr_line!(
        "evb-viewer-next: this start goes on without {}, {why}",
        file.display()
    );
    let mut silent = lock();
    let left = silent.entry(file.to_owned()).or_default();
    left.work.extend(work);
    left.arrives = arrives;
}

enum News<T> {
    /// A piece of the files came.
    Moved,
    Done(thread::Result<T>),
}

/// Runs `work` as long as it or its files make progress. Else names the silent file, the work that stays
/// behind, and whether the file can still arrive.
fn watched<T: Send + 'static>(
    files: &[PathBuf],
    silence: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, (PathBuf, Weak<()>, bool)> {
    let (tx, rx) = mpsc::channel();
    let wanted = Work::new();
    let alive = Arc::new(());
    let still = Arc::downgrade(&alive);
    let worker = {
        let (tx, wanted) = (tx.clone(), wanted.clone());
        #[cfg(test)]
        let files = files.to_vec();
        spawn(
            thread::Builder::new().name("start-work".into()),
            move || {
                let _alive = alive;
                WANTED.set(Some(wanted));
                #[cfg(test)]
                files.iter().for_each(|file| drills::read(file));
                let done = panic::catch_unwind(AssertUnwindSafe(work));
                let _ = tx.send(News::Done(done));
            },
        )
    };
    let Ok(worker) = worker else {
        // Without a thread nothing could end the wait.
        return Err((files[0].clone(), still, false));
    };
    let asking = Arc::new(Mutex::new(files[0].clone()));
    let unclear = Arc::new(AtomicBool::new(false));
    let mut pulse = None;
    let mut heard = Instant::now();
    loop {
        // Most work is done before the drive has to show anything.
        let wait = match &pulse {
            None => silence / 10,
            Some(_) => silence.saturating_sub(heard.elapsed()),
        };
        match rx.recv_timeout(wait) {
            Ok(News::Done(done)) => {
                wanted.is_wanted.store(false, Ordering::SeqCst);
                return Ok(done.unwrap_or_else(|panic| panic::resume_unwind(panic)));
            }
            // The rest of its drive can still answer.
            Ok(News::Moved) if wanted.stuck(silence).is_some() => break,
            Ok(News::Moved) => heard = Instant::now(),
            Err(_) if pulse.is_none() => {
                let (tx, files) = (tx.clone(), files.to_vec());
                let (wanted, asking) = (wanted.clone(), asking.clone());
                let unclear = unclear.clone();
                let thread = thread::Builder::new().name("reach".into());
                pulse = Some(spawn(thread.stack_size(256 << 10), move || {
                    feel(&files, &wanted, (&asking, &unclear), &|| {
                        let _ = tx.send(News::Moved);
                    });
                }));
            }
            Err(_) => break,
        }
    }
    let stuck = wanted.stuck(silence);
    wanted.is_wanted.store(false, Ordering::SeqCst);
    let_go(&worker);
    if let Some(Ok(pulse)) = &pulse {
        let_go(pulse);
    }
    // A step can be on the file itself, on a sibling temp/journal made from its name, or on its folder.
    let stuck = stuck.and_then(|step| {
        let name = |path: &Path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        };
        let step_name = name(&step).unwrap_or_default();
        let in_dir = files
            .iter()
            .find(|file| file.parent() == Some(step.as_path()));
        let same_dir = files
            .iter()
            .filter(|file| file.parent() == step.parent())
            .max_by_key(|file| {
                let exact = file.as_path() == step.as_path();
                // The longest name wins: `a.pdf` is also in `data.pdf`.
                let contained = name(file)
                    .filter(|name| step_name.contains(name))
                    .map(|name| name.len());
                (exact, contained)
            });
        in_dir.or(same_dir).cloned()
    });
    let is_arriving = stuck.is_none() && unclear.load(Ordering::SeqCst);
    let file = stuck.unwrap_or_else(|| {
        asking
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    });
    Err((file, still, is_arriving))
}

/// Calls `moved` each time the actively read files (or `files` when idle) deliver a piece.
fn feel(
    files: &[PathBuf],
    wanted: &Work,
    (asking, unclear): (&Mutex<PathBuf>, &AtomicBool),
    moved: &dyn Fn(),
) {
    #[cfg(target_os = "macos")]
    leave_in_the_cloud();
    let mut turn = 0_u64;
    while wanted.is_wanted.load(Ordering::SeqCst) {
        let active = wanted.reading().clone();
        let list = if active.is_empty() { files } else { &active };
        let mut seen = BTreeSet::new();
        let delivered = list.iter().filter(|file| seen.insert(*file)).all(|file| {
            *asking.lock().unwrap_or_else(PoisonError::into_inner) = file.clone();
            let delivered = delivers(file, turn);
            unclear.store(!delivered, Ordering::SeqCst);
            delivered
        });
        if delivered {
            moved();
        }
        turn += 1;
        thread::sleep(PULSE);
    }
}

/// Reads a piece of `file`, each turn at another place, because what was read before can be in memory.
fn delivers(file: &Path, turn: u64) -> bool {
    #[cfg(test)]
    {
        drills::read(file);
        drills::copy(file);
    }
    let piece = || -> io::Result<()> {
        let meta = std::fs::metadata(file)?;
        // The open of a pipe could wait for something else than a drive.
        if !meta.is_file() {
            return Ok(());
        }
        let pieces = meta.len() / PIECE + 1;
        // Goes through all of them before it comes to one again, for any usual size.
        let place = turn.wrapping_mul(0x9E37_79B1) % pieces * PIECE;
        let mut file = open(file)?;
        file.seek(SeekFrom::Start(place))?;
        file.read(&mut [0; PIECE as usize]).map(drop)
    };
    match piece() {
        Ok(()) => true,
        Err(error) => is_answer(&error),
    }
}

/// Whether only a drive that works gives `error`. Any other tells nothing: a file that is only in the cloud
/// gives one too, and so does a server that is gone.
fn is_answer(error: &io::Error) -> bool {
    // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION: another program has the file.
    fsio::is_missing(error)
        || error.kind() == io::ErrorKind::PermissionDenied
        || cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

/// Opens `file` for reading and fetches nothing from the cloud.
fn open(file: &Path) -> io::Result<std::fs::File> {
    #[cfg(test)]
    drills::open(file);
    let mut open = std::fs::File::options();
    open.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        &mut open,
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_NO_RECALL,
    );
    open.open(file)
}

fn lock() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Left>> {
    SILENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `look` calls its second argument after each step, which is progress of the whole.
#[cfg(test)]
fn asked(
    files: BTreeSet<PathBuf>,
    silence: Duration,
    look: impl Fn(&Path, &dyn Fn()) + Send + Sync + 'static,
) -> BTreeSet<PathBuf> {
    asked_with(files, |_| silence, look)
}

/// `look` calls its second argument after each step, which is progress of the whole.
/// `silence` picks the wait for the files that have not answered yet.
fn asked_with(
    files: BTreeSet<PathBuf>,
    mut silence: impl FnMut(&BTreeSet<PathBuf>) -> Duration,
    look: impl Fn(&Path, &dyn Fn()) + Send + Sync + 'static,
) -> BTreeSet<PathBuf> {
    let look = Arc::new(look);
    let (tx, rx) = mpsc::channel();
    let mut threads = Vec::new();
    for file in &files {
        let (tx, look, file) = (tx.clone(), look.clone(), file.clone());
        // Without a thread there is no answer, and the file is left out.
        let thread = thread::Builder::new().name("reach".into());
        threads.extend(spawn(thread.stack_size(256 << 10), move || {
            look(&file, &|| {
                let _ = tx.send(None);
            });
            let _ = tx.send(Some(file));
        }));
    }
    drop(tx);
    let mut left = files;
    while !left.is_empty() {
        match rx.recv_timeout(silence(&left)) {
            Ok(Some(file)) => {
                left.remove(&file);
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }
    for thread in threads {
        if !thread.is_finished() {
            let_go(&thread);
        }
    }
    left
}

/// Windows ends a process only when the last request to a dead share has ended, and until then the
/// process holds its locks. So the request is given up now.
#[cfg(windows)]
pub(crate) fn let_go(thread: &thread::JoinHandle<()>) {
    use std::os::windows::io::AsRawHandle as _;
    // SAFETY: the handle belongs to `thread`, which is borrowed here. Without a request that waits
    // the call only fails.
    unsafe { windows_sys::Win32::System::IO::CancelSynchronousIo(thread.as_raw_handle()) };
}

/// Elsewhere such a request ends with the process.
#[cfg(not(windows))]
fn let_go(_: &thread::JoinHandle<()>) {}

/// A network drive can answer the first question from memory, but it is asked again at an open.
/// For `Probe::Read`, or `Probe::ReadIfLinked` when `file` passes through a symlinked folder, also
/// reads one small sample piece (skipping cloud-only placeholders).
fn look_file(file: &Path, probe: Probe, progress: &dyn Fn()) {
    #[cfg(test)]
    drills::wait(file);
    #[cfg(target_os = "macos")]
    leave_in_the_cloud();
    let is_file = std::fs::metadata(file).is_ok_and(|meta| meta.is_file());
    progress();
    // The open of a pipe or a device could wait for something else than a drive.
    if !is_file || probe == Probe::MetadataOnly {
        return;
    }
    let target = (probe == Probe::ReadIfLinked && fsio::assert_no_symlink(file).is_err())
        .then(|| fsio::resolve_destination(file).ok())
        .flatten()
        .filter(|resolved| resolved != file);
    let sample = probe == Probe::Read || target.is_some();
    let target = target.as_deref().unwrap_or(file);
    let online = crate::application::online::is_online_only_direct;
    let is_cloud = sample && (online(file) || target != file && online(target));
    let Ok(mut opened) = open(target) else {
        return;
    };
    if !sample || is_cloud {
        return;
    }
    progress();
    #[cfg(test)]
    {
        drills::read(target);
        if target != file {
            drills::read(file);
        }
    }
    let _ = opened.read(&mut [0; PIECE as usize]);
}

/// This thread gets an error instead of a download for a file or folder that is only in the cloud.
#[cfg(target_os = "macos")]
fn leave_in_the_cloud() {
    unsafe extern "C" {
        fn setiopolicy_np(
            kind: libc::c_int,
            scope: libc::c_int,
            policy: libc::c_int,
        ) -> libc::c_int;
    }
    // <sys/resource.h>
    const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: libc::c_int = 3;
    const IOPOL_SCOPE_THREAD: libc::c_int = 1;
    const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: libc::c_int = 1;
    // SAFETY: takes three numbers and changes only this thread, which ends after the question.
    unsafe {
        setiopolicy_np(
            IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
            IOPOL_SCOPE_THREAD,
            IOPOL_MATERIALIZE_DATALESS_FILES_OFF,
        )
    };
}

/// Lexical drive or share root of `path`, without touching the file system. `None` when the drive
/// cannot be told without asking it, so callers use the full wait.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Drive {
    Letter(u8),
    Share(String, String),
    #[cfg(any(unix, test))]
    Mount(PathBuf),
}

fn drive_of(path: &Path) -> Option<Drive> {
    if let Some(raw) = path.to_str() {
        if let Some(rest) = raw
            .strip_prefix(r"\\?\")
            .or_else(|| raw.strip_prefix(r"\\.\"))
        {
            if rest.len() >= 4
                && rest.as_bytes()[..3].eq_ignore_ascii_case(b"unc")
                && matches!(rest.as_bytes()[3], b'\\' | b'/')
            {
                return unc_share(&rest[4..]);
            }
            if raw.starts_with(r"\\?\") {
                return windows_letter(rest, true);
            }
            return None;
        }
        if (raw.starts_with(r"\\") && !raw.starts_with(r"\\\"))
            || (raw.starts_with("//") && !raw.starts_with("///"))
        {
            return unc_share(&raw[2..]);
        }
        if let Some(drive) = windows_letter(raw, false) {
            return Some(drive);
        }
        // Keep malformed `//...` paths from collapsing into Unix mount roots.
        if raw.starts_with("//") {
            return None;
        }
    }
    #[cfg(unix)]
    {
        unix_mount(path)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn unc_share(rest: &str) -> Option<Drive> {
    let mut parts = rest.split(['\\', '/']);
    let server = parts.next()?;
    let share = parts.next()?;
    if matches!(server, "" | "." | ".." | "?") || matches!(share, "" | "." | "..") {
        return None;
    }
    if parts.any(|part| part == "..") {
        return None;
    }
    Some(Drive::Share(
        server.to_ascii_lowercase(),
        share.to_ascii_lowercase(),
    ))
}

fn windows_letter(raw: &str, allow_bare_drive: bool) -> Option<Drive> {
    let bytes = raw.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    let rest = match bytes.get(2) {
        Some(b'\\' | b'/') => &raw[3..],
        None if allow_bare_drive => "",
        _ => return None,
    };
    if rest.split(['\\', '/']).any(|part| part == "..") {
        return None;
    }
    Some(Drive::Letter(bytes[0].to_ascii_uppercase()))
}

#[cfg(any(unix, test))]
fn unix_mount(path: &Path) -> Option<Drive> {
    use std::path::Component;
    let mut components = path.components();
    if !matches!(components.next(), Some(Component::RootDir)) {
        return None;
    }
    let mut parts = Vec::new();
    for component in components {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let depth = match parts.first().and_then(|part| part.to_str()) {
        Some("Volumes") if parts.len() >= 2 => 2,
        Some("mnt") if parts.len() >= 2 => 2,
        Some("media") if parts.len() >= 3 => 3,
        Some("run")
            if parts.get(1).and_then(|part| part.to_str()) == Some("media") && parts.len() >= 4 =>
        {
            4
        }
        Some("run")
            if parts.get(1).and_then(|part| part.to_str()) == Some("user")
                && parts.get(3).and_then(|part| part.to_str()) == Some("gvfs")
                && parts.len() >= 5 =>
        {
            5
        }
        _ => return None,
    };
    let mut root = PathBuf::from("/");
    for part in &parts[..depth] {
        root.push(part);
    }
    Some(Drive::Mount(root))
}

fn same_drive_is_silent(file: &Path, silent: &BTreeMap<PathBuf, Left>) -> bool {
    let Some(drive) = drive_of(file) else {
        return false;
    };
    silent
        .keys()
        .any(|known| drive_of(known).as_ref() == Some(&drive))
}

fn limit_for_in<P: AsRef<Path>>(
    files: impl IntoIterator<Item = P>,
    silent: &BTreeMap<PathBuf, Left>,
) -> Duration {
    let mut any = false;
    for file in files {
        any = true;
        if !same_drive_is_silent(file.as_ref(), silent) {
            return SILENCE;
        }
    }
    after(any)
}

/// How long the app waits on `file`'s drive: shorter only when another file on the same drive or
/// share root is already known silent; full time otherwise (including when the drive cannot be told
/// without asking it).
pub(crate) fn patience_for(file: &Path) -> Duration {
    limit_for(file)
}

/// How long the app waits on all of `files`: shorter only when every file is on a drive or share
/// root already known silent; full time if any file is on another or unknown drive.
pub(crate) fn patience_for_all<P: AsRef<Path>>(files: impl IntoIterator<Item = P>) -> Duration {
    limit_for_all(files)
}

fn after(is_same_drive_silent: bool) -> Duration {
    if is_same_drive_silent { LATER } else { SILENCE }
}

fn limit_for(file: &Path) -> Duration {
    // A test of a silent drive does not wait as long. All others keep the real limit, because a busy
    // computer is no silent drive.
    #[cfg(test)]
    if let Some(limit) = drills::limit() {
        return limit;
    }
    after(same_drive_is_silent(file, &lock()))
}

fn limit_for_all<P: AsRef<Path>>(files: impl IntoIterator<Item = P>) -> Duration {
    #[cfg(test)]
    if let Some(limit) = drills::limit() {
        return limit;
    }
    limit_for_in(files, &lock())
}

/// Drives that do not answer, for tests.
#[cfg(test)]
pub(crate) mod drills {
    use super::*;
    use std::{cell::Cell, sync::Condvar};

    /// What a drive does not do: tell whether the file is there, deliver its bytes, or do so once a copy
    /// of them is under way.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Step {
        Look,
        Open,
        Read,
        Copy,
    }

    static DEAD: Mutex<BTreeSet<(Step, PathBuf)>> = Mutex::new(BTreeSet::new());
    static ANSWERED: Condvar = Condvar::new();
    thread_local!(static LIMIT: Cell<Option<Duration>> = const { Cell::new(None) });

    pub(super) fn limit() -> Option<Duration> {
        LIMIT.get()
    }

    fn dead() -> std::sync::MutexGuard<'static, BTreeSet<(Step, PathBuf)>> {
        DEAD.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_for(step: Step, file: &Path) {
        let asked = (step, file.to_owned());
        drop(
            ANSWERED
                .wait_while(dead(), |dead| dead.contains(&asked))
                .unwrap_or_else(PoisonError::into_inner),
        );
    }

    pub(super) fn wait(file: &Path) {
        wait_for(Step::Look, file);
    }

    pub(super) fn open(file: &Path) {
        wait_for(Step::Open, file);
    }

    pub(super) fn read(file: &Path) {
        wait_for(Step::Read, file);
    }

    pub(crate) fn copy(source: &Path) {
        wait_for(Step::Copy, source);
    }

    /// Everything that asks for `file` waits until it is dropped. The limit of this thread is short.
    pub(crate) struct Dead(Step, PathBuf);

    impl Dead {
        pub(crate) fn new(file: &Path) -> Self {
            Self::at(Step::Look, file)
        }

        /// Metadata succeeds, and opening the file for reading never ends.
        pub(crate) fn in_opens(file: &Path) -> Self {
            Self::at(Step::Open, file)
        }

        /// The file is there and opens, and no read of it ever ends.
        pub(crate) fn in_reads(file: &Path) -> Self {
            Self::at(Step::Read, file)
        }

        /// The file can be read until a copy of it begins.
        pub(crate) fn in_copies(file: &Path) -> Self {
            Self::at(Step::Copy, file)
        }

        fn at(step: Step, file: &Path) -> Self {
            dead().insert((step, file.to_owned()));
            LIMIT.set(Some(Duration::from_millis(1500)));
            Self(step, file.to_owned())
        }

        /// The drive answers now, and those that still wait go on.
        pub(crate) fn answer(self) {}
    }

    impl Drop for Dead {
        fn drop(&mut self) {
            dead().remove(&(self.0, self.1.clone()));
            ANSWERED.notify_all();
        }
    }

    /// Another start asks again.
    pub(crate) fn next_start(file: &Path) {
        lock().remove(file);
        LIMIT.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const SHORT: Duration = Duration::from_secs(1);

    fn paths<const N: usize>(names: [&str; N]) -> BTreeSet<PathBuf> {
        names.into_iter().map(PathBuf::from).collect()
    }

    fn forever() {
        loop {
            thread::park();
        }
    }

    #[test]
    fn many_dead_drives_cost_one_limit_and_hold_up_no_other() {
        let since = Instant::now();
        let left = asked(
            paths(["dead-1", "dead-2", "dead-3", "good", "missing"]),
            SHORT,
            |file, _| {
                if file.to_string_lossy().starts_with("dead") {
                    forever();
                }
            },
        );
        assert_eq!(left, paths(["dead-1", "dead-2", "dead-3"]));
        assert!(since.elapsed() >= SHORT);
        // chance-ok: one limit for all is what is tested; three in turn would take this long
        assert!(since.elapsed() < SHORT * 3, "{:?}", since.elapsed());
    }

    #[test]
    fn a_slow_drive_that_makes_progress_has_as_long_as_it_needs() {
        let since = Instant::now();
        let left = asked(paths(["slow"]), SHORT, |_, progress| {
            for _ in 0..12 {
                // chance-ok: the slow drive is what is tested; each step has six times as long as it takes
                thread::sleep(SHORT / 6);
                progress();
            }
        });
        assert_eq!(left, paths([]));
        assert!(since.elapsed() >= SHORT * 2);
    }

    /// The one that waits is itself given up at the end, which says nothing to the one that asks.
    #[test]
    fn a_question_within_other_work_is_known_to_the_end_of_the_app() {
        let (begun, begins) = mpsc::channel();
        let (answer, waits) = mpsc::channel::<()>();
        let outer = thread::spawn(move || {
            let _short = drills::Dead::new(Path::new("another drive"));
            within(Path::new("asked"), Duration::from_secs(60), move || {
                begun.send(thread::current().id()).unwrap();
                waits.recv().is_err()
            })
        });
        let id = begins.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(asking().iter().any(|thread| thread.thread().id() == id));
        drop(answer);
        assert_eq!(outer.join().unwrap(), Some(true));
    }

    /// Nothing ever comes through the pipe, as from a share that is gone.
    #[cfg(windows)]
    #[test]
    fn the_end_of_the_app_gives_up_a_read_within_other_work() {
        use windows_sys::Win32::Foundation::ERROR_OPERATION_ABORTED;
        let (mut drive, silent) = io::pipe().unwrap();
        let (begun, begins) = mpsc::channel();
        let outer = thread::spawn(move || {
            let _short = drills::Dead::new(Path::new("another drive"));
            within(Path::new("asked"), Duration::from_secs(60), move || {
                begun.send(thread::current().id()).unwrap();
                drive.read(&mut [0]).map_err(|error| error.raw_os_error())
            })
        });
        let id = begins.recv_timeout(Duration::from_secs(30)).unwrap();
        // The read may not have begun yet. The threads of other tests are left alone.
        while !outer.is_finished() {
            for thread in asking().iter().filter(|thread| thread.thread().id() == id) {
                let_go(thread);
            }
            thread::sleep(Duration::from_millis(5));
        }
        let given_up = Some(ERROR_OPERATION_ABORTED as i32);
        assert_eq!(outer.join().unwrap(), Some(Err(given_up)));
        drop(silent);
    }

    #[test]
    fn a_late_answer_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("late.pdf");
        std::fs::write(&file, b"late").unwrap();
        let drive = drills::Dead::new(&file);
        assert!(is_silent(&file));
        drive.answer();
        // chance-ok: nothing tells that a late answer is ignored; a short pause can only miss it
        thread::sleep(Duration::from_millis(50));
        // This start has gone on without it, and does not wait for it again.
        assert!(is_silent(&file));
        assert_eq!(std::fs::read(&file).unwrap(), b"late");
        drills::next_start(&file);
        assert!(!is_silent(&file));
    }

    /// Every open works, and the first read never ends.
    #[test]
    fn work_on_a_drive_that_opens_and_never_delivers_is_left_behind_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let [dead, good, late] = ["dead.pdf", "good.pdf", "late"].map(|name| dir.path().join(name));
        for file in [&dead, &good] {
            std::fs::write(file, b"bytes").unwrap();
        }
        let drive = drills::Dead::in_reads(&dead);
        let (tx, answers) = mpsc::channel();
        let since = Instant::now();
        let target = late.clone();
        let found = work(&[good.clone(), dead.clone()], move || {
            let _ = tx.send(fsio::write_atomic(&target, b"late").map_err(|error| error.kind()));
        });
        assert!(found.is_none());
        assert!(
            since.elapsed() < Duration::from_secs(8),
            "{:?}",
            since.elapsed()
        );
        assert!(is_known_silent(&dead) && !is_known_silent(&good));
        // While it still waits, no second work may start beside it.
        assert!(!ask_again(std::slice::from_ref(&dead)));
        assert!(work(std::slice::from_ref(&dead), || ()).is_none());
        drive.answer();
        let answer = answers.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(answer, Err(io::ErrorKind::TimedOut));
        assert!(!late.exists());
        while !ask_again(std::slice::from_ref(&dead)) {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(work(&[dead], || 7), Some(7));
    }

    /// The app has gone on and made a file where the copy was to go.
    #[test]
    fn a_copy_that_goes_on_late_leaves_the_file_that_has_its_name_by_then() {
        for is_gone in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path().join("store");
            std::fs::create_dir(&store).unwrap();
            let (far, target) = (dir.path().join("far.pdf"), store.join("r2.pdf"));
            std::fs::write(&far, b"from the drive").unwrap();
            let drive = drills::Dead::in_copies(&far);
            let (tx, answers) = mpsc::channel();
            let (from, to) = (far.clone(), target.clone());
            let found = work(std::slice::from_ref(&far), move || {
                let _ = tx.send(fsio::copy_new_working(&from, &to).is_err());
            });
            assert!(found.is_none());
            std::fs::write(&target, b"of the running app").unwrap();
            if is_gone {
                std::fs::remove_file(&far).unwrap();
            }
            drive.answer();
            assert!(answers.recv_timeout(Duration::from_secs(30)).unwrap());
            assert_eq!(std::fs::read(&target).unwrap(), b"of the running app");
            assert_eq!(fsio::list(&store).unwrap(), ["r2.pdf"]);
            drills::next_start(&far);
        }
    }

    #[test]
    fn slow_work_on_a_drive_that_delivers_has_as_long_as_it_needs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("slow.pdf");
        std::fs::write(&file, vec![0; 100_000]).unwrap();
        let slow = || {
            // chance-ok: the slow work itself, longer than the limit; no answer is awaited
            thread::sleep(SHORT * 3);
            still_wanted().is_ok()
        };
        assert_eq!(
            watched(std::slice::from_ref(&file), SHORT, slow).ok(),
            Some(true)
        );
        // A file that is not there is an answer as well.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(watched(&[file], SHORT, slow).ok(), Some(true));
    }

    /// The file can be read all the time, and one change of its name never ends.
    #[test]
    fn a_step_that_never_ends_is_left_behind_though_its_drive_delivers() {
        use crate::store::drill::testing as hooks;
        let dir = tempfile::tempdir().unwrap();
        let [other, file, aside] =
            ["other.pdf", "book.pdf", "aside"].map(|name| dir.path().join(name));
        for file in [&other, &file] {
            std::fs::write(file, vec![0; 100_000]).unwrap();
        }
        let (ends, never) = mpsc::channel::<()>();
        let (tx, answers) = mpsc::channel();
        let (from, to) = (file.clone(), aside.clone());
        let (left, work, arrives) = watched(&[other, file.clone()], SHORT, move || {
            hooks::on("move-write-through", || {
                Err(io::Error::other("no such way"))
            });
            hooks::on("move-linked", move || {
                let _ = never.recv();
                Ok(())
            });
            let moved = fsio::move_to_missing(&from, &to, false);
            hooks::clear();
            let _ = tx.send((moved.is_err(), still_wanted().is_err()));
        })
        .unwrap_err();
        assert_eq!((left, arrives), (file.clone(), false));
        assert!(work.upgrade().is_some(), "it still holds what it has");
        // The late step changes nothing more: both names stay, as after a crash.
        drop(ends);
        let answer = answers.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(answer, (true, true));
        assert!(file.exists() && aside.exists());
    }

    /// A folder flush belongs to the destination in that folder, not an unrelated file beside or inside it.
    #[test]
    fn a_stuck_folder_flush_names_the_file_it_belongs_to() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other.pdf");
        let book_dir = dir.path().join("book-directory");
        std::fs::create_dir_all(&book_dir).unwrap();
        let sibling = book_dir.join("a-sibling.pdf");
        let file = book_dir.join("book.pdf");
        for path in [&other, &sibling, &file] {
            std::fs::write(path, vec![0; 100_000]).unwrap();
        }
        #[cfg(not(windows))]
        {
            use crate::store::drill::testing as hooks;
            let (ends, never) = mpsc::channel::<()>();
            let target = file.clone();
            let (left, _work, arrives) =
                watched(&[other.clone(), sibling, file.clone()], SHORT, move || {
                    hooks::on("full-sync", move || {
                        let _ = never.recv();
                        Ok(())
                    });
                    fsio::sync_parent(&target);
                    hooks::clear();
                })
                .unwrap_err();
            drop(ends);
            assert_eq!((left, arrives), (file.clone(), false));
        }
        let (ends, never) = mpsc::channel::<()>();
        let folder = book_dir.clone();
        let (left, _work, arrives) = watched(&[other, file.clone()], SHORT, move || {
            let _step = step(&folder);
            let _ = never.recv();
        })
        .unwrap_err();
        drop(ends);
        assert_eq!((left, arrives), (file, false));
    }

    /// A look before the last way to move a file, or before a removal, can wait for the drive. The answer comes when
    /// nobody waits any more, and then nothing is changed.
    #[test]
    fn a_late_answer_starts_no_further_change() {
        use crate::store::{drill::testing as hooks, replace};
        for (case, point) in [
            ("missing", "move-plain-rename"),
            ("new", "move-plain-rename"),
            ("new", "move-reserved"),
            ("recover", "journal-backup-checked"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let [file, target, backup] =
                ["book.pdf", "target.pdf", "book.pdf.bak-0123456789abcdef"]
                    .map(|name| dir.path().join(name));
            std::fs::write(&file, vec![0; 1000]).unwrap();
            if case == "recover" {
                std::fs::write(&backup, vec![1; 1000]).unwrap();
                let seen = |path| replace::snapshot_json(&replace::capture(path).unwrap());
                let journal = serde_json::json!({
                    "version": 1, "sourcePath": target, "destinationPath": file,
                    "backupPath": backup, "destinationSnapshot": seen(&backup),
                    "sourceSnapshot": seen(&file),
                });
                std::fs::write(replace::journal_path(&file), journal.to_string()).unwrap();
            }
            let (ends, never) = mpsc::channel::<()>();
            let (tx, answers) = mpsc::channel();
            let (from, to) = (file.clone(), target.clone());
            let stalled = file.clone();
            watched(std::slice::from_ref(&file), SHORT, move || {
                for way in [
                    "move-write-through",
                    "move-hard-link",
                    "move-exclusive-rename",
                ] {
                    hooks::on(way, || Err(io::Error::other("no such way")));
                }
                hooks::on(point, move || {
                    // During recovery validation no rename step is active, so the drive stops delivering reads.
                    let _dead = (case == "recover").then(|| drills::Dead::in_reads(&stalled));
                    let _ = never.recv();
                    Ok(())
                });
                let done = match case {
                    "missing" => fsio::move_to_missing(&from, &to, false),
                    "new" => fsio::move_to_new(&from, &to),
                    _ => replace::recover(&from).map(drop),
                };
                hooks::clear();
                let _ = tx.send(done.is_err());
            })
            .unwrap_err();
            drop(ends);
            let is_refused = answers.recv_timeout(Duration::from_secs(30)).unwrap();
            assert!(is_refused, "{case}, {point}");
            assert_eq!(std::fs::read(&file).unwrap(), vec![0; 1000]);
            // The empty file stays where it was made before the drive stopped, as after a crash.
            let made = std::fs::read(&target).ok();
            assert_eq!(
                made,
                (point == "move-reserved").then(Vec::new),
                "{case}, {point}"
            );
            assert_eq!(backup.exists(), case == "recover");
        }
    }

    /// The first question was answered, and then the drive stops in the middle of a read.
    #[test]
    fn a_look_at_a_file_ends_soon_after_its_drive_stops() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("own.pdf");
        std::fs::write(&file, vec![0; 100_000]).unwrap();
        assert_eq!(while_it_delivers(&file, BRIEF, || 7), Some(7));
        let drive = drills::Dead::in_reads(&file);
        assert_eq!(while_it_delivers(&file, BRIEF, || 7), None);
        assert!(
            !is_known_silent(&file),
            "a later start or a click asks it again"
        );
        drive.answer();
    }

    /// A file of the cloud refuses each piece while it is on its way.
    #[cfg(unix)]
    #[test]
    fn a_file_that_refuses_pieces_is_not_given_up() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("arrives.pdf");
        // Its error tells no more than that of such a file.
        std::os::unix::fs::symlink(&file, &file).unwrap();
        let (comes, wait) = mpsc::channel::<()>();
        let (left, work, arrives) = watched(std::slice::from_ref(&file), SHORT, move || {
            let _ = wait.recv();
        })
        .unwrap_err();
        assert_eq!((left.clone(), arrives), (file.clone(), true));
        leave_out(&left, Some(work), arrives);
        assert!(is_arriving(&file) && is_waited_for(&file));
        assert!(!ask_again(std::slice::from_ref(&file)));
        drop(comes);
        while is_waited_for(&file) {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(is_arriving(&file) && ask_again(std::slice::from_ref(&file)));
        assert!(!is_known_silent(&file));
    }

    #[test]
    fn work_goes_on_without_the_drives_that_stop_to_answer() {
        let dir = tempfile::tempdir().unwrap();
        let files = ["dead-1.pdf", "good.pdf", "dead-2.pdf"].map(|name| dir.path().join(name));
        for file in &files {
            std::fs::write(file, b"bytes").unwrap();
        }
        let drives = [0, 2].map(|place| drills::Dead::in_reads(&files[place]));
        let known = files.clone();
        let found = without_silent(&files, move || {
            known.each_ref().map(|file| is_known_silent(file))
        });
        assert_eq!(found, Some([true, false, true]));
        drop(drives);
    }

    #[test]
    fn without_silent_returns_none_in_bounded_time_when_outside_read_stays_stalled() {
        use std::sync::atomic::AtomicUsize;
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("inside.pdf");
        let outside = dir.path().join("outside.pdf");
        std::fs::write(&inside, b"inside").unwrap();
        std::fs::write(&outside, b"outside").unwrap();
        let drive = drills::Dead::in_reads(&outside);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_run = calls.clone();
        let outside_run = outside.clone();
        let since = Instant::now();
        let found = without_silent(std::slice::from_ref(&inside), move || {
            calls_run.fetch_add(1, Ordering::SeqCst);
            let _reading = reading(&outside_run);
            true
        });
        // chance-ok: bounded return when the stalled path outside `files` never answers
        assert!(since.elapsed() < Duration::from_secs(6));
        assert_eq!(found, None);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(is_known_silent(&outside));
        assert!(!is_known_silent(&inside));
        drive.answer();
        drills::next_start(&inside);
        drills::next_start(&outside);
    }

    #[test]
    fn a_silent_file_only_shortens_patience_for_its_own_drive() {
        let mut known = BTreeMap::new();
        known.insert(PathBuf::from(r"\\srv\dead\a.pdf"), Left::default());
        for same in [
            r"\\srv\dead\sub\b.pdf",
            "//SRV/DEAD/c.pdf",
            r"\\?\UNC\srv\dead\d.pdf",
        ] {
            assert_eq!(
                limit_for_in(&[PathBuf::from(same)], &known),
                LATER,
                "{same} shares a root with the silent share"
            );
        }
        for other in [
            r"\\srv\good\a.pdf",
            r"\\other\dead\a.pdf",
            r"\\srv\dead\..\good\a.pdf",
            "//?/C:/book.pdf",
            r"C:\book.pdf",
            r"Z:\book.pdf",
            "/Users/alice/book.pdf",
            "/tmp/book.pdf",
            "relative/book.pdf",
        ] {
            assert_eq!(
                limit_for_in(&[PathBuf::from(other)], &known),
                SILENCE,
                "{other} must not be shortened by another share"
            );
        }
        // Mixed batch keeps full time if any file is on another or unknown drive.
        assert_eq!(
            limit_for_in(
                &[
                    PathBuf::from(r"\\srv\dead\b.pdf"),
                    PathBuf::from(r"\\srv\dead\c.pdf")
                ],
                &known
            ),
            LATER
        );
        assert_eq!(
            limit_for_in(
                &[
                    PathBuf::from(r"\\srv\dead\b.pdf"),
                    PathBuf::from(r"\\srv\good\c.pdf")
                ],
                &known
            ),
            SILENCE
        );
        assert_eq!(limit_for_in(std::iter::empty::<&Path>(), &known), SILENCE);

        // Windows drive letters scope per letter and ignore drive-relative or `..` paths.
        known.clear();
        known.insert(PathBuf::from(r"Z:\dead.pdf"), Left::default());
        assert_eq!(
            limit_for_in(&[PathBuf::from("z:/sub/other.pdf")], &known),
            LATER
        );
        assert_eq!(
            limit_for_in(&[PathBuf::from(r"\\?\Z:\other.pdf")], &known),
            LATER
        );
        for other in [
            r"C:\local.pdf",
            r"Y:\other.pdf",
            r"Z:\..\other.pdf",
            "Z:relative.pdf",
        ] {
            assert_eq!(
                limit_for_in(&[PathBuf::from(other)], &known),
                SILENCE,
                "{other} must keep full patience"
            );
        }

        // A silent file whose drive cannot be told never shortens any other path.
        known.clear();
        known.insert(PathBuf::from("/Users/alice/dead.pdf"), Left::default());
        for path in [
            "/Users/alice/other.pdf",
            "/tmp/other.pdf",
            r"\\srv\dead\a.pdf",
            r"Z:\a.pdf",
        ] {
            assert_eq!(
                limit_for_in(&[PathBuf::from(path)], &known),
                SILENCE,
                "unknown-drive silent file must not shorten {path}"
            );
        }

        // Unix mount roots match per mount, reject `..`, and never match plain local folders.
        for (a, same, other, escape) in [
            (
                "/Volumes/Dead/a.pdf",
                "/Volumes/Dead/sub/b.pdf",
                "/Volumes/Good/a.pdf",
                "/Volumes/Dead/../Good/a.pdf",
            ),
            (
                "/mnt/dead/a.pdf",
                "/mnt/dead/sub/b.pdf",
                "/mnt/good/a.pdf",
                "/mnt/dead/../good/a.pdf",
            ),
            (
                "/media/alice/dead/a.pdf",
                "/media/alice/dead/sub/b.pdf",
                "/media/alice/good/a.pdf",
                "/media/alice/dead/../good/a.pdf",
            ),
            (
                "/run/media/alice/dead/a.pdf",
                "/run/media/alice/dead/sub/b.pdf",
                "/run/media/alice/good/a.pdf",
                "/run/media/alice/dead/../good/a.pdf",
            ),
            (
                "/run/user/1000/gvfs/dead/a.pdf",
                "/run/user/1000/gvfs/dead/sub/b.pdf",
                "/run/user/1000/gvfs/good/a.pdf",
                "/run/user/1000/gvfs/dead/../good/a.pdf",
            ),
        ] {
            let root = unix_mount(Path::new(a));
            assert!(root.is_some(), "{a}");
            assert_eq!(unix_mount(Path::new(same)), root, "{same}");
            assert_ne!(unix_mount(Path::new(other)), root, "{other}");
            assert_eq!(unix_mount(Path::new(escape)), None, "{escape}");
        }
        assert_eq!(unix_mount(Path::new("/Users/alice/book.pdf")), None);
        assert_eq!(unix_mount(Path::new("/home/alice/book.pdf")), None);
        assert_eq!(unix_mount(Path::new("/tmp/book.pdf")), None);

        // Live `SILENT` map via `patience_for` / `patience_for_all`: same share gets LATER,
        // another share or mixed batch gets SILENCE.
        let live_dead = PathBuf::from(r"\\srv-live-scope\dead\a.pdf");
        let live_sibling = PathBuf::from(r"\\srv-live-scope\dead\sub\b.pdf");
        let live_other = PathBuf::from(r"\\srv-live-scope\good\a.pdf");
        give_up(&live_dead);
        let same_limit = patience_for(&live_sibling);
        let other_limit = patience_for(&live_other);
        let batch_same = patience_for_all([live_sibling.as_path()]);
        let batch_mixed = patience_for_all([live_sibling.as_path(), live_other.as_path()]);
        let _ = ask_again(std::slice::from_ref(&live_dead));
        assert_eq!(same_limit, LATER);
        assert_eq!(other_limit, SILENCE);
        assert_eq!(batch_same, LATER);
        assert_eq!(batch_mixed, SILENCE);
    }

    #[test]
    fn a_mixed_probe_keeps_full_patience_until_only_the_silent_drive_remains() {
        let mut known = BTreeMap::new();
        known.insert(
            PathBuf::from(r"\\srv-mix\dead\already.pdf"),
            Left::default(),
        );
        let good = PathBuf::from(r"\\srv-mix\good\ok.pdf");
        let dead = PathBuf::from(r"\\srv-mix\dead\sibling.pdf");
        let mut asked_limits = Vec::new();
        let good_name = good.clone();
        let left = asked_with(
            BTreeSet::from([good.clone(), dead.clone()]),
            |remaining| {
                let d = limit_for_in(remaining, &known);
                asked_limits.push((remaining.len(), d));
                if d == LATER {
                    Duration::from_millis(200)
                } else {
                    SHORT
                }
            },
            move |file, _| {
                if file != good_name {
                    forever();
                }
            },
        );
        assert_eq!(left, BTreeSet::from([dead]));
        assert_eq!(asked_limits, [(2, SILENCE), (1, LATER)]);
    }

    #[test]
    fn many_files_on_one_dead_share_at_start_cost_one_wait() {
        let known = BTreeMap::new();
        let good = PathBuf::from(r"\\srv-start\good\ok.pdf");
        let dead: BTreeSet<_> = (1..=4)
            .map(|n| PathBuf::from(format!(r"\\srv-start\dead\doc-{n}.pdf")))
            .collect();
        let mut all = dead.clone();
        all.insert(good.clone());
        let mut asked_limits = Vec::new();
        let good_name = good.clone();
        let left = asked_with(
            all,
            |remaining| {
                let d = limit_for_in(remaining, &known);
                asked_limits.push((remaining.len(), d));
                Duration::from_millis(200)
            },
            move |file, _| {
                if file != good_name {
                    forever();
                }
            },
        );
        assert_eq!(left, dead);
        assert_eq!(asked_limits, [(5, SILENCE), (4, SILENCE)]);
    }

    #[test]
    fn silent_with_reads_catches_blocking_reads_in_one_wait_and_skips_cloud_files() {
        assert_eq!(unix_mount(Path::new("/data/books/doc-0.pdf")), None);
        assert_ne!(
            drive_of(Path::new(r"Y:\books\a.pdf")),
            drive_of(Path::new(r"Z:\books\b.pdf"))
        );

        let dir = tempfile::tempdir().unwrap();
        let folders = [
            dir.path().join("data").join("books"),
            dir.path().join("alias-a").join("books"),
            dir.path().join("alias-b").join("books"),
        ];
        for folder in &folders {
            std::fs::create_dir_all(folder).unwrap();
        }
        let mut dead_files = Vec::new();
        let mut drives = Vec::new();
        for index in 0..20usize {
            let folder = &folders[index % folders.len()];
            let path = folder.join(format!("dead-{index:02}.pdf"));
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            drives.push(drills::Dead::in_reads(&path));
            dead_files.push(path);
        }

        // Healthy slow file in read_bytes: finishes reading before the timeout and is not silent.
        let slow = folders[0].join("slow.pdf");
        std::fs::write(&slow, b"%PDF-1.4 slow\n").unwrap();
        let slow_drive = drills::Dead::in_reads(&slow);
        let wake_slow = thread::spawn(move || {
            // chance-ok: simulates a slow healthy read that completes before the 1.5s limit
            thread::sleep(Duration::from_millis(300));
            slow_drive.answer();
        });

        // Cloud-only file in read_bytes: excluded from sample reads, so never blocks or downloads.
        let cloud = folders[0].join("cloud.pdf");
        std::fs::write(&cloud, b"%PDF-1.4 cloud\n").unwrap();
        let _cloud_mark = crate::application::online::FakeOnline::mark(&cloud);
        drives.push(drills::Dead::in_reads(&cloud));

        // Plain metadata-only and unlinked ReadIfLinked files: open succeeds without a sample read.
        let metadata_only = folders[0].join("metadata-only.pdf");
        std::fs::write(&metadata_only, b"%PDF-1.4 meta\n").unwrap();
        drives.push(drills::Dead::in_reads(&metadata_only));
        let unlinked = folders[0].join("unlinked.pdf");
        std::fs::write(&unlinked, b"%PDF-1.4 plain\n").unwrap();
        drives.push(drills::Dead::in_reads(&unlinked));
        // Metadata keeps the open check for destinations; MetadataOnly stops after metadata.
        let open_stalls_dest = folders[0].join("open-stalls-dest.pdf");
        std::fs::write(&open_stalls_dest, b"%PDF-1.4 dest\n").unwrap();
        drives.push(drills::Dead::in_opens(&open_stalls_dest));
        let open_stalls_hidden = folders[0].join("open-stalls-hidden.tmp");
        std::fs::write(&open_stalls_hidden, b"hidden staging").unwrap();
        drives.push(drills::Dead::in_opens(&open_stalls_hidden));

        let probes: Vec<_> = dead_files
            .iter()
            .cloned()
            .chain([slow.clone(), cloud.clone()])
            .map(|p| (p, Probe::Read))
            .chain([
                (metadata_only.clone(), Probe::Metadata),
                (unlinked.clone(), Probe::ReadIfLinked),
                (open_stalls_dest.clone(), Probe::Metadata),
                (open_stalls_hidden.clone(), Probe::MetadataOnly),
            ])
            .collect();
        let since = Instant::now();
        let found = silent_with_probes(probes);
        let elapsed = since.elapsed();
        wake_slow.join().unwrap();

        // chance-ok: twenty blocking-read files share one 1.5s parallel wait rather than twenty serial waits
        assert!(
            elapsed < Duration::from_secs(8),
            "parallel sample-read probe should cost one wait, took {elapsed:?}"
        );
        let expected: BTreeSet<_> = dead_files
            .iter()
            .cloned()
            .chain([open_stalls_dest.clone()])
            .collect();
        assert_eq!(found, expected);
        assert!(!is_known_silent(&slow));
        assert!(!is_known_silent(&cloud));
        assert!(!is_known_silent(&metadata_only));
        assert!(!is_known_silent(&unlinked));
        assert!(is_known_silent(&open_stalls_dest));
        assert!(!is_known_silent(&open_stalls_hidden));

        for drive in drives {
            drive.answer();
        }
        for file in dead_files.iter().chain([
            &slow,
            &cloud,
            &metadata_only,
            &unlinked,
            &open_stalls_dest,
            &open_stalls_hidden,
        ]) {
            drills::next_start(file);
        }
    }

    #[test]
    fn pulse_watches_the_actively_read_hidden_file_while_visible_destination_answers() {
        use crate::store::drill::testing as hooks;
        let dir = tempfile::tempdir().unwrap();
        let visible = dir.path().join("book.pdf");
        let hidden = crate::store::replace::sibling_temp(&visible);
        std::fs::write(&visible, vec![b'A'; 64 << 10]).unwrap();
        std::fs::hard_link(&visible, &hidden).unwrap();

        let (release, blocked) = mpsc::channel::<()>();
        let watchdog = thread::spawn(move || {
            // chance-ok: safety cap so a broken pulse fails the assertion instead of hanging forever
            thread::sleep(SHORT * 5);
            drop(release);
        });
        let (left_path, right_path) = (hidden.clone(), visible.clone());
        let stalled = hidden.clone();
        let since = Instant::now();
        let result = watched(std::slice::from_ref(&visible), SHORT, move || {
            hooks::on("content-read", move || {
                let _dead = drills::Dead::in_reads(&stalled);
                let _ = blocked.recv();
                Ok(())
            });
            let _ = fsio::is_proved_same_file(&left_path, &right_path);
            hooks::clear();
        });
        let elapsed = since.elapsed();
        watchdog.join().unwrap();

        let err = result.expect_err(
            "read stuck on hidden staging file must time out even while visible destination answers",
        );
        assert_eq!(
            err.0, hidden,
            "timeout must name the stuck hidden staging file, not the healthy visible destination"
        );
        // chance-ok: must time out around SHORT (1s), well before the 5s watchdog releases the hook
        assert!(
            elapsed < SHORT * 4,
            "pulse must watch the hidden file being read instead of reporting visible destination health (took {elapsed:?})"
        );
        drills::next_start(&hidden);
        drills::next_start(&visible);
    }

    #[test]
    fn a_missing_file_and_a_folder_answer() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_silent(dir.path()));
        assert!(!is_silent(&dir.path().join("missing/none.pdf")));
        assert!(require(&dir.path().join("missing")).is_ok());
    }
}
