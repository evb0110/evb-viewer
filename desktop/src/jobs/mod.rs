//! The job supervisor (M19, section 10.3). One supervisor per process owns
//! every durable engine job of every window: admission under one limit,
//! attempts, progress, stop, checkpoints, crash recovery and cleanup.
//!
//! Each attempt runs one `evb-engine run` process on its own worker thread,
//! in scratch it owns or in a checkpoint slot. Every report carries its
//! attempt, and the supervisor alone decides which reports reach the
//! caller: a report of an attempt that is no longer current, or one that
//! arrives after a stop was asked for, is dropped. A stopped attempt ends
//! only once its engine is proven gone (on Windows, its whole Job Object),
//! and only then is its scratch removed. Scratch whose exit cannot be
//! proven stays locked until this process ends, and the next start's sweep
//! removes it.
pub mod checkpoint;
pub mod eta;
pub(crate) mod files;
pub mod scratch;
pub mod shutdown;

use crate::engine::{
    Error, JobBudget, Progress, RunEvent, RunProcess, RunScratch, engine_path, run_budget,
};
use crate::pilot_edit::combine_progress;
use checkpoint::{CheckpointStore, DirCheckpoints, Identity, Slot};
use scratch::OwnedScratch;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    env, fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Queue limits, as at BASE (`jobBroker.ts`).
const MAX_QUEUED: usize = 256;
const MAX_QUEUED_PER_OWNER: usize = 64;

/// Default per-job inactivity timeout (30 minutes, PR-P07 / Stable `jobBroker.ts`).
pub const DEFAULT_INACTIVITY_TIMEOUT: Duration = Duration::from_secs(30 * 60);

const QUEUED_ADMISSION_RECHECK_INTERVAL: Duration = Duration::from_secs(15);

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Host resource tier thresholds, matching BASE `hostResourceProfile.ts`.
const HOST_TIER_LOW_RAM_MAX_BYTES: u64 = 8 * GIB;
const HOST_TIER_MODEST_RAM_MAX_BYTES: u64 = 12 * GIB;
const HOST_TIER_HIGH_RAM_MIN_BYTES: u64 = 16 * GIB;
const HOST_TIER_LOW_CPU_MAX: usize = 2;
const HOST_TIER_MODEST_CPU_MAX: usize = 4;
const HOST_TIER_HIGH_CPU_MIN: usize = 8;

/// Memory reserve and per-process budget, matching BASE `resolveMainJobBrokerCapacity`.
const SMALL_HOST_FREE_RESERVE_BYTES: u64 = 2 * GIB;
const MAX_FREE_RESERVE_BYTES: u64 = 4 * GIB;
const NATIVE_PROCESS_MEMORY_BUDGET_BYTES: u64 = 512 * MIB;

/// Host resource tier derived from logical cores and physical RAM, matching
/// BASE `resolveDetectedHostResourceTier`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostTier {
    Low,
    Medium,
    High,
}

pub type JobId = u64;
pub type AttemptId = u64;
/// The window, or other owner, a job belongs to.
pub type OwnerId = u64;

/// One durable job as the engine protocol states it.
pub struct Spec {
    pub owner: OwnerId,
    /// The engine `job` value, such as `{"kind": "ocr", "options": …}`.
    pub job: Value,
    pub inputs: Vec<PathBuf>,
    pub storage: Storage,
}

pub enum Storage {
    Scratch,
    Resume,
    /// `Resume` whose `Output` is the folder of finished pages. A stop hands it over too, with a
    /// null report.
    Pages,
    /// Prepare the same PDF as Result, without publishing a recovery item.
    Browsing(Option<PathBuf>, u64),
    /// Hold checkpoints through validation and adoption under the claimed profile.
    Result(PathBuf, Value),
}

/// The finished file keeps its original workspace locked until the caller is done.
pub struct Output {
    pub path: PathBuf,
    holder: Option<Workspace>,
}

impl Output {
    fn of(path: PathBuf, holder: Workspace) -> Self {
        Self {
            path,
            holder: Some(holder),
        }
    }

    /// Leaves the finished pages for the next run of the same job.
    pub fn keep(mut self) {
        if let Some(workspace) = self.holder.take() {
            workspace.release(true);
        }
    }

    pub(crate) fn snapshot(folder: OwnedScratch, edits: Option<crate::engine::Scratch>) -> Self {
        Self {
            path: folder.path().to_owned(),
            holder: Some(Workspace::Scratch(folder, edits)),
        }
    }
}

enum Workspace {
    Scratch(OwnedScratch, Option<crate::engine::Scratch>),
    Checkpoint(Arc<dyn CheckpointStore>, Slot),
    #[cfg(test)]
    Barrier(mpsc::SyncSender<()>),
}

// The last report can disappear in a window callback or under the supervisor
// mutex. Never walk its directory there, even if earlier pruning failed.
static CLEANUP: std::sync::LazyLock<mpsc::Sender<Workspace>> = std::sync::LazyLock::new(|| {
    let (send, receive) = mpsc::channel::<Workspace>();
    let _ = crate::worker::builder("evb-result-cleanup").spawn(move || {
        for workspace in receive {
            workspace.release(false);
        }
    });
    send
});

/// Wait for the cleanup worker to finish all previously released outputs.
#[cfg(test)]
pub(crate) fn cleanup_done() {
    let (tx, rx) = mpsc::sync_channel(0);
    CLEANUP.send(Workspace::Barrier(tx)).unwrap();
    rx.recv_timeout(Duration::from_secs(20)).unwrap();
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Some(workspace) = self.holder.take()
            && let Err(mpsc::SendError(workspace)) = CLEANUP.send(workspace)
        {
            // With no cleanup thread, leave locked files to the next startup.
            workspace.retain();
        }
    }
}

impl Output {
    /// A private file whose cleanup may be requested from the window thread.
    pub(crate) fn scratch(root: &Path, name: &str) -> io::Result<Self> {
        let holder = OwnedScratch::create(root)?;
        Ok(Self {
            path: holder.path().join(name),
            holder: Some(Workspace::Scratch(holder, None)),
        })
    }

    #[cfg(test)]
    pub fn for_test(root: &Path) -> Self {
        Self::scratch(root, "output").expect("test scratch")
    }
}

/// One worker's reports to its window. Only the latest value can be pending.
pub enum Ran<P, T> {
    Progress(P),
    Done(T),
}

pub struct Reporter<P, T> {
    latest: Arc<Mutex<Option<Ran<P, T>>>>,
    wake: futures::channel::mpsc::UnboundedSender<()>,
}

impl<P, T> Reporter<P, T> {
    fn send(&self, event: Ran<P, T>) {
        if self.latest.lock().unwrap().replace(event).is_none() {
            let _ = self.wake.unbounded_send(());
        }
    }

    pub fn progress(&self, at: P) {
        self.send(Ran::Progress(at));
    }

    /// Closing the only sender also interrupts a display delay.
    pub fn done(self, result: T) {
        self.send(Ran::Done(result));
    }
}

pub fn reports<P, T>(
    pace: Option<(gpui::BackgroundExecutor, Duration)>,
) -> (
    Reporter<P, T>,
    impl futures::Stream<Item = Ran<P, T>> + Unpin,
) {
    use futures::{StreamExt as _, future, stream};
    let (wake, events) = futures::channel::mpsc::unbounded();
    let latest = Arc::new(Mutex::new(None));
    let reporter = Reporter {
        latest: latest.clone(),
        wake,
    };
    let events = stream::unfold(
        (events, latest, pace),
        |(mut events, latest, pace)| async move {
            events.next().await?;
            // While the slot is full the only other wake is the end of the run.
            if let Some((executor, step)) = &pace {
                let _ = future::select(events.next(), executor.timer(*step)).await;
            }
            let event = latest.lock().unwrap().take()?;
            Some((event, (events, latest, pace)))
        },
    );
    (reporter, Box::pin(events))
}

/// What the caller hears about a job, in order, for its current attempt.
pub enum Report {
    Started {
        /// The attempt starts from a checkpoint an earlier one left.
        resumed: bool,
        /// The engine process this attempt owns.
        engine: u32,
    },
    Progress(Progress, Option<combine_progress::Progress>),
    Completed {
        output: Option<Output>,
        report: Value,
    },
    /// The attempt failed or its engine died. A retryable failure kept its
    /// checkpoint, so `retry` resumes it.
    Failed {
        error: Error,
        retryable: bool,
    },
    /// The job was stopped. Its engine is gone and its scratch removed.
    Cancelled,
}

pub struct Update {
    #[cfg(test)]
    pub job: JobId,
    #[cfg(test)]
    pub attempt: AttemptId,
    pub report: Report,
}

/// Where and how many: the engine, the scratch root, the limit on
/// engines running at once across all windows (one short job may run beyond
/// it, see `Supervisor::run_short`), and the inactivity timeout.
pub struct Config {
    pub engine: PathBuf,
    pub root: PathBuf,
    pub max_running: usize,
    pub inactivity_timeout: Duration,
}

impl Config {
    /// The engine beside this executable and scratch in the temp directory.
    pub fn for_app() -> io::Result<Self> {
        let engine = engine_path()?;
        let root = root();
        #[cfg(all(unix, not(target_os = "macos")))]
        own_root(&root)?;
        Ok(Self {
            engine,
            root,
            max_running: native_process_capacity(),
            inactivity_timeout: DEFAULT_INACTIVITY_TIMEOUT,
        })
    }
}

/// The folder for job scratch cannot be used. The tools themselves are there.
#[derive(Debug)]
#[cfg_attr(any(not(unix), target_os = "macos"), allow(dead_code))]
struct RootUnavailable(io::Error);

impl std::fmt::Display for RootUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the folder for temporary files: {}", self.0)
    }
}

impl std::error::Error for RootUnavailable {}

pub fn is_root_unavailable(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<RootUnavailable>())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn own_root(root: &Path) -> io::Result<()> {
    scratch::private_dir(root).map_err(|error| io::Error::new(error.kind(), RootUnavailable(error)))
}

/// Where job scratch lives.
pub fn root() -> PathBuf {
    #[cfg(all(unix, not(target_os = "macos")))]
    let name = {
        // SAFETY: geteuid takes no arguments.
        let uid = unsafe { libc::geteuid() };
        format!("evb-viewer-next-jobs-{uid}")
    };
    #[cfg(any(not(unix), target_os = "macos"))]
    let name = "evb-viewer-next-jobs";
    env::temp_dir().join(name)
}

static APP: std::sync::OnceLock<Supervisor> = std::sync::OnceLock::new();
// The UI subscribes at startup without creating an engine or sweeping diagnostic scratch.
static ON_APP: Mutex<Option<futures::channel::oneshot::Sender<Supervisor>>> = Mutex::new(None);

pub fn when_started() -> impl Future<Output = Option<Supervisor>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    let mut waiting = ON_APP.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(supervisor) = existing_app() {
        let _ = tx.send(supervisor);
    } else {
        *waiting = Some(tx);
    }
    async { rx.await.ok() }
}

/// The process's supervisor, shared by every window: created, and its
/// predecessors' scratch swept, on first use.
pub fn app() -> io::Result<Supervisor> {
    if let Some(supervisor) = APP.get() {
        return Ok(supervisor.clone());
    }
    let created = Supervisor::new_app(Config::for_app()?);
    let supervisor = APP.get_or_init(|| created).clone();
    if let Some(waiting) = ON_APP.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = waiting.send(supervisor.clone());
    }
    supervisor.sweep();
    scratch::sweep_unlocked(&env::temp_dir());
    Ok(supervisor)
}

/// How often an open app removes what is no longer needed. An app can stay
/// open for days.
const SWEEP_EVERY: Duration = Duration::from_secs(10 * 60);

/// Sweeps now and then until the app ends: checkpoints that became too old,
/// and scratch another program held when its job let it go.
pub async fn keep_swept(supervisor: Supervisor, executor: gpui::BackgroundExecutor) {
    loop {
        executor.timer(SWEEP_EVERY).await;
        supervisor.sweep();
    }
}

/// The process's supervisor if a job ever used it; shutdown does not create one.
pub fn existing_app() -> Option<Supervisor> {
    APP.get().cloned()
}

/// Detects the host resource tier from logical cores and physical RAM,
/// matching BASE `resolveDetectedHostResourceTier`.
pub fn detect_host_tier(logical_cpus: usize, total_ram_bytes: Option<u64>) -> HostTier {
    let total_ram_bytes = total_ram_bytes.unwrap_or(0);
    if logical_cpus == 0 || total_ram_bytes == 0 {
        return HostTier::Medium;
    }
    if total_ram_bytes <= HOST_TIER_LOW_RAM_MAX_BYTES
        || logical_cpus <= HOST_TIER_LOW_CPU_MAX
        || (total_ram_bytes <= HOST_TIER_MODEST_RAM_MAX_BYTES
            && logical_cpus <= HOST_TIER_MODEST_CPU_MAX)
    {
        return HostTier::Low;
    }
    if total_ram_bytes >= HOST_TIER_HIGH_RAM_MIN_BYTES && logical_cpus >= HOST_TIER_HIGH_CPU_MIN {
        return HostTier::High;
    }
    HostTier::Medium
}

/// Resolves the concurrent `evb-engine` process cap from logical cores, total
/// physical RAM and effective tier, matching BASE `resolveMainJobBrokerCapacity`.
/// Unknown or zero RAM leaves the CPU bound alone and defaults to `HostTier::Medium`.
pub fn native_process_capacity_for(
    logical_cpus: usize,
    total_ram_bytes: Option<u64>,
    tier: Option<HostTier>,
) -> usize {
    let cpu_count = logical_cpus.max(1);
    let total_memory_bytes = total_ram_bytes.unwrap_or(0);
    let effective_tier = tier.unwrap_or_else(|| detect_host_tier(logical_cpus, total_ram_bytes));

    let memory_process_bound = if total_memory_bytes > 0 {
        let total = total_memory_bytes as f64;
        let min_reserve = (total / 2.0).min(SMALL_HOST_FREE_RESERVE_BYTES as f64);
        let free_reserve = (total * 0.15).clamp(min_reserve, MAX_FREE_RESERVE_BYTES as f64);
        let estimated_resident =
            (NATIVE_PROCESS_MEMORY_BUDGET_BYTES as f64).max(total - free_reserve);
        let bound = (estimated_resident / NATIVE_PROCESS_MEMORY_BUDGET_BYTES as f64).floor();
        if bound >= usize::MAX as f64 {
            usize::MAX
        } else {
            bound as usize
        }
    } else {
        usize::MAX
    };

    let native_processes = 1usize.max((cpu_count / 2).min(memory_process_bound));
    match effective_tier {
        HostTier::Low => native_processes.min(2),
        HostTier::Medium => native_processes.max(2),
        HostTier::High => native_processes.max(3),
    }
}

/// Concurrent `evb-engine` cap combining static RAM policy with live free RAM
/// (reserving 1 GiB headroom). `Some(0)` yields `1`.
pub(crate) fn live_native_process_capacity_for(
    logical_cpus: usize,
    scheduling_total_bytes: Option<u64>,
    available_ram_bytes: Option<u64>,
) -> usize {
    let base = native_process_capacity_for(logical_cpus, scheduling_total_bytes, None);
    let Some(avail) = available_ram_bytes else {
        return base;
    };
    let bound = (avail.saturating_sub(GIB) / NATIVE_PROCESS_MEMORY_BUDGET_BYTES).max(1) as usize;
    base.min(bound).max(1)
}

/// Static host resource tier from logical cores and physical RAM (`EVB_MEMORY_MIB` aware).
pub fn host_tier() -> HostTier {
    let host = crate::ledger::resources::Resources::current();
    detect_host_tier(host.cpus, host.scheduling_memory())
}

/// Engines that may run at once across all windows, bounded by static policy and live free RAM.
pub fn native_process_capacity() -> usize {
    let host = crate::ledger::resources::Resources::current();
    let avail = crate::ledger::resources::memory_override()
        .is_none()
        .then(crate::ledger::host_available_memory_or_last)
        .flatten();
    live_native_process_capacity_for(host.cpus, host.scheduling_memory(), avail)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Queued,
    Running,
    /// A stop was asked for; the worker has not ended yet.
    Stopping,
    Ended,
}

/// Snapshot of one active or queued job for Task Manager sampling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobSummary {
    pub id: JobId,
    pub owner: OwnerId,
    pub kind: String,
    pub input: Option<PathBuf>,
    /// A UI-only document name, never sent to the engine or used for a checkpoint.
    pub display_name: Option<String>,
    pub phase: Phase,
    pub engine_pid: Option<u32>,
    pub progress: Option<(u32, u32)>,
    /// Seconds left, once the job has run long enough to tell.
    pub left: Option<u64>,
}

/// The worker's ending, judged by the supervisor.
enum Ending {
    Completed {
        output: Option<Output>,
        report: Value,
    },
    Failed {
        error: Error,
        retryable: bool,
    },
    Stopped,
}

enum Msg {
    Engine(RunEvent),
    Stop { keep_checkpoint: bool },
}

struct Job {
    spec: Arc<Spec>,
    display_name: Option<String>,
    short: bool,
    /// The memory its running engine may use.
    granted_mb: u64,
    attempt: AttemptId,
    phase: Phase,
    engine_pid: Option<u32>,
    progress: Option<(u32, u32)>,
    estimate: eta::Estimate,
    updates: mpsc::Sender<Update>,
    control: Option<mpsc::Sender<Msg>>,
    forget_on_end: bool,
}

#[derive(Default)]
struct State {
    // Quit owns cancellation, but optional reads never occupy a job slot or appear in prompts.
    probe: Option<Weak<AtomicBool>>,
    next_job: JobId,
    next_attempt: AttemptId,
    jobs: HashMap<JobId, Job>,
    queue: VecDeque<JobId>,
    running: usize,
    closed: bool,
    /// Reports dropped because their attempt was stale or stopped.
    stale: u64,
    sleep_changes: Option<futures::channel::mpsc::Sender<()>>,
    admission_recheck_armed: bool,
    #[cfg(test)]
    admission_recheck_ticks: usize,
}

struct Shared {
    config: Config,
    dynamic_capacity: bool,
    recheck_interval: Duration,
    #[cfg(test)]
    capacity_override: Option<Arc<std::sync::atomic::AtomicUsize>>,
    engine_identity: String,
    checkpoints: Arc<dyn CheckpointStore>,
    state: Mutex<State>,
    settled: Condvar,
    #[cfg(test)]
    report_waiting: (Mutex<usize>, Condvar),
}

/// The process-wide supervisor. Clones share it.
#[derive(Clone)]
pub struct Supervisor {
    shared: Arc<Shared>,
}

impl Supervisor {
    pub(crate) fn probe_language(
        &self,
        request: &Weak<AtomicBool>,
        inputs: &[&Path],
        job: Value,
        deadline: Instant,
    ) -> Option<Value> {
        let scratch = crate::engine::Scratch::create().ok()?;
        if !self.admit_probe(request.clone()) {
            return None;
        }
        let cancel = || {
            request.upgrade().is_none_or(|r| !r.load(Ordering::Relaxed))
                || Instant::now() >= deadline
                || self.probe_interrupted()
        };
        let result = crate::engine::run_cancellable_typed::<Value>(
            &self.shared.config.engine,
            inputs,
            &scratch,
            job,
            &cancel,
            |_| {},
        );
        self.shared.lock().probe = None;
        self.shared.settled.notify_all();
        (!cancel()).then_some(result.ok()?.report)
    }

    /// Optional work never queues or makes a reader's job wait.
    fn admit_probe(&self, request: Weak<AtomicBool>) -> bool {
        let mut state = self.shared.lock();
        if state.closed || state.running != 0 || !state.queue.is_empty() || state.probe.is_some() {
            return false;
        }
        state.probe = Some(request);
        true
    }

    pub(crate) fn probe_interrupted(&self) -> bool {
        let state = self.shared.lock();
        state.closed || state.running != 0 || !state.queue.is_empty()
    }

    /// A supervisor whose checkpoints are directories under `config.root`.
    pub fn new(config: Config) -> Self {
        let checkpoints = Box::new(DirCheckpoints::new(&config.root));
        Self::with_checkpoints(config, checkpoints)
    }

    fn new_app(config: Config) -> Self {
        let checkpoints = Box::new(DirCheckpoints::new(&config.root));
        Self::build(config, checkpoints, true)
    }

    pub fn with_checkpoints(config: Config, checkpoints: Box<dyn CheckpointStore>) -> Self {
        Self::build(config, checkpoints, false)
    }

    fn build(
        config: Config,
        checkpoints: Box<dyn CheckpointStore>,
        dynamic_capacity: bool,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                engine_identity: checkpoint::engine_identity(&config.engine),
                config,
                dynamic_capacity,
                recheck_interval: QUEUED_ADMISSION_RECHECK_INTERVAL,
                #[cfg(test)]
                capacity_override: None,
                checkpoints: checkpoints.into(),
                state: Mutex::new(State::default()),
                settled: Condvar::new(),
                #[cfg(test)]
                report_waiting: (Mutex::new(0), Condvar::new()),
            }),
        }
    }

    /// Re-evaluates queued jobs once after host memory recovers.
    pub fn reconsider_queued(&self) {
        let mut state = self.shared.lock();
        if !state.closed {
            self.shared.admit(&mut state);
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_capacity_override_and_recheck_for_test(
        config: Config,
        capacity: Arc<std::sync::atomic::AtomicUsize>,
        recheck_interval: Duration,
    ) -> Self {
        let checkpoints = Arc::new(DirCheckpoints::new(&config.root));
        Self {
            shared: Arc::new(Shared {
                engine_identity: checkpoint::engine_identity(&config.engine),
                config,
                dynamic_capacity: true,
                recheck_interval,
                capacity_override: Some(capacity),
                checkpoints,
                state: Mutex::new(State::default()),
                settled: Condvar::new(),
                report_waiting: (Mutex::new(0), Condvar::new()),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn admission_recheck_armed_for_test(&self) -> bool {
        self.shared.lock().admission_recheck_armed
    }

    #[cfg(test)]
    pub(crate) fn admission_recheck_ticks_for_test(&self) -> usize {
        self.shared.lock().admission_recheck_ticks
    }

    /// A completed job restored from the document owns scratch just like a fresh result.
    pub fn restore_output(&self, bytes: &[u8]) -> io::Result<Output> {
        let holder = OwnedScratch::create(&self.shared.config.root)?;
        let path = holder.path().join("output");
        fs::write(&path, bytes)?;
        Ok(Output {
            path,
            holder: Some(Workspace::Scratch(holder, None)),
        })
    }

    pub fn engine(&self) -> &Path {
        &self.shared.config.engine
    }

    /// Startup cleanup: removes job scratch whose owner ended and
    /// checkpoints untouched for a day. Returns both counts.
    pub fn sweep(&self) -> (usize, usize) {
        (
            scratch::sweep(&self.shared.config.root),
            self.shared.checkpoints.sweep(checkpoint::MAX_AGE),
        )
    }

    /// Queues a job. Reports go to `updates`.
    pub fn submit(&self, spec: Spec, updates: mpsc::Sender<Update>) -> Result<JobId, Error> {
        self.submit_named(spec, updates, None, false)
    }

    fn submit_named(
        &self,
        spec: Spec,
        updates: mpsc::Sender<Update>,
        display_name: Option<String>,
        short: bool,
    ) -> Result<JobId, Error> {
        let mut state = self.shared.lock();
        if state.closed {
            return Err(Error::new("shutting-down", "the application is quitting"));
        }
        let queued = |state: &State, owner: Option<OwnerId>| {
            state
                .queue
                .iter()
                .filter(|id| owner.is_none_or(|owner| state.jobs[id].spec.owner == owner))
                .count()
        };
        if queued(&state, None) >= MAX_QUEUED
            || queued(&state, Some(spec.owner)) >= MAX_QUEUED_PER_OWNER
        {
            return Err(Error::new("queue-full", "too many jobs are waiting"));
        }
        state.next_job += 1;
        state.next_attempt += 1;
        let id = state.next_job;
        let job = Job {
            spec: Arc::new(spec),
            display_name,
            short,
            granted_mb: 0,
            attempt: state.next_attempt,
            phase: Phase::Queued,
            engine_pid: None,
            progress: None,
            estimate: Default::default(),
            updates,
            control: None,
            forget_on_end: false,
        };
        state.jobs.insert(id, job);
        state.queue.push_back(id);
        self.shared.admit(&mut state);
        Ok(id)
    }

    /// Stops a job and discards its checkpoint. `Cancelled` follows once
    /// its engine is gone. False when the job had already ended.
    pub fn cancel(&self, id: JobId) -> bool {
        let mut state = self.shared.lock();
        self.shared.stop(&mut state, id, false)
    }

    /// Starts a new attempt of an ended job. A checkpoint its earlier
    /// attempt kept is resumed. Returns the new attempt.
    pub fn retry(&self, id: JobId) -> Result<AttemptId, Error> {
        let mut state = self.shared.lock();
        if state.closed {
            return Err(Error::new("shutting-down", "the application is quitting"));
        }
        state.next_attempt += 1;
        let attempt = state.next_attempt;
        let Some(job) = state
            .jobs
            .get_mut(&id)
            .filter(|job| job.phase == Phase::Ended)
        else {
            return Err(Error::new("busy", "the job has not ended"));
        };
        job.attempt = attempt;
        job.phase = Phase::Queued;
        job.engine_pid = None;
        job.progress = None;
        job.estimate = Default::default();
        state.queue.push_back(id);
        self.shared.admit(&mut state);
        Ok(attempt)
    }

    /// Admits jobs again after a quit was held.
    #[cfg(test)]
    pub fn reopen(&self) {
        self.shared.lock().closed = false;
    }

    /// Closes admission and stops every job. `keep_checkpoints` keeps the
    /// checkpoints of running attempts for a retry in the next session, as
    /// shutdown preservation does. Returns false when an engine was still
    /// running at `deadline`.
    pub fn stop_all(&self, keep_checkpoints: bool, deadline: Instant) -> bool {
        let mut state = self.shared.lock();
        state.closed = true;
        if let Some(request) = state.probe.as_ref().and_then(Weak::upgrade) {
            request.store(false, Ordering::Relaxed);
        }
        let ids: Vec<_> = state.jobs.keys().copied().collect();
        for id in ids {
            self.shared.stop(&mut state, id, keep_checkpoints);
        }
        self.shared.settled.notify_all();
        while state.running > 0 || state.probe.is_some() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            state = self
                .shared
                .settled
                .wait_timeout(state, left)
                .unwrap_or_else(|poison| poison.into_inner())
                .0;
        }
        true
    }

    /// How many reports were dropped as stale.
    pub fn stale_reports(&self) -> u64 {
        self.shared.lock().stale
    }

    /// How many engines run now.
    #[cfg(test)]
    pub fn running(&self) -> usize {
        self.shared.lock().running
    }

    /// A bounded wake-up, not a second job ledger. Read the current phases after waking.
    pub fn sleep_changes(&self) -> futures::channel::mpsc::Receiver<()> {
        let (mut tx, rx) = futures::channel::mpsc::channel(0);
        let mut state = self.shared.lock();
        let _ = tx.try_send(());
        state.sleep_changes = Some(tx);
        rx
    }

    /// Whether a job runs that a user may leave alone. Reads and previews for a view are short.
    pub fn prevents_idle_sleep(&self) -> bool {
        self.shared.lock().jobs.values().any(|job| {
            matches!(job.phase, Phase::Running | Phase::Stopping)
                && match job.spec.job["kind"].as_str() {
                    Some(
                        "ocr" | "ocr-pages" | "ocr-write" | "images-to-pdf" | "djvu-to-pdf"
                        | "image-export" | "optimize" | "scan-detect",
                    ) => true,
                    Some("scan-convert") => job.spec.job["options"]["preview"].is_null(),
                    _ => false,
                }
        })
    }

    /// Snapshot of every queued, running, or stopping job for Task Manager sampling.
    pub fn active_jobs(&self) -> Vec<JobSummary> {
        let state = self.shared.lock();
        let mut out: Vec<JobSummary> = state
            .jobs
            .iter()
            .filter(|(_, job)| job.phase != Phase::Ended)
            .map(|(&id, job)| JobSummary {
                id,
                owner: job.spec.owner,
                kind: job.spec.job["kind"].as_str().unwrap_or_default().to_owned(),
                input: job.spec.inputs.first().cloned(),
                display_name: job.display_name.clone(),
                phase: job.phase,
                engine_pid: job.engine_pid,
                progress: job.progress,
                left: job.estimate.left(),
            })
            .collect();
        out.sort_by_key(|j| j.id);
        out
    }

    /// Runs one job to its end on the calling thread: its output and report, or why not (`None`
    /// when it was stopped). `stop` cancels it whenever it is asked, before or during the run.
    pub fn run(
        &self,
        spec: Spec,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Option<Output>, Value), Option<Error>> {
        self.run_with_progress(spec, stop, &mut |p, _| progress(p.completed, p.total))
    }

    /// Runs a short read the user waits for, such as the one a Save needs first. It goes before
    /// the queued jobs and never waits for a long one: when all places are taken, one short job at
    /// a time runs beside them.
    pub fn run_short(
        &self,
        spec: Spec,
        stop: &Stop,
    ) -> Result<(Option<Output>, Value), Option<Error>> {
        self.run_with_progress_named(spec, None, true, stop, &mut |_, _| {})
    }

    /// The same run with an optional name for Task Manager, not the engine.
    pub fn run_named(
        &self,
        spec: Spec,
        display_name: Option<String>,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Option<Output>, Value), Option<Error>> {
        self.run_with_progress_named(spec, display_name, false, stop, &mut |p, _| {
            progress(p.completed, p.total)
        })
    }

    pub fn run_with_progress(
        &self,
        spec: Spec,
        stop: &Stop,
        progress: &mut dyn FnMut(Progress, Option<combine_progress::Progress>),
    ) -> Result<(Option<Output>, Value), Option<Error>> {
        self.run_with_progress_named(spec, None, false, stop, progress)
    }

    pub(crate) fn run_with_progress_named(
        &self,
        spec: Spec,
        display_name: Option<String>,
        short: bool,
        stop: &Stop,
        progress: &mut dyn FnMut(Progress, Option<combine_progress::Progress>),
    ) -> Result<(Option<Output>, Value), Option<Error>> {
        let (tx, rx) = mpsc::channel();
        let id = self
            .submit_named(spec, tx, display_name, short)
            .map_err(Some)?;
        // The callback can unwind. A running attempt retains its place and
        // sleep request until the engine really exits, even without a waiter.
        struct Waiter<'a>(&'a Supervisor, &'a Stop, JobId);
        impl Drop for Waiter<'_> {
            fn drop(&mut self) {
                let Self(supervisor, stop, id) = *self;
                stop.lock().1 = None;
                let mut state = supervisor.shared.lock();
                supervisor.shared.stop(&mut state, id, false);
                if let Some(job) = state.jobs.get_mut(&id) {
                    if job.phase == Phase::Ended {
                        state.jobs.remove(&id);
                    } else {
                        job.forget_on_end = true;
                    }
                }
            }
        }
        let _waiter = Waiter(self, stop, id);
        {
            let mut slot = stop.lock();
            slot.1 = Some((self.clone(), id));
            if slot.0 {
                self.cancel(id);
            }
        }
        loop {
            let Ok(update) = rx.recv() else {
                break Err(Some(Error::new("protocol", "job ended without a report")));
            };
            match update.report {
                Report::Started { .. } => {}
                Report::Progress(p, at) => progress(p, at),
                Report::Completed { output, report } => break Ok((output, report)),
                Report::Failed { error, .. } => break Err(Some(error)),
                Report::Cancelled => {
                    stop.lock().0 = true;
                    break Err(None);
                }
            }
        }
    }
}

/// Shared cancellation for jobs run one at a time through `Supervisor::run`. A stop request
/// cancels the current job, and cancellation stops any later jobs using the same handle.
#[derive(Clone)]
pub struct Stop {
    slot: Arc<Mutex<StopSlot>>,
    run: u64,
}

impl Default for Stop {
    fn default() -> Self {
        static RUNS: AtomicU64 = AtomicU64::new(1);
        Self {
            slot: Arc::default(),
            run: RUNS.fetch_add(1, Ordering::Relaxed),
        }
    }
}

/// Whether work has been stopped, and the job running now.
type StopSlot = (
    bool,
    Option<(Supervisor, JobId)>,
    Option<(files::Cancel, futures::channel::oneshot::Sender<()>)>,
);

impl Stop {
    fn lock(&self) -> MutexGuard<'_, StopSlot> {
        self.slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn stop(&self) {
        self.interrupt(false);
    }

    pub(crate) fn interrupt(&self, keep_checkpoint: bool) {
        let mut slot = self.lock();
        slot.0 = true;
        if let Some((queued, wake)) = slot.2.take() {
            queued.cancel();
            let _ = wake.send(());
        }
        if let Some((supervisor, id)) = &slot.1 {
            supervisor
                .shared
                .stop(&mut supervisor.shared.lock(), *id, keep_checkpoint);
        }
    }

    pub(crate) fn file<T>(
        &self,
        answer: files::Answer<T>,
    ) -> impl std::future::Future<Output = Option<T>> + use<T> {
        let (cancel, work) = answer.cancellable();
        let (tx, rx) = futures::channel::oneshot::channel();
        let slot = self.slot.clone();
        let live = {
            let mut guard = self.lock();
            if guard.0 {
                cancel.cancel();
                false
            } else {
                guard.2 = Some((cancel, tx));
                true
            }
        };
        async move {
            if !live {
                return None;
            }
            let result = match futures::future::select(work, rx).await {
                futures::future::Either::Left((got, _)) => got,
                futures::future::Either::Right(_) => None,
            };
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            guard.2 = None;
            if guard.0 { None } else { result }
        }
    }

    pub fn stopped(&self) -> bool {
        self.lock().0
    }

    /// The same estimate Task Manager reads, for the job currently using this handle.
    pub(crate) fn left(&self) -> Option<u64> {
        let slot = self.lock();
        let (supervisor, id) = slot.1.as_ref()?;
        supervisor.shared.lock().jobs.get(id)?.estimate.left()
    }

    /// Names the run this handle belongs to. No other run of the process has the same number.
    pub fn run(&self) -> u64 {
        self.run
    }

    /// Whether both handles stop the same run.
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.slot, &other.slot)
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    #[cfg_attr(not(test), allow(unused_variables))]
    fn send_to(id: JobId, job: &Job, report: Report) {
        let _ = job.updates.send(Update {
            #[cfg(test)]
            job: id,
            #[cfg(test)]
            attempt: job.attempt,
            report,
        });
    }

    fn stop(&self, state: &mut State, id: JobId, keep_checkpoint: bool) -> bool {
        let Some(job) = state.jobs.get_mut(&id) else {
            return false;
        };
        match job.phase {
            Phase::Queued => {
                job.phase = Phase::Ended;
                Self::send_to(id, job, Report::Cancelled);
                state.queue.retain(|queued| *queued != id);
                if state.queue.is_empty() && state.admission_recheck_armed {
                    self.settled.notify_all();
                }
                true
            }
            Phase::Running => {
                job.phase = Phase::Stopping;
                if let Some(control) = &job.control {
                    let _ = control.send(Msg::Stop { keep_checkpoint });
                }
                true
            }
            Phase::Stopping => true,
            Phase::Ended => false,
        }
    }

    fn effective_max_running(&self) -> usize {
        #[cfg(test)]
        if let Some(override_cap) = &self.capacity_override {
            return override_cap.load(Ordering::Relaxed).max(1);
        }
        if self.dynamic_capacity {
            native_process_capacity().max(1)
        } else {
            self.config.max_running.max(1)
        }
    }

    /// Takes the next job that may start: short ones first, and with all places taken only a short
    /// one while no other runs.
    fn next(state: &mut State, is_full: bool) -> Option<JobId> {
        let runs_short = || {
            state
                .jobs
                .values()
                .any(|job| job.short && matches!(job.phase, Phase::Running | Phase::Stopping))
        };
        let short = state
            .queue
            .iter()
            .position(|id| state.jobs.get(id).is_some_and(|job| job.short))
            .filter(|_| !is_full || !runs_short());
        match short {
            Some(at) => state.queue.remove(at),
            None if is_full => None,
            None => state.queue.pop_front(),
        }
    }

    /// What the next job may use. One beyond the limit leaves the running jobs the memory they
    /// were promised, down to what reads an ordinary file.
    fn budget(state: &State, is_full: bool) -> JobBudget {
        const LEAST_MB: u64 = 512;
        let active_jobs = state.running + 1;
        let mut budget = run_budget(active_jobs);
        if is_full {
            let granted = state.jobs.values().map(|job| job.granted_mb).sum::<u64>();
            let left = budget
                .memory_mb
                .saturating_sub(granted / active_jobs as u64);
            budget.memory_mb = left.max(LEAST_MB.min(budget.memory_mb));
        }
        budget
    }

    /// Starts queued jobs while the limit allows.
    fn admit(self: &Arc<Self>, state: &mut State) {
        while !state.queue.is_empty() {
            // The budget must use the capacity that admitted this job.
            let is_full = state.running >= self.effective_max_running();
            let Some(id) = Self::next(state, is_full) else {
                break;
            };
            let budget = Self::budget(state, is_full);
            let Some(job) = state.jobs.get_mut(&id) else {
                continue;
            };
            let (control, inbox) = mpsc::channel();
            job.phase = Phase::Running;
            job.granted_mb = budget.memory_mb;
            job.control = Some(control.clone());
            let attempt = job.attempt;
            let spec = job.spec.clone();
            let shared = self.clone();
            let spawned = thread::Builder::new()
                .name(format!("evb-job-{id}"))
                .spawn(move || {
                    let ending = shared.run_attempt(id, attempt, &spec, budget, control, inbox);
                    shared.end(id, attempt, ending);
                });
            match spawned {
                Ok(_) => state.running += 1,
                Err(error) => {
                    job.phase = Phase::Ended;
                    job.granted_mb = 0;
                    job.control = None;
                    let error = Error::from(error);
                    Self::send_to(
                        id,
                        job,
                        Report::Failed {
                            error,
                            retryable: true,
                        },
                    );
                }
            }
        }
        if state.queue.is_empty() {
            if state.admission_recheck_armed {
                self.settled.notify_all();
            }
        } else {
            self.maybe_arm_admission_recheck(state);
        }
        if let Some(changes) = &mut state.sleep_changes {
            let _ = changes.try_send(());
        }
    }

    fn maybe_arm_admission_recheck(self: &Arc<Self>, state: &mut State) {
        if !self.dynamic_capacity
            || state.closed
            || state.queue.is_empty()
            || state.admission_recheck_armed
        {
            return;
        }
        state.admission_recheck_armed = true;
        let (weak, interval) = (Arc::downgrade(self), self.recheck_interval);
        let spawned = thread::Builder::new()
            .name("evb-job-admission".into())
            .spawn(move || {
                while let Some(shared) = weak.upgrade() {
                    let mut state = shared.lock();
                    if state.closed || state.queue.is_empty() {
                        state.admission_recheck_armed = false;
                        return;
                    }
                    let (mut state, wait) = shared
                        .settled
                        .wait_timeout(state, interval)
                        .unwrap_or_else(|e| e.into_inner());
                    if state.closed || state.queue.is_empty() {
                        state.admission_recheck_armed = false;
                        return;
                    }
                    if wait.timed_out() {
                        #[cfg(test)]
                        {
                            state.admission_recheck_ticks += 1;
                        }
                        shared.admit(&mut state);
                    }
                }
            });
        if spawned.is_err() {
            state.admission_recheck_armed = false;
        }
    }

    /// Forwards a running attempt's report; anything else is stale.
    fn report(&self, id: JobId, attempt: AttemptId, report: impl FnOnce(&mut Job) -> Report) {
        #[cfg(test)]
        {
            let (waiting, notify) = &self.report_waiting;
            *waiting.lock().unwrap_or_else(|e| e.into_inner()) += 1;
            notify.notify_all();
        }
        let mut state = self.lock();
        #[cfg(test)]
        {
            let (waiting, _) = &self.report_waiting;
            *waiting.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        }
        match state.jobs.get_mut(&id) {
            Some(job) if job.attempt == attempt && job.phase == Phase::Running => {
                let report = report(job);
                Self::send_to(id, job, report)
            }
            _ => state.stale += 1,
        }
    }

    /// A completed retained result wins over a late stop.
    fn end(self: &Arc<Self>, id: JobId, attempt: AttemptId, ending: Ending) {
        let mut state = self.lock();
        state.running -= 1;
        if let Some(job) = state.jobs.get_mut(&id).filter(|job| job.attempt == attempt) {
            let stopped = job.phase == Phase::Stopping;
            let retained = matches!(
                job.spec.storage,
                Storage::Result(..) | Storage::Browsing(..) | Storage::Pages
            );
            let report = match ending {
                Ending::Completed { output, report } if !stopped || retained => {
                    Report::Completed { output, report }
                }
                Ending::Failed { error, retryable } if !stopped => {
                    Report::Failed { error, retryable }
                }
                _ => Report::Cancelled,
            };
            job.phase = Phase::Ended;
            job.granted_mb = 0;
            job.engine_pid = None;
            job.progress = None;
            job.control = None;
            if job.forget_on_end {
                state.jobs.remove(&id);
            } else {
                Self::send_to(id, job, report);
            }
        } else {
            state.stale += 1;
        }
        self.admit(&mut state);
        self.settled.notify_all();
    }

    fn run_attempt(
        &self,
        id: JobId,
        attempt: AttemptId,
        spec: &Spec,
        budget: JobBudget,
        control: mpsc::Sender<Msg>,
        inbox: mpsc::Receiver<Msg>,
    ) -> Ending {
        let root = &self.config.root;
        let failed = |error: Error, retryable| {
            crate::engine::log_failed_job(&spec.job, &error);
            Ending::Failed { error, retryable }
        };
        // A resumable job runs in its checkpoint slot when it can claim it.
        let resumable = !matches!(spec.storage, Storage::Scratch);
        let identity = || Identity {
            key: checkpoint::key(&spec.job, &spec.inputs),
            engine: self.engine_identity.clone(),
        };
        let claim = || -> io::Result<Workspace> {
            if let Storage::Browsing(Some(profile), _) = &spec.storage {
                return Workspace::browse(profile, identity(), attempt);
            }
            if let Storage::Result(profile, action) = &spec.storage {
                // Combine never resumes. Reserve its receipt before doing the work,
                // without reading the inputs a second time to key a checkpoint.
                if action["kind"] == "combine" {
                    let id = Identity {
                        key: crate::store::fsio::random_hex(32),
                        engine: self.engine_identity.clone(),
                    };
                    return Workspace::prepare(profile, id, attempt, action);
                }
                match Workspace::prepare(profile, identity(), attempt, action) {
                    Ok(work) => return Ok(work),
                    Err(e) => {
                        crate::app_log::error(&format!("using temporary result storage: {e}"))
                    }
                }
            }
            if resumable && let Ok(Some(slot)) = self.checkpoints.claim(&identity(), attempt) {
                return Ok(Workspace::Checkpoint(self.checkpoints.clone(), slot));
            }
            OwnedScratch::create(root).map(|folder| Workspace::Scratch(folder, None))
        };
        let holder = match claim() {
            Ok(holder) => holder,
            Err(e) => return failed(e.into(), true),
        };
        let resumed = matches!(&holder, Workspace::Checkpoint(_, slot) if slot.resumed);
        let pages = matches!(spec.storage, Storage::Pages);
        let inputs: Vec<&Path> = spec.inputs.iter().map(PathBuf::as_path).collect();
        let events = control;
        let limit = match &spec.storage {
            Storage::Browsing(_, limit) => Some(*limit),
            _ => None,
        };
        let process = match RunProcess::spawn_with_budget(
            &self.config.engine,
            &inputs,
            holder,
            &spec.job,
            budget,
            limit,
            move |event| {
                let _ = events.send(Msg::Engine(event));
            },
        ) {
            Ok(process) => process,
            Err(error) => return failed(error, false),
        };
        let engine = process.id();
        self.report(id, attempt, |job| {
            job.engine_pid = Some(engine);
            Report::Started { resumed, engine }
        });
        let mut combine = (spec.job["kind"] == "images-to-pdf")
            .then(|| combine_progress::Counter::new(inputs.len()));
        let inactivity = self.config.inactivity_timeout;
        let result = loop {
            match inbox.recv_timeout(inactivity) {
                Ok(Msg::Engine(RunEvent::Progress(p))) => self.report(id, attempt, |job| {
                    job.progress = Some((p.completed, p.total));
                    let at = if let Some(counter) = &mut combine {
                        Some(counter.engine(&p, &mut job.estimate, Instant::now()))
                    } else {
                        job.estimate.observe(p.completed, p.total);
                        None
                    };
                    Report::Progress(p, at)
                }),
                Ok(Msg::Engine(RunEvent::Finished(result))) => break result,
                Ok(Msg::Stop { keep_checkpoint }) => {
                    let asked = Instant::now();
                    let Ok(holder) = process.kill() else {
                        return Ending::Stopped;
                    };
                    let gone = asked.elapsed();
                    if pages && !keep_checkpoint {
                        return Ending::Completed {
                            output: Some(Output::of(holder.path().to_owned(), holder)),
                            report: Value::Null,
                        };
                    }
                    // A page cleaned alone is not the book the button resumes.
                    let alone = limit.is_some() && spec.job["options"]["pages"].is_array();
                    holder.release(keep_checkpoint && !alone);
                    let cleaned = asked.elapsed() - gone;
                    crate::app_log::info(&format!(
                        "Engine job {} stopped: process {gone:?}, scratch {cleaned:?}",
                        crate::engine::job_name(&spec.job)
                    ));
                    return Ending::Stopped;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // PR-P07: kill stalled engine after inactivity timeout.
                    if let Ok(holder) = process.kill() {
                        holder.release(resumable && limit.is_none());
                    }
                    return failed(
                        Error::new(
                            "timeout",
                            "The background job stopped reporting progress and timed out.",
                        ),
                        resumable,
                    );
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(Error::new("exited", "the engine reports stopped"));
                }
            }
        };
        let holder = process.finish(&spec.job, &result, &|| inbox.try_recv().is_ok());
        match result {
            Ok(result) => {
                let Ok(holder) = holder else {
                    return failed(Error::new("exit", "the engine did not exit"), true);
                };
                let output = if let Some(name) = result.output {
                    let path = holder.path().join(name);
                    if let Workspace::Checkpoint(_, slot) = &holder {
                        slot.finish(&path);
                    } else {
                        scratch::keep_result(holder.path(), &path);
                    }
                    Some(Output::of(path, holder))
                } else if pages {
                    Some(Output::of(holder.path().to_owned(), holder))
                } else {
                    holder.release(false);
                    None
                };
                Ending::Completed {
                    output,
                    report: result.report,
                }
            }
            Err(error) => {
                // A failed or crashed engine keeps its checkpoint for a retry.
                if let Ok(holder) = holder {
                    holder.release(limit.is_none());
                }
                failed(error, resumable && limit.is_none())
            }
        }
    }
}

impl RunScratch for Workspace {
    fn path(&self) -> &Path {
        match self {
            Self::Checkpoint(_, slot) => &slot.dir,
            Self::Scratch(folder, _) => folder.path(),
            #[cfg(test)]
            Self::Barrier(_) => unreachable!(),
        }
    }

    fn unused(self) {
        // No request reached the child. Keep any checkpoint from an earlier attempt.
        self.release(true);
    }

    fn retain(self) {
        match self {
            Self::Checkpoint(_, slot) => slot.hold_until_exit(),
            Self::Scratch(folder, edits) => {
                folder.retain();
                if let Some(edits) = edits {
                    edits.retain();
                }
            }
            #[cfg(test)]
            Self::Barrier(_) => unreachable!(),
        }
    }
}

impl Workspace {
    fn release(self, keep: bool) {
        match self {
            Self::Checkpoint(store, slot) => store.settle(slot, keep),
            Self::Scratch(folder, edits) => drop((edits, folder)),
            #[cfg(test)]
            Self::Barrier(done) => {
                let _ = done.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix, not(target_os = "macos")))]
#[test]
fn a_folder_for_scratch_that_cannot_be_made_is_told_from_missing_tools() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    fs::write(&file, b"").unwrap();
    assert!(is_root_unavailable(&own_root(&file).unwrap_err()));
    assert!(!is_root_unavailable(&io::ErrorKind::NotFound.into()));
    own_root(&dir.path().join("jobs")).unwrap();
}

#[cfg(test)]
#[test]
fn an_unconfirmed_probe_cannot_extend_the_shutdown_deadline() {
    let supervisor = Supervisor::new(Config::for_app().unwrap());
    let request = Arc::new(AtomicBool::new(true));
    assert!(supervisor.admit_probe(Arc::downgrade(&request)));
    assert!(!supervisor.admit_probe(Weak::new()));
    assert!(!supervisor.stop_all(true, Instant::now()));
    assert!(!request.load(Ordering::Relaxed));
    assert!(!supervisor.admit_probe(Weak::new()));
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn host_tier_detection_matches_base_thresholds() {
        assert_eq!(detect_host_tier(0, Some(16 * GIB)), HostTier::Medium);
        assert_eq!(detect_host_tier(8, None), HostTier::Medium);
        assert_eq!(detect_host_tier(8, Some(0)), HostTier::Medium);

        assert_eq!(detect_host_tier(8, Some(8 * GIB)), HostTier::Low);
        assert_eq!(detect_host_tier(2, Some(32 * GIB)), HostTier::Low);
        assert_eq!(detect_host_tier(4, Some(12 * GIB)), HostTier::Low);

        assert_eq!(detect_host_tier(6, Some(12 * GIB)), HostTier::Medium);
        assert_eq!(detect_host_tier(4, Some(16 * GIB)), HostTier::Medium);
        assert_eq!(detect_host_tier(6, Some(16 * GIB)), HostTier::Medium);
        assert_eq!(detect_host_tier(8, Some(12 * GIB)), HostTier::Medium);

        assert_eq!(detect_host_tier(8, Some(16 * GIB)), HostTier::High);
        assert_eq!(detect_host_tier(11, Some(36 * GIB)), HostTier::High);
        assert_eq!(detect_host_tier(64, Some(16 * GIB)), HostTier::High);
    }

    #[test]
    fn native_process_capacity_matches_base_job_broker_vectors() {
        // BASE jobBroker.test.ts vectors.
        assert_eq!(
            native_process_capacity_for(2, Some(4 * GIB), None),
            1,
            "4 GiB, 2 cores (low)"
        );
        assert_eq!(
            native_process_capacity_for(8, Some(8 * GIB), None),
            2,
            "8 GiB, 8 cores (low tier cap)"
        );
        assert_eq!(
            native_process_capacity_for(8, Some(16 * GIB), Some(HostTier::Medium)),
            4,
            "16 GiB, 8 cores (medium)"
        );
        assert_eq!(
            native_process_capacity_for(11, Some(36 * GIB), None),
            5,
            "36 GiB, 11 cores (high)"
        );
        assert_eq!(
            native_process_capacity_for(64, Some(16 * GIB), None),
            27,
            "16 GiB, 64 cores (memory bound 13.6 GiB / 512 MiB = 27)"
        );
    }

    #[test]
    fn memory_bound_and_tier_floors_apply_at_extremes() {
        // Memory bound overrides abundant cores on very small RAM.
        assert_eq!(native_process_capacity_for(16, Some(GIB), None), 1);
        assert_eq!(native_process_capacity_for(16, Some(2 * GIB), None), 2);
        // Low tier caps high-core 8 GiB hosts at 2 even though core & memory bounds allow 4.
        assert_eq!(native_process_capacity_for(16, Some(8 * GIB), None), 2);
        // Medium tier raises a 3-core 16 GiB host from floor(3/2)=1 to floor 2.
        assert_eq!(native_process_capacity_for(3, Some(16 * GIB), None), 2);
        // High tier enforces a floor of 3 even when overridden on a 4-core host.
        assert_eq!(
            native_process_capacity_for(4, Some(16 * GIB), Some(HostTier::High)),
            3
        );
        // Unknown RAM falls back to medium tier with CPU bound only (floor 2).
        assert_eq!(native_process_capacity_for(2, None, None), 2);
        assert_eq!(native_process_capacity_for(12, None, None), 6);
        assert_eq!(native_process_capacity_for(0, Some(0), None), 2);
        // Host query always produces a positive bound.
        assert!(native_process_capacity() >= 1);
    }

    #[test]
    fn live_capacity_adapts_to_available_memory() {
        // 16 GiB 8-core host with 7.5 GiB free keeps full 4-process capacity.
        let seven_half = (7 * GIB) + (GIB / 2);
        assert_eq!(
            live_native_process_capacity_for(8, Some(16 * GIB), Some(seven_half)),
            4
        );

        // Under memory pressure (1.5 GiB or 0 free), process capacity drops to 1.
        let one_half = GIB + (GIB / 2);
        assert_eq!(
            live_native_process_capacity_for(8, Some(16 * GIB), Some(one_half)),
            1
        );
        assert_eq!(
            live_native_process_capacity_for(8, Some(16 * GIB), Some(0)),
            1
        );
        // Expired / unknown available RAM falls back to static capacity.
        assert_eq!(live_native_process_capacity_for(8, Some(16 * GIB), None), 4);
        // Weak 2 GiB host stays at 1 regardless of free RAM.
        assert_eq!(
            live_native_process_capacity_for(2, Some(2 * GIB), Some(GIB)),
            1
        );
    }
}
