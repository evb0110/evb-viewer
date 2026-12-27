//! One writer for each file of the user, among all processes of this app.
//!
//! A Save checks the file once more right before it replaces it. The system can carry that last step out much later,
//! also after an exit gave the store away, and then it would hide what another process saved meanwhile. So every
//! process holds a lock for the name while it can still change the file.
//!
//! The locks are files that stay for good, in the state folder that the apps of this user have in common: one for
//! each of the 4096 slots of `place`, made when it is first needed, and one common to all. Whoever knows the names of its files holds the common
//! one shared and those of the names exclusively. Whoever does not know them, or cannot use those locks, holds the
//! common one exclusively. So two writers of one name always meet in a lock. The folder does not count: one share
//! can be mounted twice. Two files of one name in two folders wait for each other then, which harms nobody.
//!
//! The system gives a lock back when its last handle is closed or the process is gone, so nothing here is ever
//! removed, and no age says that a lock is free. Without the common lock no name that others can know is written.
//!
//! It holds for this user on this computer with one state folder. It does not reach the versions up to 0.2.0, which
//! do not ask, other computers, or a request that a server carries out after the process is gone. And the state
//! folder must be local: a program that synchronises it can put another file in the place of a lock.
use super::{fsio, gate, place::Slots, reach};
use std::{
    collections::HashMap,
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

pub(crate) const COMMON: &str = "native-save.lock";
/// Not a name that Electron takes for the folder of a profile, whose old ones it removes.
pub(crate) const FOLDER: &str = "native-save-names";
/// How long all locks of one Save together are tried for while no other writer shows progress.
#[cfg(not(test))]
pub(super) const PATIENCE: Duration = reach::BRIEF;
#[cfg(test)]
pub(super) const PATIENCE: Duration = Duration::from_millis(500);

/// How often at most a writer that gets on shows it (`Held::beat`).
pub(super) const BEAT: Duration = Duration::from_millis(250);

#[cfg(not(test))]
static STATE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(not(test))]
fn with<T>(work: impl FnOnce(&mut Option<PathBuf>) -> T) -> T {
    work(
        &mut STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

// Many tests stand for as many apps, each on its own thread.
#[cfg(test)]
thread_local! {
    static STATE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn with<T>(work: impl FnOnce(&mut Option<PathBuf>) -> T) -> T {
    STATE.with_borrow_mut(work)
}

/// From here on this process takes the locks in `state`. For every session that can write a file of the user,
/// before it settles or writes anything.
pub(crate) fn begin(state: &Path) {
    with(|current| *current = Some(state.to_owned()));
}

pub(super) fn state() -> Option<PathBuf> {
    with(|state| state.clone())
}

/// The locks of one writer, until this is dropped or the process is gone. None before `begin`.
#[derive(Default)]
pub(super) struct Held {
    /// Taken by this writer alone.
    own: Vec<File>,
    /// The common one, while writers of other names hold it too.
    shared: Option<File>,
}

impl Drop for Held {
    fn drop(&mut self) {
        // A fork in another thread can keep a file open until its exec, so closing it is not enough.
        for file in self.own.iter().chain(&self.shared) {
            let _ = file.unlock();
        }
    }
}

impl Held {
    /// Shows the other processes that this writer gets on: a large file can take longer than they wait. The time
    /// of a lock says nothing else, and never that it is free. Nor is it changed on the shared one: another of its
    /// holders can hang.
    pub(super) fn beat(&self) {
        for file in &self.own {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

enum Try {
    Held(Held),
    /// The lock that another writer has, by its place here, and its time.
    Busy(usize, Option<SystemTime>),
    /// The locks of the names cannot be used. The common one may still work.
    NoTable,
}

/// The locks of `slots`, or of every name without them. None when those of the names cannot be used. Fails while
/// another process holds one of them for `limit` and shows no progress, when the common one cannot be used, and
/// once the store is given away.
pub(super) fn take(slots: Option<&Slots>, limit: Duration) -> io::Result<Option<Held>> {
    let Some(state) = state() else {
        return Ok(Some(Held::default()));
    };
    drop(gate::write()?);
    let found: io::Result<Try> = loop {
        let (dir, slots) = (state.clone(), slots.cloned());
        // The folder of the user can be on a drive that does not answer too. A late lock is given back at once.
        let found = reach::within(&state, limit + reach::BRIEF, move || {
            let since = Instant::now();
            let (mut seen, mut gets_on) = (HashMap::new(), false);
            loop {
                // Nothing is held between two tries, so two exports cannot wait for each other.
                let found = attempt(&dir, slots.as_ref())?;
                if let Try::Busy(lock, time) = found {
                    gets_on |= seen.insert(lock, time).is_some_and(|last| last != time);
                    if since.elapsed() < limit {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                }
                return Ok((found, gets_on));
            }
        });
        match found.unwrap_or_else(|| Err(io::ErrorKind::TimedOut.into())) {
            Ok((Try::Busy(..), true)) => {
                reach::still_wanted()?;
                // Who waits for this one here sees that it does not hang.
                super::lease::beat();
            }
            found => break found.map(|(found, _)| found),
        }
    };
    match found {
        Ok(Try::Held(held)) => Ok(Some(held)),
        Ok(Try::NoTable) => Ok(None),
        Ok(Try::Busy(..)) => Err(still_waits()),
        Err(error) => {
            stderr_line!("evb-viewer-next: the lock of all Saves cannot be used: {error}");
            Err(io::Error::new(io::ErrorKind::TimedOut, Unknown(state)))
        }
    }
}

fn busy(lock: usize, file: &File) -> Try {
    let time = file.metadata().and_then(|found| found.modified());
    Try::Busy(lock, time.ok())
}

fn attempt(state: &Path, slots: Option<&Slots>) -> io::Result<Try> {
    let common = open(&state.join(COMMON))?;
    let locked = match slots {
        Some(_) => common.try_lock_shared(),
        None => common.try_lock(),
    };
    match locked {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(busy(usize::MAX, &common)),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let mut held = Held::default();
    match slots {
        Some(_) => held.shared = Some(common),
        None => held.own.push(common),
    }
    for slot in slots.into_iter().flatten() {
        let Ok(file) = open(&state.join(FOLDER).join(format!("{slot:03x}"))) else {
            return Ok(Try::NoTable);
        };
        match file.try_lock() {
            Ok(()) => held.own.push(file),
            Err(TryLockError::WouldBlock) => return Ok(busy(usize::from(*slot), &file)),
            Err(TryLockError::Error(_)) => return Ok(Try::NoTable),
        }
    }
    Ok(Try::Held(held))
}

/// Opens or makes a lock. What else stands there stays as it is. Children of this process do not get the handle:
/// the standard library opens files so on every system.
fn open(lock: &Path) -> io::Result<File> {
    let folder = lock.parent().unwrap_or(lock);
    if fs::symlink_metadata(folder).is_err_and(|error| fsio::is_missing(&error)) {
        fsio::private_dir(folder)?;
    }
    for (place, is_right) in [
        (folder, fs::Metadata::is_dir as fn(&fs::Metadata) -> bool),
        (lock, fs::Metadata::is_file),
    ] {
        match fs::symlink_metadata(place) {
            Ok(meta) if is_right(&meta) => {}
            Err(error) if place == lock && fsio::is_missing(&error) => {}
            Ok(_) => return Err(fsio::invalid("something else stands for a lock")),
            Err(error) => return Err(error),
        }
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    fsio::private_file(&mut options).open(lock)
}

pub(super) fn still_waits() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "an earlier step on this file still waits for its drive",
    )
}

/// Why nothing is written: the lock in this folder cannot be used.
#[derive(Debug)]
struct Unknown(PathBuf);

impl fmt::Display for Unknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "nobody can tell whether another Save still changes this file: the lock in {} cannot be used",
            self.0.display()
        )
    }
}

impl std::error::Error for Unknown {}

/// The folder whose lock cannot be used, when that is what `error` says.
pub(crate) fn unknown(error: &io::Error) -> Option<&Path> {
    let unknown = error.get_ref()?.downcast_ref::<Unknown>()?;
    Some(&unknown.0)
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// As another process holds `file`, until this is dropped.
    pub(crate) fn left(state: &Path, file: &Path) -> impl Drop + use<> {
        let slots = super::super::place::slots(&[file]);
        match attempt(state, slots.as_ref()) {
            Ok(Try::Held(held)) => held,
            _ => panic!("the name is not free"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An engine, the updater or the app that starts again must not keep a lock of this process.
    #[cfg(unix)]
    #[test]
    fn a_child_does_not_get_the_lock() {
        const CHILD: &str = "EVB_LOCK_INHERITANCE_MARKER";
        // Other tests can fork while the descriptor is open and keep it until exec.
        let Some(marker) = std::env::var_os(CHILD) else {
            let dir = tempfile::tempdir().unwrap();
            let marker = dir.path().join("passed");
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "store::name_locks::tests::a_child_does_not_get_the_lock",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(CHILD, &marker)
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(fs::read(marker).unwrap(), b"passed");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join(COMMON);
        let file = open(&lock).unwrap();
        file.try_lock().unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        // Closed without the unlock that `Held` does.
        drop(file);
        let taken = open(&lock).map(|file| file.try_lock());
        let alive = child.try_wait();
        let killed = child.kill();
        child.wait().unwrap();
        assert!(alive.unwrap().is_none());
        killed.unwrap();
        taken.unwrap().unwrap();
        fs::write(marker, b"passed").unwrap();
    }

    /// Another process that writes a large file is waited for as long as it shows that it gets on.
    #[test]
    fn a_writer_elsewhere_that_gets_on_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        begin(dir.path());
        let slots = super::super::place::slots(&[Path::new("Report 2026.pdf")]);
        let Ok(Try::Held(left)) = attempt(dir.path(), slots.as_ref()) else {
            panic!("the name is not free");
        };
        let writer = std::thread::spawn(move || {
            for _ in 0..40 {
                left.beat();
                // chance-ok: the writer takes four times as long as the other one waits without progress
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let taken = take(slots.as_ref(), PATIENCE).unwrap();
        assert!(taken.is_some());
        writer.join().unwrap();
    }

    /// Many writers share the common lock. One that gets on says nothing of another one that hangs.
    #[test]
    fn one_that_wants_every_name_is_refused_beside_a_writer_that_hangs() {
        let dir = tempfile::tempdir().unwrap();
        begin(dir.path());
        let slots = |name: &str| super::super::place::slots(&[Path::new(name)]);
        let _hangs = testing::left(dir.path(), Path::new("Hangs.pdf"));
        let Ok(Try::Held(healthy)) = attempt(dir.path(), slots("Healthy.pdf").as_ref()) else {
            panic!("the name is not free");
        };
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let writer = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(20);
            while stopped.recv_timeout(Duration::from_millis(50)).is_err() {
                healthy.beat();
                if Instant::now() > until {
                    return false;
                }
            }
            true
        });
        let refused = take(None, PATIENCE).err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::TimedOut);
        let _ = stop.send(());
        assert!(writer.join().unwrap(), "it waited for the healthy one");
    }

    /// A step that hangs has its own slots only, and nobody gets from them to the lock of all names.
    #[test]
    fn a_slot_that_is_taken_is_a_refusal_and_not_a_broken_table() {
        let dir = tempfile::tempdir().unwrap();
        begin(dir.path());
        let _left = testing::left(dir.path(), Path::new("Report 2026.pdf"));
        let taken = super::super::place::slots(&[Path::new("REPORT 2026.pdf")]).unwrap();
        let both = taken.iter().copied().chain([0, 4095]).collect();
        for slots in [&taken, &both] {
            let refused = take(Some(slots), Duration::ZERO).err().unwrap();
            assert_eq!(refused.kind(), io::ErrorKind::TimedOut);
            assert!(unknown(&refused).is_none());
        }
        // What the refused one had is free again, and only what was asked for was made.
        assert!(matches!(
            take(Some(&[0, 4095].into()), Duration::ZERO),
            Ok(Some(_))
        ));
        let made = fs::read_dir(dir.path().join(FOLDER)).unwrap().count();
        assert_eq!(made, 3);
    }

    #[cfg(unix)]
    #[test]
    fn what_else_stands_for_a_lock_stays() {
        let dir = tempfile::tempdir().unwrap();
        let theirs = dir.path().join("theirs");
        fs::write(&theirs, b"theirs").unwrap();
        std::os::unix::fs::symlink(&theirs, dir.path().join(COMMON)).unwrap();
        assert!(attempt(dir.path(), None).is_err());
        fs::remove_file(dir.path().join(COMMON)).unwrap();
        // A plain file for the folder of the names.
        fs::write(dir.path().join(FOLDER), b"theirs").unwrap();
        let slots = Slots::from([1]);
        assert!(matches!(
            attempt(dir.path(), Some(&slots)),
            Ok(Try::NoTable)
        ));
        assert!(matches!(attempt(dir.path(), None), Ok(Try::Held(_))));
        for stays in [theirs, dir.path().join(FOLDER)] {
            assert_eq!(fs::read(stays).unwrap(), b"theirs");
        }
    }
}
