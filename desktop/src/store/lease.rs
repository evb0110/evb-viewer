//! Leases (section 10.2, S0 and S6).
//!
//! A destination lock serializes check-and-replace sequences on one file across documents and windows, as
//! `withOriginalPathMutationLock` does. A read lease pins a revision file for a reader outside the store (a
//! view session, a print job, a transfer) until it is released: a change that stops naming the file retires
//! it only once no lease holds it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

struct Locks {
    held: Mutex<HashSet<String>>,
    released: Condvar,
}

fn locks() -> &'static Locks {
    static LOCKS: OnceLock<Locks> = OnceLock::new();
    LOCKS.get_or_init(|| Locks {
        held: Mutex::new(HashSet::new()),
        released: Condvar::new(),
    })
}

/// The key two spellings of one destination share: its folder resolved, case folded where the system
/// usually ignores case.
pub fn lookup_key(path: &Path) -> String {
    let resolved = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    };
    let text = resolved.to_string_lossy().into_owned();
    if cfg!(any(windows, target_vendor = "apple")) {
        text.to_lowercase()
    } else {
        text
    }
}

pub struct DestinationLock {
    key: String,
}

impl Drop for DestinationLock {
    fn drop(&mut self) {
        let locks = locks();
        locks
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.key);
        locks.released.notify_all();
    }
}

/// Whether a publish of this app holds `destination`.
pub fn is_held(destination: &Path) -> bool {
    let key = lookup_key(destination);
    let held = locks().held.lock();
    held.unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&key)
}

/// Waits until no other publish holds `destination`, then holds it until the guard drops.
pub fn lock_destination(destination: &Path) -> DestinationLock {
    let key = lookup_key(destination);
    let locks = locks();
    let mut held = locks
        .held
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    while held.contains(&key) {
        held = locks
            .released
            .wait(held)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    held.insert(key.clone());
    DestinationLock { key }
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

impl Drop for ReadLease {
    fn drop(&mut self) {
        let mut table = self.leases.table();
        let count = table.counts.entry(self.file.clone()).or_insert(1);
        *count -= 1;
        if *count > 0 {
            return;
        }
        table.counts.remove(&self.file);
        if table.retiring.remove(&self.file) && !table.named.contains(&self.file) {
            // S6: the last holder released a file nothing names. A failure leaves it to recovery.
            let _ = super::fsio::remove(&self.path);
        }
    }
}
