//! Scratch a job owns (section 10.3). Each directory holds an owner file
//! that its process keeps locked while it lives. The operating system drops
//! the lock when that process ends however it ends, so the startup sweep
//! removes exactly the scratch whose owner is gone, whatever its age, and
//! never one a live process (this one or another instance) still holds.
use std::{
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
        // Windows cannot remove a directory while a handle in it is open.
        if let Some(owner) = self.owner.take() {
            release(owner);
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Removes every job scratch under `root` whose owner has ended, and
/// returns how many it removed. A directory without an owner file is left
/// alone: it is not job scratch, or its owner is still creating it.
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
        if !named || !is_dir || !path.join(OWNER_FILE).is_file() {
            continue;
        }
        let Ok(Some(owner)) = lock_owner(&path) else {
            continue;
        };
        release(owner);
        if fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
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

    #[test]
    fn unlocked_scratch_goes_only_when_its_process_has_ended() {
        let temp = root("unlocked");
        let mut child = process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(process::Stdio::null())
            .spawn()
            .unwrap();
        let ended = child.id();
        child.wait().unwrap();
        drop(child);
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
        // Not job scratch: no owner file, or another name.
        let unowned = root.join(format!("{PREFIX}2-0-0"));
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
