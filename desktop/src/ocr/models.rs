//! OCR model delivery (section 11.1 item 1, section 2.3 at the working base).
//!
//! No model ships with the application. A model downloads on first use from
//! the pinned evb-ocr-models revision into the profile's `tessdata`, is
//! checked against its pinned SHA-256 and becomes visible only once verified,
//! by an atomic replacement, so a previous usable file stays usable until its
//! successor passes. Verified models stay for offline runs. Nothing here touches
//! the network or TLS on start-up; start-up only removes leftover partial downloads
//! from `tessdata`, and the first OCR call verifies or downloads.
//!
//! Ported from Electron `languageModels.ts`: one shared download per model,
//! which ends when its last waiter leaves; a bound on downloads at once; a
//! HEAD precheck whose transient failure is ignored; three attempts with a
//! growing delay; a 90 s stall timeout on headers or body bytes, however long
//! a steady download takes; statuses 400, 401, 403, 404 and 410 are final.
//! A download fetches model bytes only (11.1 item 7): no document, path or
//! page leaves the machine, and errors name the model code, never a path.
use super::registry;
use crate::store::{fsio, replace};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const MIN_TRAINEDDATA_BYTES: u64 = 1024;
const MAX_ATTEMPTS: u32 = 3;
const NON_RETRYABLE: [u16; 5] = [400, 401, 403, 404, 410];
const CHUNK: usize = 256 * 1024;
const POLL: Duration = Duration::from_millis(50);

/// What a pinned model is: where it comes from and what its bytes must be.
#[derive(Clone, Debug)]
pub struct Pin {
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Installed,
    Downloading,
    Missing,
    Unreadable,
}

/// `combineOcrModelStates`: installed once every file is, else the first state that is not.
pub fn combine(states: impl IntoIterator<Item = State>) -> State {
    let mut first = State::Installed;
    for state in states {
        if state == State::Unreadable {
            return state;
        }
        if first == State::Installed {
            first = state;
        }
    }
    first
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub model: &'static str,
    pub received: u64,
    pub total: u64,
    pub attempt: u32,
    pub max_attempts: u32,
    pub retrying: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelError {
    pub model: &'static str,
    /// `HTTP_<status>`, `DOWNLOAD_TIMEOUT`, `NETWORK_UNREACHABLE`, `CHECKSUM_MISMATCH`,
    /// `DOWNLOAD_FAILED`, `DOWNLOAD_ABORTED` or `UNKNOWN_MODEL`.
    pub code: String,
    pub retryable: bool,
}

impl ModelError {
    fn new(model: &'static str, code: impl Into<String>, retryable: bool) -> Self {
        Self {
            model,
            code: code.into(),
            retryable,
        }
    }

    pub fn cancelled(&self) -> bool {
        self.code == "DOWNLOAD_ABORTED"
    }
}

/// A caller's stop request.
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The clocks of a download; tests shorten them.
#[derive(Clone, Copy)]
pub struct Timing {
    pub stall: Duration,
    pub precheck: Duration,
    pub retry_delay: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            stall: Duration::from_secs(90),
            precheck: Duration::from_secs(4),
            retry_delay: Duration::from_millis(1_500),
        }
    }
}

type PinOf = dyn Fn(&str) -> Option<Pin> + Send + Sync;

struct Task {
    waiters: usize,
    abort: Arc<AtomicBool>,
    /// Every state the download passed through, in order: byte counts of one attempt coalesce into
    /// its last entry, each attempt and each retry keeps its own, so no waiter misses a retry however
    /// late it looks.
    progress: Vec<Progress>,
    result: Option<Result<(), ModelError>>,
}

#[derive(Default)]
struct Inner {
    /// Identity of each file whose bytes were last hashed equal to its pin.
    verified: HashMap<PathBuf, Identity>,
    tasks: HashMap<&'static str, Arc<Mutex<Task>>>,
    /// Model codes currently replacing and verifying their installed file.
    publishing: HashSet<&'static str>,
    active: usize,
}

struct Shared {
    dir: PathBuf,
    pin: Box<PinOf>,
    agent: ureq::Agent,
    timing: Timing,
    concurrency: usize,
    inner: Mutex<Inner>,
    changed: Condvar,
    #[cfg(test)]
    clock: Option<Arc<TestClock>>,
}

#[cfg(test)]
#[derive(Default)]
struct TestClockState {
    offset: Duration,
    wait_polls: usize,
    wait_polls_while_cancelled: usize,
    recv_polls_while_aborted: usize,
    stalled_bytes: u64,
    body_timeouts: usize,
    last_body_stall_at: Option<Instant>,
    max_wait_bound: Duration,
    max_recv_bound: Duration,
}

#[cfg(test)]
struct TestClock {
    base: Instant,
    state: Mutex<TestClockState>,
    changed: Condvar,
}

#[cfg(test)]
impl TestClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            base: Instant::now(),
            state: Mutex::new(TestClockState::default()),
            changed: Condvar::new(),
        })
    }

    fn now(&self) -> Instant {
        self.base + lock(&self.state).offset
    }

    fn advance(&self, delta: Duration) -> Instant {
        let mut state = lock(&self.state);
        state.offset += delta;
        let now = self.base + state.offset;
        self.changed.notify_all();
        now
    }

    fn record_wait(&self, bound: Duration, cancelled: bool) {
        let mut state = lock(&self.state);
        state.wait_polls += 1;
        if cancelled {
            state.wait_polls_while_cancelled += 1;
        }
        state.max_wait_bound = state.max_wait_bound.max(bound);
        self.changed.notify_all();
    }

    fn record_recv(&self, bound: Duration, aborted: bool) {
        let mut state = lock(&self.state);
        if aborted {
            state.recv_polls_while_aborted += 1;
        }
        state.max_recv_bound = state.max_recv_bound.max(bound);
        self.changed.notify_all();
    }

    fn record_body_stall(&self, checked_at: Instant, total: u64) {
        let mut state = lock(&self.state);
        state.stalled_bytes = total;
        state.last_body_stall_at = Some(checked_at);
        self.changed.notify_all();
    }

    fn record_body_timeout(&self) {
        let mut state = lock(&self.state);
        state.stalled_bytes = 0;
        state.body_timeouts += 1;
        self.changed.notify_all();
    }

    fn body_timeouts(&self) -> usize {
        lock(&self.state).body_timeouts
    }

    fn wait_for(&self, timeout: Duration, mut pred: impl FnMut(&TestClockState) -> bool) -> bool {
        let guard = lock(&self.state);
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, timeout, |state| !pred(state))
            .unwrap_or_else(|poison| poison.into_inner());
        pred(&guard)
    }

    fn snapshot(&self) -> (usize, usize, Duration, Duration) {
        let state = lock(&self.state);
        (
            state.wait_polls_while_cancelled,
            state.recv_polls_while_aborted,
            state.max_wait_bound,
            state.max_recv_bound,
        )
    }
}

/// The profile's model store. Clones share it; one per process.
#[derive(Clone)]
pub struct Models {
    shared: Arc<Shared>,
}

fn registry_pin(code: &str) -> Option<Pin> {
    registry::model(code).map(|model| Pin {
        url: model.url.to_owned(),
        sha256: model.sha256.to_owned(),
        bytes: model.bytes,
    })
}

fn agent(timing: Timing) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::WebPki)
        .build();
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(5)
        .proxy(ureq::Proxy::try_from_env())
        .tls_config(tls)
        .user_agent("EVB Viewer")
        .timeout_connect(Some(timing.stall))
        .timeout_recv_response(Some(timing.stall))
        // Bounds a reader abandoned after a stall or a cancel.
        .timeout_global(Some(Duration::from_secs(3_600)))
        .build()
        .into()
}

/// The folder models live in: `tessdata` in the profile, or private scratch for a run without one.
pub fn default_dir(profile: Option<&Path>) -> PathBuf {
    profile.map_or_else(
        || std::env::temp_dir().join("evb-viewer-next-tessdata"),
        |profile| profile.join("tessdata"),
    )
}

/// Filenames currently owned by an active download attempt in this process.
fn active_download_temps() -> &'static Mutex<HashSet<OsString>> {
    static ACTIVE: OnceLock<Mutex<HashSet<OsString>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashSet::new()))
}

struct ActiveDownloadTempGuard(OsString);

impl ActiveDownloadTempGuard {
    fn register(name: OsString) -> Self {
        active_download_temps()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(name.clone());
        Self(name)
    }
}

impl Drop for ActiveDownloadTempGuard {
    fn drop(&mut self) {
        active_download_temps()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&self.0);
    }
}

fn is_download_temp_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some((code, suffix)) = name.split_once(".traineddata.download-") else {
        return false;
    };
    registry::model(code).is_some()
        && suffix.len() == 16
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Removes leftover `{code}.traineddata.download-<16 hex>` files abandoned by a
/// prior crashed session in `dir`, skipping any temp owned by an in-flight download
/// in this process, non-regular entries, and symlinked `tessdata` directories.
pub fn sweep_stale_downloads(dir: &Path) {
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            crate::app_log::error(&format!(
                "OCR model startup sweep failed to read dir: {error}"
            ));
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !is_download_temp_name(&name) {
            continue;
        }
        let in_flight = active_download_temps()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains(&name);
        if in_flight {
            continue;
        }
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        if let Err(error) = fs::remove_file(entry.path())
            && error.kind() != io::ErrorKind::NotFound
        {
            crate::app_log::error(&format!(
                "OCR model startup sweep failed to remove temp: {error}"
            ));
        }
    }
}

/// Concurrent model downloads by host tier: 1 on low-resource hosts, 3 otherwise.
fn default_concurrency_for(tier: crate::jobs::HostTier) -> usize {
    match tier {
        crate::jobs::HostTier::Low => 1,
        crate::jobs::HostTier::Medium | crate::jobs::HostTier::High => 3,
    }
}

fn default_concurrency() -> usize {
    default_concurrency_for(crate::jobs::host_tier())
}

impl Models {
    pub fn new(dir: PathBuf) -> Self {
        Self::with(
            dir,
            Box::new(registry_pin),
            Timing::default(),
            default_concurrency(),
        )
    }

    pub fn with(dir: PathBuf, pin: Box<PinOf>, timing: Timing, concurrency: usize) -> Self {
        Self {
            shared: Arc::new(Shared {
                dir,
                pin,
                agent: agent(timing),
                timing,
                concurrency: concurrency.max(1),
                inner: Mutex::new(Inner::default()),
                changed: Condvar::new(),
                #[cfg(test)]
                clock: None,
            }),
        }
    }

    #[cfg(test)]
    fn with_clock(
        dir: PathBuf,
        pin: Box<PinOf>,
        timing: Timing,
        concurrency: usize,
        clock: Arc<TestClock>,
    ) -> Self {
        let agent_timing = Timing {
            stall: timing.stall.max(timing.precheck),
            ..timing
        };
        Self {
            shared: Arc::new(Shared {
                dir,
                pin,
                agent: agent(agent_timing),
                timing,
                concurrency: concurrency.max(1),
                inner: Mutex::new(Inner::default()),
                changed: Condvar::new(),
                clock: Some(clock),
            }),
        }
    }

    /// Where the engine reads `code`'s model.
    pub fn path(&self, code: &str) -> PathBuf {
        self.shared.dir.join(format!("{code}.traineddata"))
    }

    /// Each model's state: downloading while a download runs, else installed when its file verifies.
    /// Hashes each file at most once while its identity holds.
    pub fn state(&self, code: &'static str) -> State {
        if self.shared.lock().tasks.contains_key(code) {
            return State::Downloading;
        }
        match self.shared.verify(code, &Cancel::default()) {
            Ok(true) => State::Installed,
            Ok(false) => State::Missing,
            Err(_) => State::Unreadable,
        }
    }

    /// Makes every model in `codes`, and the sub-languages they load, present and verified.
    /// Blocks; run it off the interface thread. `progress` hears the latest download state.
    pub fn ensure(
        &self,
        codes: &[&str],
        cancel: &Cancel,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<(), ModelError> {
        struct Waiters<'a> {
            shared: &'a Shared,
            joined: Vec<(&'static str, Arc<Mutex<Task>>)>,
        }
        impl Drop for Waiters<'_> {
            fn drop(&mut self) {
                for (code, task) in &self.joined {
                    self.shared.leave(code, task);
                }
            }
        }
        let mut waiters = Waiters {
            shared: &self.shared,
            joined: Vec::new(),
        };
        for code in registry::with_sublanguages(codes.iter().copied()) {
            waiters.joined.push((code, self.join(code)));
        }
        self.wait(&waiters.joined, cancel, progress)
    }

    fn join(&self, code: &'static str) -> Arc<Mutex<Task>> {
        let mut inner = self.shared.lock();
        if let Some(task) = inner.tasks.get(code) {
            let mut guard = lock(task);
            if !guard.abort.load(Ordering::SeqCst) && guard.result.is_none() {
                guard.waiters += 1;
                return task.clone();
            }
        }
        let task = Arc::new(Mutex::new(Task {
            waiters: 1,
            abort: Arc::new(AtomicBool::new(false)),
            progress: Vec::new(),
            result: None,
        }));
        inner.tasks.insert(code, task.clone());
        drop(inner);
        let shared = self.shared.clone();
        let running = task.clone();
        if thread::Builder::new()
            .name("evb-ocr-model".into())
            .spawn(move || {
                let abort = lock(&running).abort.clone();
                let result = shared.provide(code, &abort, &running);
                shared.complete(code, &running, result);
            })
            .is_err()
        {
            self.shared.complete(
                code,
                &task,
                Err(ModelError::new(code, "DOWNLOAD_FAILED", true)),
            );
        }
        task
    }

    fn wait(
        &self,
        joined: &[(&'static str, Arc<Mutex<Task>>)],
        cancel: &Cancel,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<(), ModelError> {
        // Per model: how many states were heard, and the last one as heard (it may grow in place).
        let mut heard: HashMap<&str, (usize, Progress)> = HashMap::new();
        loop {
            let mut pending = false;
            for (code, task) in joined {
                let task = lock(task);
                match &task.result {
                    Some(Err(error)) => return Err(error.clone()),
                    Some(Ok(())) => {}
                    None => pending = true,
                }
                let states = &task.progress;
                // A caller that joins a running download starts from its current state.
                let (seen, last) = heard
                    .entry(code)
                    .or_insert_with(|| (states.len(), Progress::default()));
                for state in states.iter().skip(seen.saturating_sub(1)) {
                    if state != last {
                        progress(state);
                        *last = state.clone();
                    }
                }
                *seen = states.len();
            }
            if !pending {
                return Ok(());
            }
            if cancel.is_cancelled() {
                let model = joined.first().map_or("", |(code, _)| *code);
                return Err(ModelError::new(model, "DOWNLOAD_ABORTED", false));
            }
            let inner = self.shared.lock();
            let _ = self.shared.wait_changed(inner, POLL, cancel);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// A file's identity: its bytes are the ones last hashed while this holds.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Identity {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
}

fn identity(path: &Path) -> Option<Identity> {
    let meta = fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
    Some(Identity {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        inode: {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        },
    })
}

/// `validateTraineddataFile`: a Tesseract component table whose offsets lie inside the file.
fn valid_traineddata(path: &Path) -> io::Result<bool> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len < MIN_TRAINEDDATA_BYTES {
        return Ok(false);
    }
    let mut header = vec![0; 4 + 128 * 8];
    let mut read = 0;
    while read < header.len() {
        match file.read(&mut header[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(error) => return Err(error),
        }
    }
    if read < 12 {
        return Ok(false);
    }
    let count = u32::from_le_bytes(header[..4].try_into().expect("four bytes")) as usize;
    if count == 0 || count > 128 {
        return Ok(false);
    }
    let table = 4 + count * 8;
    if len <= table as u64 || read < table {
        return Ok(false);
    }
    let mut readable = 0;
    for index in 0..count {
        let at = 4 + index * 8;
        let offset = i64::from_le_bytes(header[at..at + 8].try_into().expect("eight bytes"));
        if offset == -1 {
            continue;
        }
        if offset < table as i64 || offset as u64 >= len {
            return Ok(false);
        }
        readable += 1;
    }
    Ok(readable > 0)
}

/// A file's SHA-256 in hex; `None` when it cannot be read or `cancel` stops it.
pub fn hash(path: &Path, cancel: &dyn Fn() -> bool) -> Option<String> {
    hash_file(path, cancel).ok().flatten()
}

fn hash_file(path: &Path, cancel: &dyn Fn() -> bool) -> io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        if cancel() {
            return Ok(None);
        }
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(Some(crate::store::witness::hex(&hasher.finalize())))
}

enum Chunk {
    Bytes(Vec<u8>),
    End,
    Failed(io::Error),
}

impl Shared {
    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = &self.clock {
            return clock.now();
        }
        Instant::now()
    }

    fn elapsed_since(&self, since: Instant) -> Duration {
        self.now().saturating_duration_since(since)
    }

    fn wait_changed<'a>(
        &self,
        inner: MutexGuard<'a, Inner>,
        timeout: Duration,
        #[cfg_attr(not(test), allow(unused_variables))] cancel: &Cancel,
    ) -> (MutexGuard<'a, Inner>, std::sync::WaitTimeoutResult) {
        #[cfg(test)]
        if let Some(clock) = &self.clock {
            clock.record_wait(timeout, cancel.is_cancelled());
        }
        self.changed
            .wait_timeout(inner, timeout)
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn recv_poll<T>(
        &self,
        rx: &mpsc::Receiver<T>,
        timeout: Duration,
        #[cfg_attr(not(test), allow(unused_variables))] abort: &AtomicBool,
    ) -> Result<T, mpsc::RecvTimeoutError> {
        #[cfg(test)]
        if let Some(clock) = &self.clock {
            clock.record_recv(timeout, abort.load(Ordering::SeqCst));
        }
        rx.recv_timeout(timeout)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    fn path(&self, code: &str) -> PathBuf {
        self.dir.join(format!("{code}.traineddata"))
    }

    fn complete(&self, code: &str, task: &Arc<Mutex<Task>>, result: Result<(), ModelError>) {
        let mut inner = self.lock();
        lock(task).result = Some(result);
        if inner
            .tasks
            .get(code)
            .is_some_and(|current| Arc::ptr_eq(current, task))
        {
            inner.tasks.remove(code);
        }
        drop(inner);
        self.changed.notify_all();
    }

    fn leave(&self, code: &str, task: &Arc<Mutex<Task>>) {
        // Lock registry before task to serialize last-waiter detach with `join`.
        let mut inner = self.lock();
        let mut guard = lock(task);
        guard.waiters = guard.waiters.saturating_sub(1);
        let stopping = guard.waiters == 0 && guard.result.is_none();
        if stopping {
            guard.abort.store(true, Ordering::SeqCst);
            if inner
                .tasks
                .get(code)
                .is_some_and(|current| Arc::ptr_eq(current, task))
            {
                inner.tasks.remove(code);
            }
        }
        drop(guard);
        drop(inner);
        if stopping {
            self.changed.notify_all();
        }
    }

    /// `verifyInstalledLanguageModel`: a readable component table and the pinned digest, unchanged while hashed.
    fn verify(&self, code: &'static str, cancel: &Cancel) -> Result<bool, ModelError> {
        let path = self.path(code);
        let Some(pin) = (self.pin)(code) else {
            return Ok(false);
        };
        let unavailable = || ModelError::new(code, "DOWNLOAD_FAILED", false);
        match valid_traineddata(&path) {
            Ok(true) => {}
            Ok(false) => {
                self.lock().verified.remove(&path);
                return Ok(false);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.lock().verified.remove(&path);
                return Ok(false);
            }
            Err(_) => {
                self.lock().verified.remove(&path);
                return Err(unavailable());
            }
        }
        let before = identity(&path);
        if before.is_some() && self.lock().verified.get(&path) == before.as_ref() {
            return Ok(true);
        }
        let digest = match hash_file(&path, &|| cancel.is_cancelled()) {
            Ok(digest) => digest,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => {
                self.lock().verified.remove(&path);
                return Err(unavailable());
            }
        };
        let after = identity(&path);
        match (digest, before, after) {
            (Some(digest), Some(before), Some(after))
                if digest == pin.sha256 && before == after =>
            {
                self.lock().verified.insert(path, after);
                Ok(true)
            }
            _ => {
                self.lock().verified.remove(&path);
                Ok(false)
            }
        }
    }

    fn provide(
        &self,
        code: &'static str,
        abort: &AtomicBool,
        task: &Mutex<Task>,
    ) -> Result<(), ModelError> {
        struct PermitGuard<'a>(&'a Shared);
        impl Drop for PermitGuard<'_> {
            fn drop(&mut self) {
                self.0.lock().active -= 1;
                self.0.changed.notify_all();
            }
        }

        let Some(pin) = (self.pin)(code) else {
            return Err(ModelError::new(code, "UNKNOWN_MODEL", false));
        };
        let aborted = || abort.load(Ordering::SeqCst);
        let cancel = Cancel::default();
        // A locally unreadable cache may be replaceable even when it cannot be read.
        if matches!(self.verify(code, &cancel), Ok(true)) {
            return Ok(());
        }
        self.acquire(code, abort)?;
        let _permit = PermitGuard(self);
        let result = self.download(code, &pin, abort, task);
        drop(_permit);
        if aborted() {
            return Err(ModelError::new(code, "DOWNLOAD_ABORTED", false));
        }
        result
    }

    fn acquire(&self, code: &'static str, abort: &AtomicBool) -> Result<(), ModelError> {
        let mut inner = self.lock();
        while inner.active >= self.concurrency {
            if abort.load(Ordering::SeqCst) {
                return Err(ModelError::new(code, "DOWNLOAD_ABORTED", false));
            }
            inner = self
                .changed
                .wait_timeout(inner, POLL)
                .unwrap_or_else(|poison| poison.into_inner())
                .0;
        }
        inner.active += 1;
        Ok(())
    }

    fn download(
        &self,
        code: &'static str,
        pin: &Pin,
        abort: &AtomicBool,
        task: &Mutex<Task>,
    ) -> Result<(), ModelError> {
        // A model another caller installed while this one waited for a slot.
        if matches!(self.verify(code, &Cancel::default()), Ok(true)) {
            return Ok(());
        }
        // Advisory only: APFS purgeable space, compressed NTFS/ZFS/Btrfs volumes,
        // and virtual filesystems reporting total == 0 can still accept the write.
        // The OS's own StorageFull/QuotaExceeded refusal during write is authoritative.
        if let Ok(free) = crate::store::installed::available_space(&self.dir)
            && free > 0
            && free < pin.bytes
        {
            crate::app_log::warn(&format!(
                "OCR model {code} needs {} bytes, reported available space is {free} bytes",
                pin.bytes
            ));
        }
        self.precheck(code, pin, abort)?;
        let publish = |progress: Progress| {
            let mut task = lock(task);
            match task.progress.last_mut() {
                Some(last)
                    if last.attempt == progress.attempt && !last.retrying && !progress.retrying =>
                {
                    *last = progress
                }
                _ => task.progress.push(progress),
            }
            drop(task);
            self.changed.notify_all();
        };
        for attempt in 1..=MAX_ATTEMPTS {
            let progress = Progress {
                model: code,
                received: 0,
                total: pin.bytes,
                attempt,
                max_attempts: MAX_ATTEMPTS,
                retrying: false,
            };
            publish(progress.clone());
            let error = match self.attempt(code, pin, abort, &mut |received| {
                publish(Progress {
                    received,
                    ..progress.clone()
                })
            }) {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            if abort.load(Ordering::SeqCst) || !error.retryable {
                return Err(error);
            }
            if attempt == MAX_ATTEMPTS {
                return Err(error);
            }
            publish(Progress {
                attempt: attempt + 1,
                retrying: true,
                ..progress
            });
            let until = Instant::now() + self.timing.retry_delay * attempt;
            while Instant::now() < until {
                if abort.load(Ordering::SeqCst) {
                    return Err(ModelError::new(code, "DOWNLOAD_ABORTED", false));
                }
                thread::sleep(POLL.min(until.saturating_duration_since(Instant::now())));
            }
        }
        unreachable!("the last attempt returns")
    }

    /// A HEAD request: a final refusal ends the download before any body; anything else is ignored.
    fn precheck(
        &self,
        code: &'static str,
        pin: &Pin,
        abort: &AtomicBool,
    ) -> Result<(), ModelError> {
        let (tx, rx) = mpsc::channel();
        let agent = self.agent.clone();
        let url = pin.url.clone();
        let check_headers = move || {
            let _ = tx.send(
                agent
                    .head(&url)
                    .call()
                    .map(|response| response.status().as_u16()),
            );
        };
        thread::Builder::new()
            .spawn(check_headers)
            .map_err(|_| ModelError::new(code, "DOWNLOAD_FAILED", true))?;
        let until = Instant::now() + self.timing.precheck;
        loop {
            if abort.load(Ordering::SeqCst) {
                return Err(ModelError::new(code, "DOWNLOAD_ABORTED", false));
            }
            match rx.recv_timeout(POLL) {
                Ok(Ok(status)) if NON_RETRYABLE.contains(&status) => {
                    return Err(ModelError::new(code, format!("HTTP_{status}"), false));
                }
                Ok(_) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < until => {}
                Err(_) => return Ok(()),
            }
        }
    }

    fn attempt(
        &self,
        code: &'static str,
        pin: &Pin,
        abort: &AtomicBool,
        received: &mut dyn FnMut(u64),
    ) -> Result<(), ModelError> {
        let target = self.path(code);
        let temp_name = OsString::from(format!(
            "{code}.traineddata.download-{}",
            fsio::random_hex(8)
        ));
        let temp = self.dir.join(&temp_name);
        let _active_temp = ActiveDownloadTempGuard::register(temp_name);
        let result = self
            .fetch(code, pin, abort, received, &temp)
            .and_then(|()| {
                struct PublishGuard<'a> {
                    shared: &'a Shared,
                    code: &'static str,
                }
                impl Drop for PublishGuard<'_> {
                    fn drop(&mut self) {
                        self.shared.lock().publishing.remove(self.code);
                        self.shared.changed.notify_all();
                    }
                }

                // Serialize same-model replacement and verification so overlapping
                // downloads cannot invalidate each other's post-replace identity check.
                let mut inner = self.lock();
                while inner.publishing.contains(code) {
                    if abort.load(Ordering::SeqCst) {
                        return Err(ModelError::new(code, "DOWNLOAD_ABORTED", false));
                    }
                    inner = self
                        .changed
                        .wait_timeout(inner, POLL)
                        .unwrap_or_else(|poison| poison.into_inner())
                        .0;
                }
                if abort.load(Ordering::SeqCst) {
                    return Err(ModelError::new(code, "DOWNLOAD_ABORTED", false));
                }
                inner.publishing.insert(code);
                drop(inner);
                let _publish = PublishGuard { shared: self, code };

                if !matches!(valid_traineddata(&temp), Ok(true)) {
                    return Err(ModelError::new(code, "DOWNLOAD_FAILED", true));
                }
                // A model is a cache, not a document: no durability barrier.
                replace::atomic_replace(&temp, &target, replace::Target::Cache, &mut || Ok(()))
                    .map_err(|error| {
                        crate::app_log::error(&format!(
                            "OCR model {code} install replace failed: {error}"
                        ));
                        disk_error(code, &error)
                    })?;
                self.lock().verified.remove(&target);
                if self.verify(code, &Cancel::default())? {
                    Ok(())
                } else {
                    Err(ModelError::new(code, "CHECKSUM_MISMATCH", false))
                }
            });
        let _ = fs::remove_file(&temp);
        result
    }

    /// Streams the body into `temp`, hashing it, and refuses bytes that are not the pinned ones.
    fn fetch(
        &self,
        code: &'static str,
        pin: &Pin,
        abort: &AtomicBool,
        received: &mut dyn FnMut(u64),
        temp: &Path,
    ) -> Result<(), ModelError> {
        let network = |error: ureq::Error| {
            crate::app_log::error(&format!("OCR model {code} download failed: {error}"));
            match error {
                ureq::Error::Timeout(_) => ModelError::new(code, "DOWNLOAD_TIMEOUT", true),
                ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Io(_) => {
                    ModelError::new(code, "NETWORK_UNREACHABLE", true)
                }
                _ => ModelError::new(code, "DOWNLOAD_FAILED", true),
            }
        };
        let (tx, rx) = mpsc::sync_channel::<Chunk>(4);
        let (head_tx, head_rx) = mpsc::channel();
        let agent = self.agent.clone();
        let url = pin.url.clone();
        // The body is read on its own thread, so a stall or a stop never waits on the socket.
        let read_body = move || {
            let response = match agent.get(&url).call() {
                Ok(response) => response,
                Err(error) => {
                    let _ = head_tx.send(Err(error));
                    return;
                }
            };
            let status = response.status().as_u16();
            let _ = head_tx.send(Ok(status));
            if !(200..300).contains(&status) {
                return;
            }
            let mut reader = response.into_body().into_reader();
            loop {
                let mut buffer = vec![0; CHUNK];
                let chunk = match reader.read(&mut buffer) {
                    Ok(0) => Chunk::End,
                    Ok(n) => {
                        buffer.truncate(n);
                        Chunk::Bytes(buffer)
                    }
                    Err(error) => Chunk::Failed(error),
                };
                let last = !matches!(chunk, Chunk::Bytes(_));
                if tx.send(chunk).is_err() || last {
                    return;
                }
            }
        };
        thread::Builder::new()
            .spawn(read_body)
            .map_err(|_| ModelError::new(code, "DOWNLOAD_FAILED", true))?;
        let stall = self.timing.stall;
        let aborted = || ModelError::new(code, "DOWNLOAD_ABORTED", false);
        let mut waited = self.now();
        let status = loop {
            if abort.load(Ordering::SeqCst) {
                return Err(aborted());
            }
            match self.recv_poll(&head_rx, POLL, abort) {
                Ok(Ok(status)) => break status,
                Ok(Err(error)) => return Err(network(error)),
                Err(mpsc::RecvTimeoutError::Timeout) if self.elapsed_since(waited) < stall => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(ModelError::new(code, "DOWNLOAD_TIMEOUT", true));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ModelError::new(code, "DOWNLOAD_FAILED", true));
                }
            }
        };
        if !(200..300).contains(&status) {
            return Err(ModelError::new(
                code,
                format!("HTTP_{status}"),
                !NON_RETRYABLE.contains(&status),
            ));
        }
        fsio::ensure_dir(&self.dir).map_err(|error| {
            crate::app_log::error(&format!(
                "OCR model {code} directory {} unavailable: {error}",
                self.dir.display()
            ));
            disk_error(code, &error)
        })?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(temp).map_err(|error| {
            crate::app_log::error(&format!(
                "OCR model {code} temp file {} create failed: {error}",
                temp.display()
            ));
            disk_error(code, &error)
        })?;
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        waited = self.now();
        loop {
            if abort.load(Ordering::SeqCst) {
                return Err(aborted());
            }
            match self.recv_poll(&rx, POLL, abort) {
                Ok(Chunk::Bytes(bytes)) => {
                    waited = self.now();
                    if total + bytes.len() as u64 > pin.bytes {
                        crate::app_log::error(&format!(
                            "OCR model {code} is larger than its pinned {} bytes",
                            pin.bytes
                        ));
                        return Err(ModelError::new(code, "CHECKSUM_MISMATCH", false));
                    }
                    // A disk that is full fails the attempt; the installed model, if any, stays.
                    file.write_all(&bytes).map_err(|error| {
                        crate::app_log::error(&format!("OCR model {code} write failed: {error}"));
                        disk_error(code, &error)
                    })?;
                    hasher.update(&bytes);
                    total += bytes.len() as u64;
                    received(total);
                }
                Ok(Chunk::End) => break,
                Ok(Chunk::Failed(error)) => {
                    let kind = if error.kind() == io::ErrorKind::TimedOut {
                        "DOWNLOAD_TIMEOUT"
                    } else {
                        "NETWORK_UNREACHABLE"
                    };
                    return Err(ModelError::new(code, kind, true));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let checked_at = self.now();
                    if checked_at.saturating_duration_since(waited) < stall {
                        #[cfg(test)]
                        if let Some(clock) = &self.clock {
                            clock.record_body_stall(checked_at, total);
                        }
                    } else {
                        #[cfg(test)]
                        if let Some(clock) = &self.clock {
                            clock.record_body_timeout();
                        }
                        return Err(ModelError::new(code, "DOWNLOAD_TIMEOUT", true));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ModelError::new(code, "DOWNLOAD_FAILED", true));
                }
            }
        }
        file.flush().map_err(|error| {
            crate::app_log::error(&format!("OCR model {code} flush failed: {error}"));
            disk_error(code, &error)
        })?;
        drop(file);
        if crate::store::witness::hex(&hasher.finalize()) != pin.sha256 {
            return Err(ModelError::new(code, "CHECKSUM_MISMATCH", false));
        }
        Ok(())
    }
}

fn disk_error(code: &'static str, error: &io::Error) -> ModelError {
    if matches!(
        error.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    ) {
        ModelError::new(code, "DISK_FULL", false)
    } else {
        ModelError::new(code, "DOWNLOAD_FAILED", true)
    }
}

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;

#[cfg(test)]
mod tier_tests {
    use super::*;
    use crate::jobs::HostTier;

    #[test]
    fn low_tier_caps_concurrent_model_downloads_to_one() {
        assert_eq!(default_concurrency_for(HostTier::Low), 1);
        assert_eq!(default_concurrency_for(HostTier::Medium), 3);
        assert_eq!(default_concurrency_for(HostTier::High), 3);
    }
}
