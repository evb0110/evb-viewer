//! Which files of the user this process can still change, said to the next start.
//!
//! An exit gives the store away although a call to a drive may still hang, and nobody can take that call back:
//! the drive can carry it out much later. The gate keeps such a thread out of our own files. This keeps the
//! next owner away from the user's file until the call has ended. The next start opens the document from its
//! private copy, but it neither settles the interrupted Save nor writes to that file while the claim is held.
//!
//! A claim is two files beside the store: a list of the names, and a lock that the system gives back when
//! the last thread of the process is gone. The list is whole before the lock is taken, and the lock is
//! taken before anything of the user changes. Only the owner of the store makes claims (`gate`), so whoever
//! starts sees all of those before it. Within one process `lease` does the same without files.
use super::{fsio, gate};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

pub(crate) const FOLDER: &str = "native-save-claims";
const LOCK: &str = "lock";
const NAMES: &str = "json";

struct Earlier {
    lock: PathBuf,
    /// None where the list cannot be read: it could name any file.
    names: Option<BTreeSet<String>>,
}

struct Claims {
    dir: PathBuf,
    /// Those of processes that have given the store away and are not gone yet.
    earlier: Vec<Earlier>,
}

#[cfg(not(test))]
static CLAIMS: std::sync::Mutex<Option<Claims>> = std::sync::Mutex::new(None);

#[cfg(not(test))]
fn with<T>(work: impl FnOnce(&mut Option<Claims>) -> T) -> T {
    work(
        &mut CLAIMS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

// Many tests stand for as many apps, each on its own thread.
#[cfg(test)]
thread_local! {
    static CLAIMS: std::cell::RefCell<Option<Claims>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn with<T>(work: impl FnOnce(&mut Option<Claims>) -> T) -> T {
    CLAIMS.with_borrow_mut(work)
}

/// Reads the claims beside the store in `namespace` and makes those of this process there. For the owner of
/// the store, before it settles or writes anything. A folder that cannot be read stops no start: there are no
/// claims then.
pub(crate) fn begin(namespace: &Path) {
    let read = read(namespace.join(FOLDER));
    let read = read.inspect_err(|error| {
        stderr_line!("evb-viewer-next: the claims of earlier Saves cannot be read: {error}");
    });
    with(|claims| *claims = read.ok());
}

fn read(dir: PathBuf) -> io::Result<Claims> {
    fsio::assert_no_symlink(&dir)?;
    let mut earlier = Vec::new();
    let mut held = BTreeSet::new();
    let files = fsio::list(&dir)?;
    for name in files.iter().filter(|name| is(name, LOCK)) {
        let lock = dir.join(name);
        if is_held(&lock) {
            let names = fs::read(lock.with_extension(NAMES)).ok();
            let names = names.and_then(|names| serde_json::from_slice(&names).ok());
            held.insert(lock.with_extension(NAMES));
            earlier.push(Earlier { lock, names });
        } else {
            let _ = fsio::remove(&lock);
        }
    }
    for name in files.iter().filter(|name| !is(name, LOCK)) {
        let list = dir.join(name);
        if !held.contains(&list) {
            let _ = fsio::remove(&list);
        }
    }
    Ok(Claims { dir, earlier })
}

fn is(name: &str, extension: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|it| it == extension)
}

/// Whether another process has the lock. One that cannot be asked counts as held.
fn is_held(lock: &Path) -> bool {
    let file = match OpenOptions::new().read(true).write(true).open(lock) {
        Err(error) if fsio::is_missing(&error) => return false,
        Err(_) => return true,
        Ok(file) => file,
    };
    match file.try_lock() {
        Ok(()) => {
            // A fork in another thread can keep the file open until exec.
            let _ = file.unlock();
            false
        }
        Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => false,
        Err(_) => true,
    }
}

/// Whether a process before this one can still change a file of one of `names`.
pub(super) fn is_left(names: &BTreeSet<String>) -> bool {
    with(|claims| {
        let Some(claims) = claims else {
            return false;
        };
        claims.earlier.retain(|claim| is_held(&claim.lock));
        claims
            .earlier
            .iter()
            .any(|claim| (claim.names.as_ref()).is_none_or(|its| !its.is_disjoint(names)))
    })
}

/// Held until this is dropped or the process is gone.
pub(super) struct Claim {
    lock: PathBuf,
    file: File,
}

/// None in a session without a store of its own, and where the claim cannot be written: it guards against a
/// call that hangs beyond the exit, which is rare, and a Save to another disk can be the reader's only way out.
/// Fails only once the store is given away.
pub(super) fn take(names: &BTreeSet<String>) -> io::Result<Option<Claim>> {
    let Some(dir) = with(|claims| claims.as_ref().map(|claims| claims.dir.clone())) else {
        return Ok(None);
    };
    let _write = gate::write()?;
    let claim = make(&dir, names).inspect_err(|error| {
        stderr_line!("evb-viewer-next: a Save goes on without its claim: {error}");
    });
    Ok(claim.ok())
}

/// Leaves nothing behind when it fails.
fn make(dir: &Path, names: &BTreeSet<String>) -> io::Result<Claim> {
    fsio::ensure_dir(dir)?;
    let lock = dir.join(format!("{}.{LOCK}", fsio::random_hex(16)));
    // Another process reads it while this one lives, so it need not be on the disk for good.
    let file = fs::write(lock.with_extension(NAMES), serde_json::to_vec(names)?)
        .and_then(|()| OpenOptions::new().write(true).create_new(true).open(&lock))
        .inspect_err(|_| {
            let _ = fs::remove_file(lock.with_extension(NAMES));
        })?;
    let claim = Claim { lock, file };
    match claim.file.try_lock() {
        Ok(()) => Ok(claim),
        Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => Ok(claim),
        Err(error) => Err(error.into()),
    }
}

impl Drop for Claim {
    /// The names are random, so nobody else has files of them, also after the store has another owner.
    fn drop(&mut self) {
        let _ = self.file.unlock();
        let _ = fs::remove_file(&self.lock);
        let _ = fs::remove_file(self.lock.with_extension(NAMES));
    }
}
