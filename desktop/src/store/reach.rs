//! Whether the drives of the user's files answer.
//!
//! The start reads the files that stored work belongs to before there is a window. A network drive that
//! never answers would hold every start for good, because such a read has no time limit of its own. So
//! the start asks here first, before it reads any of these files, and leaves out what does not answer.
//!
//! Each file is asked on a thread of its own, which may stay behind when its drive never answers. It
//! only looks at the file and opens it for reading, which follows links and folders there and not
//! before. When it answers late, nobody listens any more. A file that is still in the cloud is not
//! fetched for this question.
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
    time::Duration,
};

/// Ends when no file at all has made progress for this long, so many slow drives have time and many
/// dead ones cost this once. What is read later, and the engine, are not timed here.
const SILENCE: Duration = Duration::from_secs(10);

/// What did not answer in this process. It is not waited for again, and it stays left out when it
/// answers late: the start has gone on without it.
static SILENT: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Those of `files` whose drive does not answer. A missing file and one that may not be read answer.
pub(crate) fn silent(files: impl IntoIterator<Item = PathBuf>) -> BTreeSet<PathBuf> {
    let known = |file: &PathBuf| lock().contains(file);
    let (mut silent, ask): (BTreeSet<_>, BTreeSet<_>) = files.into_iter().partition(known);
    if ask.is_empty() {
        return silent;
    }
    let found = asked(ask, limit(), look);
    for file in &found {
        stderr_line!(
            "evb-viewer-next: this start goes on without {}, whose drive does not answer",
            file.display()
        );
    }
    lock().extend(found.iter().cloned());
    silent.extend(found);
    silent
}

pub(crate) fn is_silent(file: &Path) -> bool {
    !silent([file.to_owned()]).is_empty()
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

fn lock() -> std::sync::MutexGuard<'static, BTreeSet<PathBuf>> {
    SILENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `look` calls its second argument after each step, which is progress of the whole.
fn asked(
    files: BTreeSet<PathBuf>,
    silence: Duration,
    look: impl Fn(&Path, &dyn Fn()) + Send + Sync + 'static,
) -> BTreeSet<PathBuf> {
    let look = Arc::new(look);
    let (tx, rx) = mpsc::channel();
    let mut threads = Vec::new();
    for file in &files {
        let (tx, look, file) = (tx.clone(), look.clone(), file.clone());
        // Without a thread there is no answer, and the file is left out.
        let thread = thread::Builder::new()
            .name("reach".into())
            .stack_size(256 << 10)
            .spawn(move || {
                look(&file, &|| {
                    let _ = tx.send(None);
                });
                let _ = tx.send(Some(file));
            });
        threads.extend(thread);
    }
    drop(tx);
    let mut left = files;
    while !left.is_empty() {
        match rx.recv_timeout(silence) {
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
fn let_go(thread: &thread::JoinHandle<()>) {
    use std::os::windows::io::AsRawHandle as _;
    // SAFETY: the handle belongs to `thread`, which is borrowed here. Without a request that waits
    // the call only fails.
    unsafe { windows_sys::Win32::System::IO::CancelSynchronousIo(thread.as_raw_handle()) };
}

/// Elsewhere such a request ends with the process.
#[cfg(not(windows))]
fn let_go(_: &thread::JoinHandle<()>) {}

/// A network drive can answer the first question from memory, but it is asked again at an open.
fn look(file: &Path, progress: &dyn Fn()) {
    #[cfg(test)]
    drills::wait(file);
    #[cfg(target_os = "macos")]
    leave_in_the_cloud();
    let is_file = std::fs::metadata(file).is_ok_and(|meta| meta.is_file());
    progress();
    // The open of a pipe or a device could wait for something else than a drive.
    if is_file {
        let mut open = std::fs::File::options();
        open.read(true);
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::custom_flags(
            &mut open,
            windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_NO_RECALL,
        );
        drop(open.open(file));
    }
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

#[cfg(not(test))]
fn limit() -> Duration {
    SILENCE
}

#[cfg(test)]
fn limit() -> Duration {
    // A test of a silent drive does not wait as long. All others keep the real limit, because a busy
    // computer is no silent drive.
    drills::limit().unwrap_or(SILENCE)
}

/// Drives that do not answer, for tests.
#[cfg(test)]
pub(crate) mod drills {
    use super::*;
    use std::{cell::Cell, sync::Condvar};

    static DEAD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    static ANSWERED: Condvar = Condvar::new();
    thread_local!(static LIMIT: Cell<Option<Duration>> = const { Cell::new(None) });

    pub(super) fn limit() -> Option<Duration> {
        LIMIT.get()
    }

    fn dead() -> std::sync::MutexGuard<'static, BTreeSet<PathBuf>> {
        DEAD.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn wait(file: &Path) {
        let dead = dead();
        drop(
            ANSWERED
                .wait_while(dead, |dead| dead.contains(file))
                .unwrap_or_else(PoisonError::into_inner),
        );
    }

    /// Everything that asks for `file` waits until it is dropped. The limit of this thread is short.
    pub(crate) struct Dead(PathBuf);

    impl Dead {
        pub(crate) fn new(file: &Path) -> Self {
            dead().insert(file.to_owned());
            LIMIT.set(Some(Duration::from_millis(1500)));
            Self(file.to_owned())
        }

        /// The drive answers now, and those that still wait go on.
        pub(crate) fn answer(self) {}
    }

    impl Drop for Dead {
        fn drop(&mut self) {
            dead().remove(&self.0);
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
        assert!(since.elapsed() < SHORT * 3, "{:?}", since.elapsed());
    }

    #[test]
    fn a_slow_drive_that_makes_progress_has_as_long_as_it_needs() {
        let since = Instant::now();
        let left = asked(paths(["slow"]), SHORT, |_, progress| {
            for _ in 0..12 {
                thread::sleep(SHORT / 6);
                progress();
            }
        });
        assert_eq!(left, paths([]));
        assert!(since.elapsed() >= SHORT * 2);
    }

    #[test]
    fn a_late_answer_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("late.pdf");
        std::fs::write(&file, b"late").unwrap();
        let drive = drills::Dead::new(&file);
        assert!(is_silent(&file));
        drive.answer();
        thread::sleep(Duration::from_millis(50));
        // This start has gone on without it, and does not wait for it again.
        assert!(is_silent(&file));
        assert_eq!(std::fs::read(&file).unwrap(), b"late");
        drills::next_start(&file);
        assert!(!is_silent(&file));
    }

    #[test]
    fn a_missing_file_and_a_folder_answer() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_silent(dir.path()));
        assert!(!is_silent(&dir.path().join("missing/none.pdf")));
        assert!(require(&dir.path().join("missing")).is_ok());
    }
}
