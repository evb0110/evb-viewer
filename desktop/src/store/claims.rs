//! Which files of the user a process of this app can still change, said to every other one.
//!
//! An exit gives the store away although a call to a drive may still hang, and nobody can take that call back:
//! the drive can carry it out much later. The gate keeps such a thread out of our own files. This keeps every
//! other process away from the user's file until the call has ended. The next start opens the document from its
//! private copy, but it neither settles the interrupted Save nor writes to that file while the claim is held.
//!
//! All claims of one user are in one folder, whichever app and profile they are of, so nobody has to know whose
//! work was taken over from where. A claim is two files there: a list of the places, and a lock that the system
//! gives back when the last thread of the process is gone. The list is whole before the lock is taken, and the
//! lock is taken before anything of the user changes. Whoever wants a place makes the claim first and looks at
//! the others then. So of two at once at least one sees the other, and takes its own claim back.
//! Within one process `lease` does the same without files.
//!
//! Two things can go wrong, and they are not the same:
//! - The claims of others cannot be read. Then any file can be the one that another process still changes, so
//!   nothing is written but to a name that is new (`lease::new_name`). Nobody can have claimed that one.
//! - The own claim cannot be made. The Save goes on, because it can be the reader's only way out. Then nothing
//!   would tell the next start of it, so this process keeps the store until the Save has ended.
//!
//! What cannot be read is never removed, renamed or replaced here.
use super::{fsio, gate, place::Place, reach};
use std::{
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

/// Not a name that Electron takes for the folder of a profile, whose old ones it removes.
pub(crate) const FOLDER: &str = "native-save-claims";
const LOCK: &str = "lock";
const NAMES: &str = "json";
/// No process takes this long between the list and the lock of one claim.
const SETTLED: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone)]
struct Claims {
    dir: PathBuf,
    /// Leads the names of the claims of this process. `lease` knows more about those.
    own: String,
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

/// From here on this process makes claims and looks at those of the others, in the folder that the apps of
/// this user have in common. For the owner of a store, before it settles or writes anything.
pub(crate) fn begin(state: &Path) {
    let claims = Claims {
        dir: state.join(FOLDER),
        own: fsio::random_hex(8),
    };
    let dir = claims.dir.clone();
    reach::within(&claims.dir, reach::BRIEF, move || sweep(&dir));
    with(|current| *current = Some(claims));
}

/// Removes what processes that are gone left.
fn sweep(dir: &Path) {
    if !is_folder(dir).unwrap_or(false) {
        return;
    }
    for name in fsio::list(dir).unwrap_or_default() {
        let file = dir.join(&name);
        let (lock, places) = (file.with_extension(LOCK), file.with_extension(NAMES));
        let age = file.symlink_metadata().and_then(|meta| meta.modified());
        let is_old = age.is_ok_and(|age| age.elapsed().is_ok_and(|age| age > SETTLED));
        let is_readable = match read(&places) {
            Ok(_) => true,
            Err(error) => fsio::is_missing(&error),
        };
        if is_old && is_readable && !is_held(&lock) {
            let _ = fsio::remove(&file);
        }
    }
}

/// False where nothing is, or something else than a folder: no claim can be in there.
fn is_folder(dir: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(dir) {
        // Whoever put a link there may have moved the claims.
        Ok(meta) if meta.is_symlink() => Err(fsio::invalid("a link stands for the folder")),
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if fsio::is_missing(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

fn read(places: &Path) -> io::Result<Vec<Place>> {
    Ok(serde_json::from_slice(&fs::read(places)?)?)
}

/// Whether a process has the lock. One that cannot be asked counts as held.
fn is_held(lock: &Path) -> bool {
    let file = match OpenOptions::new().read(true).write(true).open(lock) {
        Err(error) if fsio::is_missing(&error) => return false,
        Err(_) => return true,
        Ok(file) => file,
    };
    // Shared, so that two that look at the same time do not take each other for the owner.
    match file.try_lock_shared() {
        Ok(()) => {
            // A fork in another thread can keep the file open until exec.
            let _ = file.unlock();
            false
        }
        Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => false,
        Err(_) => true,
    }
}

impl Claims {
    /// Whether another process can still change one of `places`. An error says that nobody can tell.
    fn has(&self, places: &[Place]) -> io::Result<bool> {
        if !is_folder(&self.dir)? {
            return Ok(false);
        }
        let mut unread = None;
        for name in fsio::list(&self.dir)? {
            let lock = self.dir.join(&name);
            let is_other = lock.extension().is_some_and(|it| it == LOCK);
            if !is_other || name.starts_with(&self.own) || !is_held(&lock) {
                continue;
            }
            match read(&lock.with_extension(NAMES)) {
                Ok(its) => {
                    if (its.iter()).any(|its| places.iter().any(|place| its.may_be(place))) {
                        return Ok(true);
                    }
                }
                // Its process can have ended just now.
                Err(_) if !is_held(&lock) => {}
                Err(error) => unread = Some(error),
            }
        }
        unread.map_or(Ok(false), Err)
    }

    /// Fails while another process can still change one of `places`, or while nobody can tell. The latter does
    /// not matter for names that are `new`.
    fn look(&self, places: &[Place], is_new: bool) -> io::Result<()> {
        let (claims, places) = (self.clone(), places.to_vec());
        // The folder of the user can be on a drive that does not answer too.
        let found = reach::within(&self.dir, reach::BRIEF, move || claims.has(&places));
        match found.unwrap_or_else(|| Err(io::ErrorKind::TimedOut.into())) {
            Ok(false) => Ok(()),
            Ok(true) => Err(still_waits()),
            Err(error) => {
                stderr_line!("evb-viewer-next: the claims of other Saves cannot be read: {error}");
                if is_new {
                    return Ok(());
                }
                let unknown = Unknown(self.dir.clone());
                Err(io::Error::new(io::ErrorKind::TimedOut, unknown))
            }
        }
    }
}

pub(super) fn still_waits() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "an earlier step on this file still waits for its drive",
    )
}

/// Why nothing is written: the claims in this folder cannot be read.
#[derive(Debug)]
struct Unknown(PathBuf);

impl fmt::Display for Unknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "another unfinished Save cannot be identified: {} cannot be read",
            self.0.display()
        )
    }
}

impl std::error::Error for Unknown {}

/// The folder that cannot be read, when that is what `error` says.
pub(crate) fn unknown(error: &io::Error) -> Option<&Path> {
    let unknown = error.get_ref()?.downcast_ref::<Unknown>()?;
    Some(&unknown.0)
}

/// `Claims::look`, without a claim of its own.
pub(super) fn look(places: &[Place], is_new: bool) -> io::Result<()> {
    with(|claims| claims.clone()).map_or(Ok(()), |claims| claims.look(places, is_new))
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

/// None in a session without a store of its own. Fails like `look`, and once the store is given away.
pub(super) fn take(places: &[Place], is_new: bool) -> io::Result<Option<Claim>> {
    let Some(claims) = with(|claims| claims.clone()) else {
        return Ok(None);
    };
    let claim = {
        // The exit counts the unprotected ones after this gate is closed and has drained.
        let _write = gate::write()?;
        let (dir, own, places) = (claims.dir.clone(), claims.own.clone(), places.to_vec());
        let made = reach::within(&claims.dir, reach::BRIEF, move || make(&dir, &own, &places));
        match made.unwrap_or_else(|| Err(io::ErrorKind::TimedOut.into())) {
            Ok(files) => Claim::Held(files),
            Err(error) => {
                stderr_line!("evb-viewer-next: a Save goes on without its claim: {error}");
                Claim::Unprotected(Unprotected::new())
            }
        }
    };
    claims.look(places, is_new)?;
    Ok(Some(claim))
}

/// Leaves nothing behind when it fails.
fn make(dir: &Path, own: &str, places: &[Place]) -> io::Result<Files> {
    fsio::ensure_dir(dir)?;
    let lock = dir.join(format!("{own}-{}.{LOCK}", fsio::random_hex(16)));
    // Another process reads it while this one lives, so it need not be on the disk for good.
    let file = fs::write(lock.with_extension(NAMES), serde_json::to_vec(places)?)
        .and_then(|()| OpenOptions::new().write(true).create_new(true).open(&lock))
        .inspect_err(|_| {
            let _ = fs::remove_file(lock.with_extension(NAMES));
        })?;
    let files = Files { lock, file };
    let mut tries = 0;
    // Another process that looks holds it for a moment. Without a lock everybody would take it for gone.
    while let Err(error) = files.file.try_lock() {
        tries += 1;
        if tries > 100 || !matches!(error, TryLockError::WouldBlock) {
            return Err(error.into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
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
    pub(crate) fn left(state: &Path, file: &Path) -> impl Drop + use<> {
        make(&state.join(FOLDER), "other", &[Place::of(file)]).unwrap()
    }
}
