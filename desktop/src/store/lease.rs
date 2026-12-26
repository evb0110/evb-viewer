//! Leases (section 10.2, S0 and S6).
//!
//! A destination lock serializes check-and-replace sequences on one file across documents and windows, as
//! `withOriginalPathMutationLock` does. When its holder waits for a drive that stopped to answer, and the app
//! has gone on without it, the lock is refused: what that holder asked of the drive can still happen. The same
//! holds for another process, also for one that has ended for its user but not for the system (`claims`).
//! A read lease pins a revision file for a reader outside the store (a view session, a print job, a transfer)
//! until it is released: a change that stops naming the file retires it only once no lease holds it.

use super::{claims, place::Place, reach};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

struct Held {
    place: Place,
    holder: Arc<reach::Waiter>,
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
/// usually ignores case.
pub fn lookup_key(path: &Path) -> String {
    let resolved = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !reach::is_known_silent(path) => {
            std::fs::canonicalize(parent)
                .map(|parent| parent.join(name))
                .unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    };
    folded(&resolved)
}

fn folded(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    if cfg!(any(windows, target_vendor = "apple")) {
        text.to_lowercase()
    } else {
        text
    }
}

/// A drive that does not answer cannot resolve a folder any more, so the spelling counts too.
pub(super) fn spellings(destination: &Path) -> BTreeSet<String> {
    [folded(destination), lookup_key(destination)].into()
}

pub struct DestinationLock {
    holder: Arc<reach::Waiter>,
    claim: Option<claims::Claim>,
}

impl Drop for DestinationLock {
    fn drop(&mut self) {
        self.claim = None;
        held().retain(|held| !Arc::ptr_eq(&held.holder, &self.holder));
        locks().released.notify_all();
    }
}

fn held() -> MutexGuard<'static, Vec<Held>> {
    locks().held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until no other publish holds `destination`, then holds it until the guard drops. Fails while one
/// that stayed behind holds it, and when another does not let go of it in time: its drive may not answer.
pub fn lock_destination(destination: &Path) -> io::Result<DestinationLock> {
    lock_destinations([destination])
}

/// `lock_destination` of all of `destinations`, in their order.
pub fn lock_destinations<'a>(
    destinations: impl IntoIterator<Item = &'a Path>,
) -> io::Result<DestinationLock> {
    reach::still_wanted()?;
    let destinations: Vec<_> = destinations.into_iter().collect();
    let is_new = destinations.iter().all(|file| is_new(file));
    let mut lock = DestinationLock {
        holder: Arc::new(reach::waiter()),
        claim: None,
    };
    let places = Place::all(destinations);
    for place in &places {
        hold(place, &lock.holder)?;
    }
    lock.claim = claims::take(&places, is_new)?;
    Ok(lock)
}

/// Names that this process made up. No other one can have claimed them.
static NEW_NAMES: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// `name` in `folder` with an ending that nobody can have used, so a step that an earlier Save left behind
/// cannot hit it. The way to save while nobody can tell which files those are (`claims`).
pub(crate) fn new_name(folder: &Path, name: &str) -> io::Result<PathBuf> {
    let suffix = format!(" ({})", super::fsio::random_hex(8));
    let name = super::publication::name_with_suffix(name, &suffix)?;
    let mut names = NEW_NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    names.insert(name.clone());
    Ok(folder.join(name))
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// As in another start, which did not make `file` up.
    pub(crate) fn forget(file: &Path) {
        let name = file.file_name().unwrap().to_str().unwrap();
        let mut names = NEW_NAMES.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(names.remove(name));
    }
}

fn is_new(file: &Path) -> bool {
    let names = NEW_NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let name = file.file_name().and_then(|name| name.to_str());
    name.is_some_and(|name| names.contains(name))
}

fn hold(place: &Place, holder: &Arc<reach::Waiter>) -> io::Result<()> {
    let since = Instant::now();
    let mut held = held();
    while let Some(other) =
        (held.iter()).find(|held| !Arc::ptr_eq(&held.holder, holder) && held.place.may_be(place))
    {
        let left = reach::patience().saturating_sub(since.elapsed());
        if other.holder.is_left() || left.is_zero() {
            return Err(claims::still_waits());
        }
        // Nothing tells when a holder is left behind.
        held = locks()
            .released
            .wait_timeout(held, left.min(Duration::from_secs(1)))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    held.push(Held {
        place: place.clone(),
        holder: holder.clone(),
    });
    Ok(())
}

/// Fails while a step that stayed behind here, or one of another process, can still change the file at
/// `destination`, and while nobody can tell.
pub fn is_free(destination: &Path) -> io::Result<()> {
    let place = Place::of(destination);
    if (held().iter()).any(|held| held.holder.is_left() && held.place.may_be(&place)) {
        return Err(claims::still_waits());
    }
    claims::look(std::slice::from_ref(&place), is_new(destination))
}

#[cfg(test)]
pub fn is_left_locked(destination: &Path) -> bool {
    is_free(destination).is_err()
}

#[derive(Default)]
struct Table {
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
