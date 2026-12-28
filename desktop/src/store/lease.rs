//! Leases (section 10.2, S0 and S6).
//!
//! A destination lock serializes check-and-replace sequences on one name across documents and windows, as
//! `withOriginalPathMutationLock` does. When its holder waits for a drive that stopped to answer, and the app
//! has gone on without it, the lock is refused: what that holder asked of the drive can still happen. The same
//! holds for another process, also for one that has ended for its user but not for the system (`name_locks`).
//! A read lease pins a revision file for a reader outside the store (a view session, a print job, a transfer)
//! until it is released: a change that stops naming the file retires it only once no lease holds it.

use super::{
    name_locks,
    place::{self, Slots},
    reach,
};
use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

struct Held {
    /// None for every name.
    slots: Option<Slots>,
    holder: Arc<reach::Waiter>,
    /// The one that took it, and that does all its changes.
    thread: ThreadId,
    /// When it last got on with its work.
    beat: Instant,
    /// Shows others the same.
    names: Weak<name_locks::Held>,
    #[cfg(test)]
    app: BTreeSet<PathBuf>,
}

impl Held {
    /// Whether this thread holds all of `slots` with it.
    fn covers(&self, slots: Option<&Slots>) -> bool {
        self.thread == thread::current().id()
            && match (&self.slots, slots) {
                (None, _) => true,
                (Some(held), Some(slots)) => slots.is_subset(held),
                _ => false,
            }
    }

    fn meets(&self, other: &Self) -> bool {
        #[cfg(test)]
        if self.app.is_disjoint(&other.app) {
            return false;
        }
        match (&self.slots, &other.slots) {
            (Some(ours), Some(theirs)) => !ours.is_disjoint(theirs),
            _ => true,
        }
    }
}

struct Locks {
    held: Mutex<Vec<Held>>,
    released: Condvar,
}

fn locks() -> &'static Locks {
    static LOCKS: OnceLock<Locks> = OnceLock::new();
    LOCKS.get_or_init(|| Locks {
        held: Mutex::new(Vec::new()),
        released: Condvar::new(),
    })
}

/// The key two spellings of one destination share: its folder resolved, case folded where the system
/// usually ignores case. A drive that does not answer cannot resolve it any more.
pub fn lookup_key(path: &Path) -> String {
    folded(resolved(path).as_deref().unwrap_or(path))
}

fn resolved(path: &Path) -> Option<PathBuf> {
    if reach::is_known_silent(path) {
        return None;
    }
    Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
}

fn folded(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    if cfg!(any(windows, target_vendor = "apple")) {
        text.to_lowercase()
    } else {
        text
    }
}

pub struct DestinationLock {
    holder: Arc<reach::Waiter>,
    names: Arc<name_locks::Held>,
}

// A startup record can restore only names it displaced. Index its recorded spellings
// without asking a drive. The worker takes the normal cross-process locks before any move.
type Restoring = BTreeSet<String>;
static RESTORING: Mutex<Vec<Weak<Restoring>>> = Mutex::new(Vec::new());

pub(crate) fn reserve_restores<'a>(files: impl Iterator<Item = &'a Path>) -> Arc<Restoring> {
    let files = files.flat_map(|p| [p, Path::new(p.file_name().unwrap_or_default())]);
    let names = Arc::new(files.map(folded).collect());
    let mut pending = RESTORING.lock().unwrap_or_else(PoisonError::into_inner);
    pending.retain(|p| p.strong_count() != 0);
    pending.push(Arc::downgrade(&names));
    names
}

// The window can compare names immediately. Resolve a possible alias only on the file worker.
pub(crate) fn may_restore(path: &Path) -> bool {
    restoring(Path::new(path.file_name().unwrap_or_default()))
}

pub(crate) fn restoring_on_disk(path: &Path) -> bool {
    may_restore(path) && resolved(path).is_none_or(|p| restoring(&super::fsio::plain(p)))
}

pub(crate) fn restoring(path: &Path) -> bool {
    let key = folded(path);
    RESTORING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .any(|names| names.contains(&key))
}

/// The work of this thread on a file has got on. Whoever waits for a lock that this thread holds waits on: a large
/// file takes its time, and only a drive that shows no progress may be silent. Costs nothing in between.
pub(super) fn beat() {
    thread_local!(static LAST: Cell<Option<Instant>> = const { Cell::new(None) });
    if (LAST.get()).is_some_and(|last| last.elapsed() < name_locks::BEAT) {
        return;
    }
    LAST.set(Some(Instant::now()));
    reach::advanced();
    let this = thread::current().id();
    let mut names = Vec::new();
    for held in held().iter_mut().filter(|held| held.thread == this) {
        held.beat = Instant::now();
        names.extend(held.names.upgrade());
    }
    for names in names {
        names.beat();
    }
}

impl Drop for DestinationLock {
    fn drop(&mut self) {
        self.names = Default::default();
        held().retain(|held| !Arc::ptr_eq(&held.holder, &self.holder));
        locks().released.notify_all();
    }
}

/// Whether a publish of this app can still change `destination`. One of a name with the same lock counts too.
pub fn is_held(destination: &Path) -> bool {
    let asked = asked(destination);
    held().iter().any(|held| held.meets(&asked))
}

fn held() -> MutexGuard<'static, Vec<Held>> {
    locks().held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until no other publish holds the name of `destination`, then holds it until the guard drops. Fails while
/// one that stayed behind holds it, and when another neither lets go of it nor gets on with its work in time: its
/// drive may not answer. The file can be another one by then, so the caller looks at it only now.
pub fn lock_destination(destination: &Path) -> io::Result<DestinationLock> {
    if restoring(destination) {
        return Err(name_locks::still_waits());
    }
    lock_destinations([destination])
}

/// `lock_destination` of all of `destinations` at once.
pub fn lock_destinations<'a>(
    destinations: impl IntoIterator<Item = &'a Path>,
) -> io::Result<DestinationLock> {
    let destinations: Vec<_> = destinations.into_iter().collect();
    lock(
        &destinations,
        reach::patience_for_all(&destinations),
        name_locks::PATIENCE,
    )
}

/// `here` and `elsewhere`: how long it waits for a step of this process and of another one that shows no progress.
fn lock(files: &[&Path], here: Duration, elsewhere: Duration) -> io::Result<DestinationLock> {
    reach::still_wanted()?;
    let mut slots = place::slots(files);
    loop {
        // Dropped before the next round: nothing gets from some names to all of them.
        reach::still_wanted()?;
        let mut lock = hold(files, slots.clone(), here)?;
        if let Some(names) = name_locks::take(slots.as_ref(), elsewhere)? {
            lock.names = Arc::new(names);
            if let Some(ours) = (held().iter_mut()).find(|it| Arc::ptr_eq(&it.holder, &lock.holder))
            {
                ours.names = Arc::downgrade(&lock.names);
            }
            // An entry can have got another name before the lock was there.
            if slots.is_none() || slots == place::slots(files) {
                return Ok(lock);
            }
        }
        slots = None;
    }
}

/// `base` with an ending that nobody can have used, and its lock if there is one. No other step can be meant for that
/// name, and it is only written with `publication::Expected::Fresh`, so it needs none: this is how to save while the
/// locks cannot be used, or while a step that hangs has all of them.
pub(super) fn fresh(base: &Path) -> io::Result<(PathBuf, Option<DestinationLock>)> {
    for _ in 0..8 {
        let file = new_name(base)?;
        match lock(&[&file], Duration::ZERO, Duration::ZERO) {
            Ok(lock) => return Ok((file, Some(lock))),
            Err(error) if name_locks::unknown(&error).is_some() => break,
            // Another file has its slot. The next name has another one.
            Err(_) => {}
        }
    }
    Ok((new_name(base)?, None))
}

/// The lock of a name beside a document whose lock the caller holds, without waiting, as another writer can wait
/// for that one. None when what this thread holds covers the name. `AlreadyExists` while another writer has it.
pub(super) fn beside(file: &Path) -> io::Result<Option<DestinationLock>> {
    let slots = place::slots(&[file]);
    let is_covered = held().iter().any(|held| held.covers(slots.as_ref()));
    if is_covered {
        return Ok(None);
    }
    match lock(&[file], Duration::ZERO, Duration::ZERO) {
        Ok(lock) => Ok(Some(lock)),
        Err(error)
            if error.kind() == io::ErrorKind::TimedOut && name_locks::unknown(&error).is_none() =>
        {
            Err(io::ErrorKind::AlreadyExists.into())
        }
        Err(error) => Err(error),
    }
}

pub(super) fn new_name(base: &Path) -> io::Result<PathBuf> {
    let suffix = format!(" ({})", super::fsio::random_hex(8));
    let name = base.file_name().unwrap_or_default().to_string_lossy();
    let name = super::publication::name_with_suffix(&name, &suffix)?;
    Ok(base.with_file_name(name))
}

/// Many tests run as as many apps in one process: those with the same state folder, or without one the same folder.
#[cfg(test)]
fn app(files: &[&Path]) -> BTreeSet<PathBuf> {
    if let Some(state) = name_locks::state() {
        return [state].into();
    }
    let folders = files.iter().filter_map(|file| file.parent());
    folders
        .flat_map(|folder| {
            let real = std::fs::canonicalize(folder);
            [real.unwrap_or_else(|_| folder.into()), folder.into()]
        })
        .collect()
}

fn hold(files: &[&Path], slots: Option<Slots>, limit: Duration) -> io::Result<DestinationLock> {
    #[cfg(not(test))]
    let _ = files;
    let holder = Arc::new(reach::waiter());
    let ours = Held {
        slots,
        holder: holder.clone(),
        thread: thread::current().id(),
        beat: Instant::now(),
        names: Weak::new(),
        #[cfg(test)]
        app: app(files),
    };
    let since = Instant::now();
    let left = |other: &Held| {
        if other.holder.is_left() {
            return Duration::ZERO;
        }
        // One that waits for every name can meet new writers for ever, so it waits only for its own limit then. In
        // another app it cannot tell them apart either (`name_locks::Held::beat`).
        let is_one = ours.slots.is_some() || other.slots.is_none();
        let since = if is_one { since.max(other.beat) } else { since };
        limit.saturating_sub(since.elapsed())
    };
    let mut held = held();
    while let Some(left) = (held.iter().filter(|other| other.meets(&ours)))
        .map(left)
        .min()
    {
        if left.is_zero() {
            return Err(name_locks::still_waits());
        }
        // Nothing tells when a holder is left behind.
        held = locks()
            .released
            .wait_timeout(held, left.min(Duration::from_secs(1)))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    held.push(ours);
    Ok(DestinationLock {
        holder,
        names: Default::default(),
    })
}

/// Fails while a step that stayed behind in this process can still change the file at `destination`. Another
/// process shows only when the Save takes its lock.
pub fn is_free(destination: &Path) -> io::Result<()> {
    let asked = asked(destination);
    if (held().iter()).any(|held| held.holder.is_left() && held.meets(&asked)) {
        return Err(name_locks::still_waits());
    }
    Ok(())
}

/// Stands for a step on `destination`, and holds nothing.
fn asked(destination: &Path) -> Held {
    Held {
        slots: place::slots(&[destination]),
        holder: Arc::new(reach::waiter()),
        thread: thread::current().id(),
        beat: Instant::now(),
        names: Weak::new(),
        #[cfg(test)]
        app: app(&[destination]),
    }
}

#[cfg(test)]
pub fn is_left_locked(destination: &Path) -> bool {
    is_free(destination).is_err() || lock_destination(destination).is_err()
}

#[derive(Default)]
struct Table {
    _scratch: Option<crate::engine::Scratch>,
    counts: HashMap<String, usize>,
    /// Files the manifest no longer names, kept while a lease holds them.
    retiring: HashSet<String>,
    named: BTreeSet<String>,
}

/// The read leases of one document directory.
#[derive(Clone, Default)]
pub struct Leases {
    table: Arc<Mutex<Table>>,
}

impl Leases {
    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn acquire(&self, dir: &Path, file: &str, length: u64) -> ReadLease {
        *self.table().counts.entry(file.into()).or_insert(0) += 1;
        ReadLease {
            leases: self.clone(),
            path: dir.join(file),
            file: file.into(),
            length,
        }
    }

    /// Records what the new manifest names and answers the files to remove now; leased ones wait.
    pub fn retire(&self, named: BTreeSet<String>, unnamed: Vec<String>) -> Vec<String> {
        let mut table = self.table();
        table.named = named;
        let mut now = Vec::new();
        for file in unnamed {
            if table.counts.get(&file).copied().unwrap_or(0) > 0 {
                table.retiring.insert(file);
            } else {
                now.push(file);
            }
        }
        now
    }

    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    pub fn leased(&self, file: &str) -> bool {
        self.table().counts.get(file).copied().unwrap_or(0) > 0
    }
}

/// Exactly `length` bytes of the revision file at `path` stay readable while this lives.
pub struct ReadLease {
    leases: Leases,
    pub path: PathBuf,
    file: String,
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    pub length: u64,
}

impl ReadLease {
    /// The recovery input stays private until its last view or worker lets go.
    pub fn recovered(scratch: crate::engine::Scratch, length: u64) -> Self {
        let leases = Leases::default();
        let lease = leases.acquire(scratch.path(), "opened.pdf", length);
        leases.table()._scratch = Some(scratch);
        lease
    }

    /// Another one of the same bytes.
    pub fn again(&self) -> Self {
        *self
            .leases
            .table()
            .counts
            .entry(self.file.clone())
            .or_insert(0) += 1;
        Self {
            leases: self.leases.clone(),
            path: self.path.clone(),
            file: self.file.clone(),
            length: self.length,
        }
    }
}

impl Drop for ReadLease {
    fn drop(&mut self) {
        let mut table = self.leases.table();
        let count = table.counts.entry(self.file.clone()).or_insert(1);
        *count -= 1;
        if *count > 0 {
            return;
        }
        table.counts.remove(&self.file);
        let is_last = table.retiring.remove(&self.file) && !table.named.contains(&self.file);
        drop(table);
        if is_last {
            // S6: the last holder released a file nothing names. A failure leaves it to recovery.
            let _ = super::fsio::remove(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As between two apps: `name_locks`.
    #[test]
    fn one_that_wants_every_name_is_refused_beside_a_writer_that_hangs() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().to_owned();
        name_locks::begin(&state);
        let [hangs, healthy, new] =
            ["Hangs.pdf", "Healthy.pdf", "New.pdf"].map(|name| dir.path().join(name));
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let (holds, held) = std::sync::mpsc::channel();
        let writer = thread::spawn(move || {
            name_locks::begin(&state);
            let _own = hold(&[&healthy], place::slots(&[&healthy]), Duration::ZERO).unwrap();
            holds.send(()).unwrap();
            let until = Instant::now() + Duration::from_secs(20);
            while stopped.recv_timeout(Duration::from_millis(50)).is_err() {
                beat();
                if Instant::now() > until {
                    return false;
                }
            }
            true
        });
        held.recv().unwrap();
        // The healthy one is the first that is found.
        let hangs = hold(&[&hangs], place::slots(&[&hangs]), Duration::ZERO).unwrap();
        assert!(hold(&[&new], None, Duration::from_secs(1)).is_err());
        drop(hangs);
        // Writers that get on can follow each other for ever.
        assert!(hold(&[&new], None, Duration::from_secs(1)).is_err());
        let _ = stop.send(());
        assert!(writer.join().unwrap(), "it waited for the healthy one");
    }
}
