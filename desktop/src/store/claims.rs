//! Which files of the user this process can still change, said to the next start.
//!
//! An exit gives the store away although a call to a drive may still hang, and nobody can take that call back:
//! the drive can carry it out much later. The gate keeps such a thread out of our own files. This keeps the
//! next owner away from the user's file until the call has ended. The next start opens the document from its
//! private copy, but it neither settles the interrupted Save nor writes to that file while the claim is held.
//!
//! A claim is two files beside the store: a list of the places, and a lock that the system gives back when
//! the last thread of the process is gone. The list is whole before the lock is taken, and the lock is
//! taken before anything of the user changes. Only the owner of the store makes claims (`gate`), so whoever
//! starts sees all of those before it. Whoever takes the work of another profile over reads its claims too
//! (`join`). Within one process `lease` does the same without files.
//!
//! Where no claim can be made the Save goes on, because it can be the reader's only way out. Then nothing would
//! tell the next start of it, so this process keeps the store until the Save has ended.
use super::{fsio, gate, place::Place};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

pub(crate) const FOLDER: &str = "native-save-claims";
const LOCK: &str = "lock";
const NAMES: &str = "json";

struct Earlier {
    lock: PathBuf,
    /// None where the list cannot be read: it could name any file.
    places: Option<Vec<Place>>,
}

struct Claims {
    dir: PathBuf,
    /// The folders, `dir` or those of joined profiles, whose claims are not known yet. While `dir` is one,
    /// the next start may not be able to read any claim of this one either.
    unread: Vec<PathBuf>,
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
/// the store, before it settles or writes anything. A folder that cannot be read stops no start: it is tried
/// again at each Save.
pub(crate) fn begin(namespace: &Path) {
    let dir = namespace.join(FOLDER);
    let mut claims = Claims {
        unread: vec![dir.clone()],
        dir,
        earlier: Vec::new(),
    };
    claims.read();
    with(|current| *current = Some(claims));
}

/// Adds the claims of the processes that used `profile`, whose work this one takes over. Only reads there.
/// False where they cannot be read: then nothing of that profile may be settled yet.
#[must_use]
pub(crate) fn join(profile: &Path) -> bool {
    let dir = profile.join(FOLDER);
    with(|claims| {
        claims.as_mut().is_none_or(|claims| {
            claims.unread.push(dir.clone());
            claims.read();
            !claims.unread.contains(&dir)
        })
    })
}

/// A joined profile has another name now.
pub(crate) fn follow(from: &Path, to: &Path) {
    with(|claims| {
        let Some(claims) = claims else {
            return;
        };
        let locks = claims.earlier.iter_mut().map(|claim| &mut claim.lock);
        for path in locks.chain(&mut claims.unread) {
            if let Ok(rest) = path.strip_prefix(from) {
                *path = to.join(rest);
            }
        }
    });
}

impl Claims {
    fn read(&mut self) {
        let (own, earlier) = (&self.dir, &mut self.earlier);
        self.unread.retain(|dir| match earlier_in(dir) {
            Ok(found) => {
                if dir == own {
                    sweep(dir, &found);
                }
                earlier.extend(found);
                false
            }
            Err(error) => {
                stderr_line!(
                    "evb-viewer-next: the claims of earlier Saves cannot be read: {error}"
                );
                true
            }
        });
    }
}

fn earlier_in(dir: &Path) -> io::Result<Vec<Earlier>> {
    fsio::assert_no_symlink(dir)?;
    let locks = fsio::list(dir)?.into_iter().filter(|name| is(name, LOCK));
    let held = locks
        .map(|name| dir.join(name))
        .filter(|lock| is_held(lock));
    Ok(held
        .map(|lock| {
            let places = fs::read(lock.with_extension(NAMES)).ok();
            let places = places.and_then(|places| serde_json::from_slice(&places).ok());
            Earlier { lock, places }
        })
        .collect())
}

/// Removes what processes that are gone left in our own folder.
fn sweep(dir: &Path, held: &[Earlier]) {
    let held: BTreeSet<_> = held
        .iter()
        .flat_map(|claim| [claim.lock.clone(), claim.lock.with_extension(NAMES)])
        .collect();
    for name in fsio::list(dir).unwrap_or_default() {
        let file = dir.join(name);
        if !held.contains(&file) {
            let _ = fsio::remove(&file);
        }
    }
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

/// Whether a process before this one can still change one of `places`.
pub(super) fn is_left(places: &[Place]) -> bool {
    with(|claims| {
        let Some(claims) = claims else {
            return false;
        };
        claims.read();
        claims.earlier.retain(|claim| is_held(&claim.lock));
        claims.earlier.iter().any(|claim| {
            (claim.places.as_ref()).is_none_or(|its| {
                its.iter()
                    .any(|its| places.iter().any(|place| its.may_be(place)))
            })
        })
    })
}

/// How many Saves are under way that the next start would not know of.
static UNPROTECTED: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn has_unprotected() -> bool {
    UNPROTECTED.load(Ordering::SeqCst) > 0
}

/// Held until this is dropped or the process is gone.
pub(super) enum Claim {
    Held(#[allow(dead_code, reason = "held, never read")] Files),
    Unprotected(#[allow(dead_code, reason = "held, never read")] Unprotected),
}

pub(super) struct Unprotected;

impl Unprotected {
    fn new() -> Self {
        UNPROTECTED.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Unprotected {
    fn drop(&mut self) {
        UNPROTECTED.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) struct Files {
    lock: PathBuf,
    file: File,
}

/// None in a session without a store of its own. Fails only once the store is given away.
pub(super) fn take(places: &[Place]) -> io::Result<Option<Claim>> {
    let own = with(|claims| {
        let claims = claims.as_mut()?;
        claims.read();
        Some((claims.dir.clone(), claims.unread.contains(&claims.dir)))
    });
    let Some((dir, is_unread)) = own else {
        return Ok(None);
    };
    // The exit counts the unprotected ones after this gate is closed and has drained.
    let _write = gate::write()?;
    let made = if is_unread {
        Err(fsio::invalid("its folder cannot be read"))
    } else {
        make(&dir, places)
    };
    Ok(Some(match made {
        Ok(files) => Claim::Held(files),
        Err(error) => {
            stderr_line!("evb-viewer-next: a Save goes on without its claim: {error}");
            Claim::Unprotected(Unprotected::new())
        }
    }))
}

/// Leaves nothing behind when it fails.
fn make(dir: &Path, places: &[Place]) -> io::Result<Files> {
    fsio::ensure_dir(dir)?;
    let lock = dir.join(format!("{}.{LOCK}", fsio::random_hex(16)));
    // Another process reads it while this one lives, so it need not be on the disk for good.
    let file = fs::write(lock.with_extension(NAMES), serde_json::to_vec(places)?)
        .and_then(|()| OpenOptions::new().write(true).create_new(true).open(&lock))
        .inspect_err(|_| {
            let _ = fs::remove_file(lock.with_extension(NAMES));
        })?;
    let files = Files { lock, file };
    // Without a lock the next start would take it for one that is gone.
    files.file.try_lock()?;
    Ok(files)
}

impl Drop for Files {
    /// The names are random, so nobody else has files of them, also after the store has another owner.
    fn drop(&mut self) {
        let _ = self.file.unlock();
        let _ = fs::remove_file(&self.lock);
        let _ = fs::remove_file(self.lock.with_extension(NAMES));
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// As another process leaves it, which can still change `file`. Until it is dropped.
    pub(crate) fn left(profile: &Path, file: &Path) -> impl Drop + use<> {
        make(&profile.join(FOLDER), &[Place::of(file)]).unwrap()
    }
}
