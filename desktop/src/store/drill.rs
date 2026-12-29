//! Named crash points of the save transaction (section 10.2). Outside tests they do nothing, except in
//! a real-app crash drill of EVB Viewer Next: `EVB_NEXT_FAULT=store:<point>` ends the process at that
//! point (M14, P11), and `EVB_NEXT_FAULT=delay:<point>:<ms>` holds it there.
//!
//! In tests a point can run a hook on the calling thread (an external writer racing the save, an injected
//! failure), or, in a child process the interruption drills start, stop the process there: the child
//! writes a marker and waits, and the parent kills it for real before it recovers the copy.

use std::io;

/// An error a test hook injects to stand for a failure only some systems produce, such as the sharing
/// violation that sends a Windows replacement to its journaled fallback.
#[derive(Debug)]
pub struct Forced;

impl std::fmt::Display for Forced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a failure a drill forced")
    }
}

impl std::error::Error for Forced {}

pub fn is_forced(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Forced>())
}

/// The drill a Next build was started with; never set for the released app.
pub fn fault() -> Option<&'static str> {
    static FAULT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FAULT
        .get_or_init(|| {
            (!crate::version::is_packaged())
                .then(|| std::env::var("EVB_NEXT_FAULT").ok())
                .flatten()
        })
        .as_deref()
}

/// Ends the process at `point` when the drill names it: a crash, with no cleanup.
pub fn crash_at(point: &str) {
    if fault() == Some(point) {
        stderr_line!("evb-viewer-next: fault {point}");
        std::process::abort();
    }
}

/// Holds the calling thread at `point` for the drill's milliseconds.
pub fn delay_at(point: &str) {
    if let Some(ms) = fault()
        .and_then(|fault| fault.strip_prefix("delay:"))
        .and_then(|rest| rest.strip_prefix(point))
        .and_then(|rest| rest.strip_prefix(':'))
        .and_then(|ms| ms.parse().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

#[cfg(not(test))]
pub fn point(name: &str) -> io::Result<()> {
    if fault().is_some_and(|fault| fault.strip_prefix("store:") == Some(name)) {
        crash_at(fault().unwrap());
    }
    Ok(())
}

#[cfg(test)]
pub use testing::point;

#[cfg(test)]
pub mod testing {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::io;
    use std::time::Duration;

    /// The point a drill child stops at, its occurrence (1 is the first) and the marker it writes there.
    pub const PAUSE_ENV: &str = "EVB_STORE_DRILL_PAUSE";
    pub const MARKER_ENV: &str = "EVB_STORE_DRILL_MARKER";

    type Hook = Box<dyn FnMut() -> io::Result<()>>;

    thread_local! {
        static HOOKS: RefCell<HashMap<String, Hook>> = RefCell::new(HashMap::new());
        static SEEN: RefCell<HashMap<String, u32>> = RefCell::new(HashMap::new());
        static SYNC_FILE: Cell<Option<(u64, u64, i128)>> = const { Cell::new(None) };
        static HELD_CLOCK: Cell<Option<i128>> = const { Cell::new(None) };
        static CLOCK_STANDS: Cell<bool> = const { Cell::new(false) };
        static READ: Cell<u64> = const { Cell::new(0) };
        static FILE_ID: Cell<Option<u64>> = const { Cell::new(None) };
        static HIDDEN: RefCell<Option<(std::path::PathBuf, io::ErrorKind)>> = const { RefCell::new(None) };
        static NAME_LIMIT: Cell<usize> = const { Cell::new(usize::MAX) };
        static RECORD_LIMIT: Cell<Option<u64>> = const { Cell::new(None) };
        static LATER: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static CLOCK_IS_SLOW: Cell<bool> = const { Cell::new(false) };
    }

    /// A volume that answers a swap with success, but renames the staged file over `target`.
    #[cfg(unix)]
    pub fn swap_renames_over(target: &std::path::Path) {
        let target = target.to_owned();
        on("s4-swap", move || {
            let staged = std::fs::read_dir(target.parent().unwrap())?
                .filter_map(|entry| Some(entry.ok()?.path()))
                .find(|path| path.extension().is_some_and(|kind| kind == "tmp"));
            std::fs::rename(staged.unwrap(), &target)
        });
    }

    /// Runs `hook` each time this thread reaches `name`, until `clear`.
    pub fn on(name: &str, hook: impl FnMut() -> io::Result<()> + 'static) {
        HOOKS.with(|hooks| hooks.borrow_mut().insert(name.into(), Box::new(hook)));
    }

    /// The next change of the bytes gets its name at `manifest`, and then the disk shows neither it nor the
    /// folder, until `clear` and the returned call: access is back, to the change when it `landed`, else to
    /// the manifest from before.
    pub fn lose_change(manifest: std::path::PathBuf, landed: bool) -> impl FnOnce() {
        use crate::store::manifest::decode_bytes;
        let revision = |bytes: &[u8]| decode_bytes(bytes).unwrap().current.map_or(1, |it| it.id);
        let mut before = std::fs::read(&manifest).unwrap();
        let from = revision(&before);
        let away = manifest.with_extension("away");
        let (path, hidden) = (manifest.clone(), away.clone());
        on("atomic-directory-sync", move || {
            let now = std::fs::read(&path)?;
            if revision(&now) == from {
                before = now;
                return Ok(());
            }
            std::fs::write(&hidden, if landed { &now } else { &before })?;
            std::fs::remove_file(&path)?;
            Err(io::Error::other(super::Forced))
        });
        move || std::fs::rename(away, manifest).unwrap()
    }

    /// What a share answers that knows no full sync, and a disk that cannot write.
    #[cfg(unix)]
    pub const ENOTSUP: i32 = if cfg!(target_vendor = "apple") {
        45
    } else {
        95
    };
    #[cfg(unix)]
    pub const EIO: i32 = 5;

    /// Every full sync of this thread answers `code`.
    #[cfg(unix)]
    pub fn full_sync_answers(code: i32) {
        on("full-sync", move || Err(io::Error::from_raw_os_error(code)));
    }

    /// Every change of a file falls into one step of the volume's clock, until `clear`.
    pub fn stop_clock() {
        CLOCK_STANDS.set(true);
    }

    /// The volume gives its files no id, until `clear`.
    pub fn no_file_ids() {
        FILE_ID.set(Some(0));
    }

    /// The volume gives all its files one id, until `clear`.
    pub fn repeat_file_ids() {
        FILE_ID.set(Some(7));
    }

    /// The volume takes no name of more bytes, as an encrypted home folder, until `clear`.
    pub fn names_up_to(bytes: usize) {
        NAME_LIMIT.set(bytes);
    }

    /// The largest record of the store has `bytes`, until `clear`.
    pub fn records_up_to(bytes: u64) {
        RECORD_LIMIT.set(Some(bytes));
    }

    pub fn record_limit() -> Option<u64> {
        RECORD_LIMIT.get()
    }

    /// The disk refuses to tell what stands at `path`, until `clear`.
    pub fn hide_entry(path: &std::path::Path, kind: io::ErrorKind) {
        HIDDEN.with(|hidden| *hidden.borrow_mut() = Some((path.to_owned(), kind)));
    }

    pub fn takes_name(path: &std::path::Path) -> io::Result<()> {
        HIDDEN.with_borrow(|hidden| match hidden {
            Some((name, kind)) if name == path => Err(io::Error::from(*kind)),
            _ => Ok(()),
        })?;
        let name = path.file_name().unwrap_or_default();
        if name.len() > NAME_LIMIT.get() {
            return Err(io::ErrorKind::InvalidFilename.into());
        }
        Ok(())
    }

    pub fn file_id(told: u64) -> u64 {
        FILE_ID.get().unwrap_or(told)
    }

    /// Every file of this test was last changed at least a minute ago, until `clear`.
    pub fn let_time_pass() {
        LATER.set(Duration::from_secs(60));
    }

    /// How much later it is than the clock says.
    pub fn later() -> Duration {
        LATER.get()
    }

    pub fn count_read(bytes: u64) {
        READ.set(READ.get() + bytes);
    }

    /// The bytes of documents this thread has read to judge them, since the last call.
    pub fn take_read() -> u64 {
        READ.replace(0)
    }

    /// The volume's clock moves in steps of 10 ms, until `clear`.
    pub fn slow_clock() {
        CLOCK_IS_SLOW.set(true);
    }

    pub fn sync_file(file: super::super::witness::Stat) {
        SYNC_FILE.set(Some((file.dev, file.ino, 1)));
    }

    /// Holds the reported change time at `at` (converted to native clock units: 100 ns steps since
    /// 1601 on Windows, Unix nanoseconds elsewhere), until `clear`.
    pub fn hold_clock(at: std::time::SystemTime) {
        let unix_ns =
            i128::try_from(at.duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()).unwrap();
        let native = if cfg!(windows) {
            116_444_736_000_000_000 + unix_ns / 100
        } else {
            unix_ns
        };
        HELD_CLOCK.set(Some(native));
    }

    /// Moves the held change time forward by one native clock step.
    pub fn step_clock() {
        let at = HELD_CLOCK.get().expect("hold_clock before step_clock");
        HELD_CLOCK.set(Some(at + 1));
    }

    /// The change time a file shows by this clock.
    pub fn clock(told: i128, file: &super::super::witness::Stat) -> i128 {
        if let Some((dev, ino, time)) = SYNC_FILE.get()
            && (dev, ino) == (file.dev, file.ino)
        {
            SYNC_FILE.set(Some((dev, ino, time + 1)));
            return time;
        }
        if let Some(at) = HELD_CLOCK.get() {
            return at;
        }
        // The system tells the time in units of 100 ns on Windows, of 1 ns elsewhere.
        const STEP: i128 = if cfg!(windows) { 100_000 } else { 10_000_000 };
        if CLOCK_STANDS.get() {
            // No whole second: those stand for a slower clock.
            1
        } else if CLOCK_IS_SLOW.get() {
            // No whole second here either.
            told - told % STEP + 1
        } else {
            told
        }
    }

    pub fn clear() {
        SYNC_FILE.set(None);
        HELD_CLOCK.set(None);
        CLOCK_STANDS.set(false);
        FILE_ID.set(None);
        NAME_LIMIT.set(usize::MAX);
        RECORD_LIMIT.set(None);
        LATER.set(Duration::ZERO);
        CLOCK_IS_SLOW.set(false);
        HIDDEN.take();
        HOOKS.with(|hooks| hooks.borrow_mut().clear());
        SEEN.with(|seen| seen.borrow_mut().clear());
    }

    pub fn point(name: &str) -> io::Result<()> {
        let seen = SEEN.with(|seen| {
            let mut seen = seen.borrow_mut();
            let count = seen.entry(name.into()).or_insert(0);
            *count += 1;
            *count
        });
        if let Ok(pause) = std::env::var(PAUSE_ENV) {
            let (wanted, occurrence) = pause
                .split_once('#')
                .map_or((pause.as_str(), 1), |(wanted, n)| {
                    (wanted, n.parse().unwrap_or(1))
                });
            if wanted == name && occurrence == seen {
                let marker = std::env::var(MARKER_ENV).expect("a drill child has a marker");
                std::fs::write(marker, name).expect("the drill marker is writable");
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
        }
        let hook = HOOKS.with(|hooks| hooks.borrow_mut().remove(name));
        let Some(mut hook) = hook else {
            return Ok(());
        };
        let result = hook();
        HOOKS.with(|hooks| {
            hooks.borrow_mut().entry(name.into()).or_insert(hook);
        });
        result
    }
}
