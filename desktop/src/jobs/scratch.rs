//! Scratch a job owns (section 10.3). Each directory holds an owner file
//! that its process keeps locked while it lives. The operating system drops
//! the lock when that process ends however it ends, so the startup sweep
//! removes exactly the scratch whose owner is gone, whatever its age, and
//! never one a live process (this one or another instance) still holds.
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    process,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Every job scratch directory under the supervisor root starts with this.
pub const PREFIX: &str = "evb-job-";
/// The file whose lock proves the owner is alive.
pub const OWNER_FILE: &str = ".evb-owner";

/// Owner files of scratch kept because a worker's exit was not proven. They
/// stay locked until this process ends, so no sweep takes the directory
/// from under a worker that may still write there.
static RETAINED: Mutex<Vec<File>> = Mutex::new(Vec::new());

/// The scratch of versions before owner files, and where owner files do not work:
/// `evb-viewer-next-<pid>-<nanos>-<sequence>` in the temp folder.
pub const UNLOCKED_PREFIX: &str = "evb-viewer-next-";

/// Unlocks and closes an owner file. The explicit unlock matters on Unix: a
/// lock belongs to the open file, which a child forked meanwhile shares
/// until it execs, so closing alone could leave the lock held a moment.
pub fn release(owner: File) {
    let _ = owner.unlock();
}

/// Creates `dir` as a private directory if it is missing and refuses
/// anything else at that path, such as a symlink or a file.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir() {
        return Err(io::Error::other(format!(
            "not a private directory: {}",
            dir.display()
        )));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: geteuid takes no arguments.
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other(format!(
                "expected a directory owned by the current user: {}",
                dir.display()
            )));
        }
        if metadata.mode() & 0o777 != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Opens `dir`'s owner file and locks it. `None` when another owner holds it.
pub fn lock_owner(dir: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(OWNER_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// One job's private scratch. Dropping it removes the directory, so drop it
/// only once the worker that used it is proven gone, or call `retain`.
pub struct OwnedScratch {
    path: PathBuf,
    owner: Option<File>,
}

impl OwnedScratch {
    pub fn create(root: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        private_dir(root)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let name = format!(
            "{PREFIX}{}-{}-{nanos}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = root.join(name);
        #[cfg_attr(not(unix), expect(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path)?;
        // The sweep recognises scratch by OWNER_FILE. Publish that name
        // only once its lock is held, including on another instance's startup.
        let publish = || -> io::Result<File> {
            let pending = path.join(".evb-owner.tmp");
            let owner = File::create_new(&pending)?;
            owner.try_lock()?;
            fs::rename(pending, path.join(OWNER_FILE))?;
            Ok(owner)
        };
        match publish() {
            Ok(owner) => Ok(Self {
                path,
                owner: Some(owner),
            }),
            Err(error) => {
                let _ = fs::remove_dir_all(&path);
                Err(error)
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Keeps the directory, still locked, until this process ends. The next
    /// start's sweep removes it.
    pub fn retain(mut self) {
        if let Some(owner) = self.owner.take() {
            RETAINED
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(owner);
        }
    }
}

impl Drop for OwnedScratch {
    fn drop(&mut self) {
        // What another program holds now, the next sweep removes.
        if let Some(owner) = self.owner.take() {
            let _ = remove(&self.path, owner);
        }
    }
}

/// A regular file reached without links, including exact spelling on
/// case-insensitive filesystems. Shared by recovery and sibling pruning.
pub(super) fn result_path(root: &Path, relative: &Path) -> Option<PathBuf> {
    let mut path = root.to_owned();
    for part in relative.components() {
        let std::path::Component::Normal(name) = part else {
            return None;
        };
        let mut entries = fs::read_dir(&path).ok()?.flatten();
        if !entries.any(|entry| entry.file_name() == name) {
            return None;
        }
        path.push(name);
        if path.symlink_metadata().ok()?.is_symlink() {
            return None;
        }
    }
    path.is_file().then_some(path)
}

pub(super) fn keep_result(root: &Path, output: &Path) {
    let Ok(relative) = output.strip_prefix(root) else {
        return;
    };
    if result_path(root, relative).is_none() {
        return;
    }
    for child in output.ancestors().take_while(|p| *p != root) {
        let Some(parent) = child.parent() else { break };
        let Ok(entries) = fs::read_dir(parent) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path() != child
                && entry.file_name() != super::checkpoint::waiting::WAITING
                && entry.file_name() != super::checkpoint::RETIRED
            {
                #[cfg(all(test, unix))]
                let stop = entry.file_name() == "leaf-1-0.pdf"
                    && std::env::var_os("EVB_TEST_EXIT_ON_LEAF").is_some();
                let _ = remove_entry(entry);
                #[cfg(all(test, unix))]
                if stop {
                    std::process::exit(73);
                }
            }
        }
    }
}

/// Removes everything in `dir` except its owner file.
pub fn clear(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        remove_entry(entry?)?;
    }
    Ok(())
}

fn remove_entry(entry: fs::DirEntry) -> io::Result<()> {
    if entry.file_name() == OWNER_FILE {
        return Ok(());
    }
    if entry.file_type()?.is_dir() {
        fs::remove_dir_all(entry.path())
    } else {
        fs::remove_file(entry.path())
    }
}

/// Removes scratch its caller owns. The owner file goes last: while another
/// program, such as a virus scanner, holds a file, it marks the rest for the
/// next sweep. Windows cannot remove a directory with an open handle in it,
/// so the lock ends before that.
fn remove(dir: &Path, owner: File) -> io::Result<()> {
    let cleared = clear(dir);
    release(owner);
    cleared?;
    fs::remove_dir_all(dir)
}

/// Removes every job scratch under `root` whose owner has ended or let go of
/// it, and returns how many it removed. A directory without an owner file
/// goes only when the process in its name has ended: its owner can still be
/// creating it.
pub fn sweep(root: &Path) -> usize {
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let named = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(PREFIX));
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !named || !is_dir {
            continue;
        }
        let gone = if path.join(OWNER_FILE).is_file() {
            let Ok(Some(owner)) = lock_owner(&path) else {
                continue;
            };
            remove(&path, owner)
        } else if creator(&entry.file_name()).is_some_and(has_ended) {
            fs::remove_dir_all(&path)
        } else {
            continue;
        };
        if gone.is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The process in the name of job scratch.
fn creator(name: &OsStr) -> Option<u32> {
    let rest = name.to_str()?.strip_prefix(PREFIX)?;
    rest.split('-').next()?.parse().ok()
}

/// Removes the unlocked scratch in the temp folder `temp` whose process has ended. A process id
/// in use again keeps its folder for a later start.
pub fn sweep_unlocked(temp: &Path) -> usize {
    let Ok(entries) = fs::read_dir(temp) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(unlocked_owner) else {
            continue;
        };
        // Not a link, and on a shared temp folder not another user's.
        let ours = entry.path().symlink_metadata().is_ok_and(|metadata| {
            #[cfg(unix)]
            // SAFETY: geteuid takes no arguments.
            if std::os::unix::fs::MetadataExt::uid(&metadata) != unsafe { libc::geteuid() } {
                return false;
            }
            metadata.is_dir()
        });
        if ours && has_ended(pid) && fs::remove_dir_all(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The process in the name of an unlocked scratch folder. Other folders have the prefix too.
fn unlocked_owner(name: &str) -> Option<u32> {
    let parts: Vec<_> = name.strip_prefix(UNLOCKED_PREFIX)?.split('-').collect();
    let number = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if parts.len() != 3 || !parts.iter().all(number) {
        return None;
    }
    parts[0].parse().ok()
}

/// Whether no process has this id. Any doubt says no.
#[cfg(unix)]
fn has_ended(pid: u32) -> bool {
    libc::pid_t::try_from(pid).is_ok_and(|pid| {
        // SAFETY: signal 0 only asks whether the process is there.
        pid > 0
            && unsafe { libc::kill(pid, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    })
}

#[cfg(windows)]
fn has_ended(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER},
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: plain values in, a null handle on failure.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return pid != 0
            && io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
    }
    // SAFETY: a fresh handle that nothing else owns.
    unsafe { CloseHandle(handle) };
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("evb-scratch-test-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn startup_sweep_never_takes_scratch_being_created() {
        const ROUNDS: usize = 512;
        let root = root("race");
        fs::create_dir_all(&root).unwrap();
        let phase = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            let swept = s.spawn(|| {
                let mut removed = 0;
                for _ in 0..ROUNDS {
                    phase.wait();
                    removed += sweep(&root);
                    phase.wait();
                }
                removed
            });
            let mut writable = 0;
            for _ in 0..ROUNDS {
                phase.wait();
                let scratch = OwnedScratch::create(&root);
                phase.wait();
                if let Ok(live) = scratch
                    && live.path().join(OWNER_FILE).is_file()
                    && fs::write(live.path().join("page.bin"), b"x").is_ok()
                {
                    writable += 1;
                }
            }
            assert_eq!(swept.join().unwrap(), 0);
            assert_eq!(writable, ROUNDS);
        });
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn drop_removes_and_retain_keeps_the_directory_locked() {
        let root = root("drop");
        let dropped = OwnedScratch::create(&root).unwrap();
        let path = dropped.path().to_owned();
        fs::write(path.join("page.bin"), b"x").unwrap();
        drop(dropped);
        assert!(!path.exists());

        let kept = OwnedScratch::create(&root).unwrap();
        let path = kept.path().to_owned();
        kept.retain();
        assert!(path.is_dir());
        // This process still owns it, so a sweep leaves it.
        assert_eq!(sweep(&root), 0);
        assert!(path.is_dir());
        let _ = fs::remove_dir_all(&root);
    }

    /// Another program holds a file: nothing can be removed from its folder.
    #[cfg(unix)]
    #[test]
    fn scratch_that_could_not_be_removed_goes_with_a_later_sweep() {
        use std::os::unix::fs::PermissionsExt;

        let root = root("held");
        let scratch = OwnedScratch::create(&root).unwrap();
        let path = scratch.path().to_owned();
        let held = path.join("held");
        fs::create_dir(&held).unwrap();
        fs::write(held.join("export.pdf"), b"pages").unwrap();
        let hold = |mode| fs::set_permissions(&held, fs::Permissions::from_mode(mode)).unwrap();
        hold(0o500);
        if fs::write(held.join("probe"), b"").is_ok() {
            // The super user is not stopped by rights.
            fs::remove_dir_all(&root).unwrap();
            return;
        }
        let retained = OwnedScratch::create(&root).unwrap();
        let child_may_live = retained.path().to_owned();
        retained.retain();

        drop(scratch);
        let is_known = path.join(OWNER_FILE).is_file();
        let swept = sweep(&root);
        // Before any check: a failure must leave nothing that cannot be removed.
        hold(0o700);
        assert!(is_known);
        assert_eq!(swept, 0);
        assert_eq!(sweep(&root), 1);
        assert!(!path.exists() && child_may_live.is_dir());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn scratch_that_could_not_be_removed_goes_with_a_later_sweep() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = root("held");
        let scratch = OwnedScratch::create(&root).unwrap();
        let path = scratch.path().to_owned();
        let export = path.join("export.pdf");
        fs::write(&export, b"pages").unwrap();
        // As a virus scanner that shares only reading.
        let holder = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&export)
            .unwrap();
        let retained = OwnedScratch::create(&root).unwrap();
        let child_may_live = retained.path().to_owned();
        retained.retain();

        drop(scratch);
        assert!(export.exists() && path.join(OWNER_FILE).is_file());
        assert_eq!(sweep(&root), 0);
        drop(holder);
        assert_eq!(sweep(&root), 1);
        assert!(!path.exists() && child_may_live.is_dir());
    }

    /// A positive `i32` multiple of 4 well above Linux (`pid_max <= 4_194_304`),
    /// macOS (`PID_MAX = 99_999`), and Windows PID limits, so no concurrent test
    /// process can reuse it while `has_ended` queries the OS.
    const UNUSED_PID: u32 = 100_000_000;

    #[test]
    fn scratch_without_an_owner_file_goes_when_its_process_has_ended() {
        let root = root("ownerless");
        let folder = |pid: u32| {
            let path = root.join(format!("{PREFIX}{pid}-0-1766650000000000000"));
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("export.pdf"), b"pages").unwrap();
            path
        };
        let (left, being_made) = (folder(UNUSED_PID), folder(process::id()));
        assert_eq!(sweep(&root), 1);
        assert!(!left.exists() && being_made.is_dir());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unlocked_scratch_goes_only_when_its_process_has_ended() {
        let temp = root("unlocked");
        let ended = UNUSED_PID;
        let folder = |name: String| {
            let path = temp.join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("page.png"), b"page").unwrap();
            path
        };
        let dead = folder(format!("evb-viewer-next-{ended}-1766650000000000000-3"));
        let kept = [
            folder(format!(
                "evb-viewer-next-{}-1766650000000000000-3",
                process::id()
            )),
            folder(format!("evb-viewer-next-djvu-{ended}")),
            folder(format!("evb-viewer-next-{ended}-notes-3")),
            folder(format!("evb-viewer-next-jobs-{ended}")),
            folder(format!("evb-viewer-{ended}-1766650000000000000-3")),
        ];
        assert_eq!(sweep_unlocked(&temp), 1);
        assert!(!dead.exists());
        assert!(kept.iter().all(|path| path.join("page.png").exists()));
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn sweep_removes_only_scratch_whose_owner_ended() {
        let root = root("sweep");
        let live = OwnedScratch::create(&root).unwrap();
        // An owner that ended: its file exists and nobody locks it.
        let dead = root.join(format!("{PREFIX}1-0-0"));
        fs::create_dir(&dead).unwrap();
        fs::write(dead.join(OWNER_FILE), b"").unwrap();
        fs::write(dead.join("partial.pdf"), b"x").unwrap();
        // Still being created by a live process, or not job scratch.
        let unowned = root.join(format!("{PREFIX}{}-0-0", process::id()));
        fs::create_dir(&unowned).unwrap();
        let foreign = root.join("user-notes");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join(OWNER_FILE), b"").unwrap();

        assert_eq!(sweep(&root), 1);
        assert!(!dead.exists());
        assert!(live.path().is_dir() && unowned.is_dir() && foreign.is_dir());
        drop(live);
        let _ = fs::remove_dir_all(&root);
    }
}
