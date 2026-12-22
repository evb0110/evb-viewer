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
pub mod scratch;
pub mod shutdown;

use crate::engine::{Error, RUN_EXIT_TIMEOUT, RunEvent, RunProcess, engine_path, job_budget};
use crate::shell::settings::PerformanceMode;
use checkpoint::{CheckpointStore, DirCheckpoints, Identity, Slot};
use scratch::OwnedScratch;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    env, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, mpsc},
    thread,
    time::{Duration, Instant},
};

/// Queue limits, as at BASE (`jobBroker.ts`).
const MAX_QUEUED: usize = 256;
const MAX_QUEUED_PER_OWNER: usize = 64;

/// Default per-job inactivity timeout (30 minutes, PR-P07 / Stable `jobBroker.ts`).
pub const DEFAULT_INACTIVITY_TIMEOUT: Duration = Duration::from_secs(30 * 60);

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
    /// Runs in a checkpoint slot so a retry resumes where it stopped.
    pub resumable: bool,
}

/// A finished job's output file. It lives in scratch of its own until this
/// is dropped, so the caller publishes it before that.
pub struct Output {
    pub path: PathBuf,
    _holder: OwnedScratch,
}

#[cfg(test)]
impl Output {
    pub fn for_test(root: &Path) -> Self {
        let holder = OwnedScratch::create(root).expect("test scratch");
        let path = holder.path().join("output");
        Self {
            path,
            _holder: holder,
        }
    }
}

/// What the caller hears about a job, in order, for its current attempt.
pub enum Report {
    Started {
        /// The attempt starts from a checkpoint an earlier one left.
        resumed: bool,
        /// The engine process this attempt owns.
        engine: u32,
    },
    Progress {
        completed: u32,
        total: u32,
    },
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
    pub job: JobId,
    pub attempt: AttemptId,
    pub report: Report,
}

/// Where and how many: the engine, the scratch root, the limit on
/// engines running at once across all windows, and the inactivity timeout.
pub struct Config {
    pub engine: PathBuf,
    pub root: PathBuf,
    pub max_running: usize,
    pub inactivity_timeout: Duration,
}

impl Config {
    /// The engine beside this executable and scratch in the temp directory.
    pub fn for_app() -> io::Result<Self> {
        Ok(Self {
            engine: engine_path()?,
            root: env::temp_dir().join("evb-viewer-next-jobs"),
            max_running: native_process_capacity(),
            inactivity_timeout: DEFAULT_INACTIVITY_TIMEOUT,
        })
    }
}

static APP: std::sync::OnceLock<Supervisor> = std::sync::OnceLock::new();

/// The process's supervisor, shared by every window: created, and its
/// predecessors' scratch swept, on first use.
pub fn app() -> io::Result<Supervisor> {
    if let Some(supervisor) = APP.get() {
        return Ok(supervisor.clone());
    }
    let created = Supervisor::new(Config::for_app()?);
    let supervisor = APP.get_or_init(|| created).clone();
    supervisor.sweep();
    Ok(supervisor)
}

/// The process's supervisor if a job ever used it; shutdown does not create one.
pub fn existing_app() -> Option<Supervisor> {
    APP.get().cloned()
}

/// Refreshes the running app supervisor's process limit after a live
/// `PerformanceMode` preference change (R01 A2).
pub fn refresh_app_capacity() {
    if let Some(supervisor) = APP.get() {
        supervisor.set_max_running(native_process_capacity());
    }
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

/// Resolves the effective host tier from hardware detection and user
/// `PerformanceMode`. Never raises the tier above detected hardware (R01 A2).
pub fn effective_host_tier(
    logical_cpus: usize,
    total_ram_bytes: Option<u64>,
    mode: PerformanceMode,
) -> HostTier {
    let detected = detect_host_tier(logical_cpus, total_ram_bytes);
    match mode {
        PerformanceMode::Low => HostTier::Low,
        PerformanceMode::Medium => match detected {
            HostTier::High => HostTier::Medium,
            other => other,
        },
        PerformanceMode::Auto | PerformanceMode::High => detected,
    }
}

/// Current effective host resource tier from logical cores, effective RAM
/// (cgroup/`EVB_MEMORY_MIB` aware), and `PerformanceMode`.
pub fn host_tier() -> HostTier {
    let logical_cpus = thread::available_parallelism().map_or(1, usize::from);
    effective_host_tier(
        logical_cpus,
        crate::ledger::effective_memory(),
        crate::ledger::performance_mode(),
    )
}

/// Engines that may run at once across all windows, bounded by both cores and
/// effective memory with BASE `resolveMainJobBrokerCapacity` tier caps and floors.
pub fn native_process_capacity() -> usize {
    let logical_cpus = thread::available_parallelism().map_or(1, usize::from);
    let ram = crate::ledger::effective_memory();
    let mode = crate::ledger::performance_mode();
    let tier = effective_host_tier(logical_cpus, ram, mode);
    native_process_capacity_for(logical_cpus, ram, Some(tier))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Queued,
    Running,
    /// A stop was asked for; the worker has not ended yet.
    Stopping,
    Ended,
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
    attempt: AttemptId,
    phase: Phase,
    updates: mpsc::Sender<Update>,
    control: Option<mpsc::Sender<Msg>>,
}

#[derive(Default)]
struct State {
    next_job: JobId,
    next_attempt: AttemptId,
    jobs: HashMap<JobId, Job>,
    queue: VecDeque<JobId>,
    running: usize,
    closed: bool,
    /// Reports dropped because their attempt was stale or stopped.
    stale: u64,
}

struct Shared {
    config: Config,
    max_running: std::sync::atomic::AtomicUsize,
    engine_identity: String,
    checkpoints: Box<dyn CheckpointStore>,
    state: Mutex<State>,
    settled: Condvar,
}

/// The process-wide supervisor. Clones share it.
#[derive(Clone)]
pub struct Supervisor {
    shared: Arc<Shared>,
}

impl Supervisor {
    /// A supervisor whose checkpoints are directories under `config.root`.
    pub fn new(config: Config) -> Self {
        let checkpoints = Box::new(DirCheckpoints::new(&config.root));
        Self::with_checkpoints(config, checkpoints)
    }

    pub fn with_checkpoints(config: Config, checkpoints: Box<dyn CheckpointStore>) -> Self {
        let max_running = std::sync::atomic::AtomicUsize::new(config.max_running.max(1));
        Self {
            shared: Arc::new(Shared {
                engine_identity: checkpoint::engine_identity(&config.engine),
                max_running,
                config,
                checkpoints,
                state: Mutex::new(State::default()),
                settled: Condvar::new(),
            }),
        }
    }

    pub(crate) fn set_max_running(&self, max_running: usize) {
        self.shared
            .max_running
            .store(max_running.max(1), std::sync::atomic::Ordering::Relaxed);
        let mut state = self.shared.lock();
        self.shared.admit(&mut state);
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
            attempt: state.next_attempt,
            phase: Phase::Queued,
            updates,
            control: None,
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

    /// Cancels every job of a closing window.
    pub fn cancel_owner(&self, owner: OwnerId) {
        let mut state = self.shared.lock();
        let ids: Vec<_> = state
            .jobs
            .iter()
            .filter(|(_, job)| job.spec.owner == owner)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.shared.stop(&mut state, id, false);
        }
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
        state.queue.push_back(id);
        self.shared.admit(&mut state);
        Ok(attempt)
    }

    /// Drops an ended job's record. False while it has not ended.
    pub fn forget(&self, id: JobId) -> bool {
        let mut state = self.shared.lock();
        let ended = state
            .jobs
            .get(&id)
            .is_some_and(|job| job.phase == Phase::Ended);
        if ended {
            state.jobs.remove(&id);
        }
        ended
    }

    /// Admits jobs again after a quit was held.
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
        let ids: Vec<_> = state.jobs.keys().copied().collect();
        for id in ids {
            self.shared.stop(&mut state, id, keep_checkpoints);
        }
        while state.running > 0 {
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
    pub fn running(&self) -> usize {
        self.shared.lock().running
    }

    /// Runs one job to its end on the calling thread: its output and report, or why not (`None`
    /// when it was stopped). `stop` cancels it whenever it is asked, before or during the run.
    pub fn run(
        &self,
        spec: Spec,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Option<Output>, Value), Option<Error>> {
        let (tx, rx) = mpsc::channel();
        let id = self.submit(spec, tx).map_err(Some)?;
        {
            let mut slot = stop.lock();
            slot.1 = Some((self.clone(), id));
            if slot.0 {
                self.cancel(id);
            }
        }
        let result = loop {
            let Ok(update) = rx.recv() else {
                break Err(None);
            };
            match update.report {
                Report::Started { .. } => {}
                Report::Progress { completed, total } => progress(completed, total),
                Report::Completed { output, report } => break Ok((output, report)),
                Report::Failed { error, .. } => break Err(Some(error)),
                Report::Cancelled => break Err(None),
            }
        };
        stop.lock().1 = None;
        self.forget(id);
        result
    }
}

/// A caller's stop for the jobs it runs with `Supervisor::run`, one at a time. Once asked, it
/// cancels the job running now and every later one. Clones share it.
#[derive(Clone, Default)]
pub struct Stop {
    slot: Arc<Mutex<StopSlot>>,
}

/// Whether a stop was asked for, and the job running now.
type StopSlot = (bool, Option<(Supervisor, JobId)>);

impl Stop {
    fn lock(&self) -> MutexGuard<'_, StopSlot> {
        self.slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn stop(&self) {
        let mut slot = self.lock();
        slot.0 = true;
        if let Some((supervisor, id)) = &slot.1 {
            supervisor.cancel(*id);
        }
    }

    pub fn stopped(&self) -> bool {
        self.lock().0
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn send_to(id: JobId, job: &Job, report: Report) {
        let _ = job.updates.send(Update {
            job: id,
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

    /// Starts queued jobs while the limit allows.
    fn admit(self: &Arc<Self>, state: &mut State) {
        while state.running
            < self
                .max_running
                .load(std::sync::atomic::Ordering::Relaxed)
                .max(1)
        {
            let Some(id) = state.queue.pop_front() else {
                return;
            };
            let Some(job) = state.jobs.get_mut(&id) else {
                continue;
            };
            let (control, inbox) = mpsc::channel();
            job.phase = Phase::Running;
            job.control = Some(control.clone());
            let attempt = job.attempt;
            let spec = job.spec.clone();
            let shared = self.clone();
            let active_jobs = state.running + 1;
            let spawned = thread::Builder::new()
                .name(format!("evb-job-{id}"))
                .spawn(move || {
                    let ending =
                        shared.run_attempt(id, attempt, &spec, active_jobs, control, inbox);
                    shared.end(id, attempt, ending);
                });
            match spawned {
                Ok(_) => state.running += 1,
                Err(error) => {
                    job.phase = Phase::Ended;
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
    }

    /// Forwards a running attempt's report; anything else is stale.
    fn report(&self, id: JobId, attempt: AttemptId, report: Report) {
        let mut state = self.lock();
        match state.jobs.get(&id) {
            Some(job) if job.attempt == attempt && job.phase == Phase::Running => {
                Self::send_to(id, job, report)
            }
            _ => state.stale += 1,
        }
    }

    /// Ends an attempt. A stop asked for before the worker ended wins over
    /// whatever the engine did meanwhile: its output is dropped.
    fn end(self: &Arc<Self>, id: JobId, attempt: AttemptId, ending: Ending) {
        let mut state = self.lock();
        state.running -= 1;
        if let Some(job) = state.jobs.get_mut(&id).filter(|job| job.attempt == attempt) {
            let report = match (job.phase, ending) {
                (Phase::Stopping, _) | (_, Ending::Stopped) => Report::Cancelled,
                (_, Ending::Completed { output, report }) => Report::Completed { output, report },
                (_, Ending::Failed { error, retryable }) => Report::Failed { error, retryable },
            };
            job.phase = Phase::Ended;
            job.control = None;
            Self::send_to(id, job, report);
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
        active_jobs: usize,
        control: mpsc::Sender<Msg>,
        inbox: mpsc::Receiver<Msg>,
    ) -> Ending {
        let root = &self.config.root;
        let failed = |error: Error, retryable| Ending::Failed { error, retryable };
        // A resumable job runs in its checkpoint slot when it can claim it.
        let slot = match spec.resumable {
            true => {
                let identity = Identity {
                    key: checkpoint::key(&spec.job, &spec.inputs),
                    engine: self.engine_identity.clone(),
                };
                self.checkpoints.claim(&identity, attempt).ok().flatten()
            }
            false => None,
        };
        let scratch = match slot {
            Some(_) => None,
            None => match OwnedScratch::create(root) {
                Ok(scratch) => Some(scratch),
                Err(error) => return failed(error.into(), true),
            },
        };
        let dir = match (&slot, &scratch) {
            (Some(slot), _) => slot.dir.clone(),
            (None, Some(scratch)) => scratch.path().to_owned(),
            (None, None) => unreachable!("a slot or scratch"),
        };
        let resumed = slot.as_ref().is_some_and(|slot| slot.resumed);
        let inputs: Vec<&Path> = spec.inputs.iter().map(PathBuf::as_path).collect();
        let events = control;
        let budget = job_budget(active_jobs);
        let process = match RunProcess::spawn_with_budget(
            &self.config.engine,
            &inputs,
            &dir,
            &spec.job,
            budget,
            move |event| {
                let _ = events.send(Msg::Engine(event));
            },
        ) {
            Ok(process) => process,
            Err(error) => {
                // Nothing ran: a slot keeps what an earlier attempt left.
                self.settle(slot, true);
                return failed(error, false);
            }
        };
        let engine = process.id();
        self.report(id, attempt, Report::Started { resumed, engine });
        let inactivity = self.config.inactivity_timeout;
        let result = loop {
            match inbox.recv_timeout(inactivity) {
                Ok(Msg::Engine(RunEvent::Progress { completed, total })) => {
                    self.report(id, attempt, Report::Progress { completed, total })
                }
                Ok(Msg::Engine(RunEvent::Finished(result))) => break result,
                Ok(Msg::Stop { keep_checkpoint }) => {
                    let proven = process.kill().is_ok();
                    self.release(slot, scratch, keep_checkpoint, proven);
                    return Ending::Stopped;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // PR-P07: kill stalled engine after inactivity timeout.
                    let proven = process.kill().is_ok();
                    self.release(slot, scratch, spec.resumable, proven);
                    return failed(
                        Error::new(
                            "timeout",
                            "The background job stopped reporting progress and timed out.",
                        ),
                        spec.resumable,
                    );
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(Error::new("exited", "the engine reports stopped"));
                }
            }
        };
        match result {
            Ok(result) => {
                let proven = process.finish(RUN_EXIT_TIMEOUT).is_ok();
                let output = match result.output {
                    Some(name) if proven => match keep_output(root, &dir.join(name)) {
                        Ok(output) => Some(output),
                        Err(error) => {
                            self.release(slot, scratch, true, proven);
                            return failed(error.into(), true);
                        }
                    },
                    _ => None,
                };
                if !proven {
                    self.release(slot, scratch, true, false);
                    return failed(Error::new("exit", "the engine did not exit"), true);
                }
                self.release(slot, scratch, false, true);
                Ending::Completed {
                    output,
                    report: result.report,
                }
            }
            Err(error) => {
                // A failed or crashed engine keeps its checkpoint for a retry.
                let proven = process.kill().is_ok();
                self.release(slot, scratch, true, proven);
                failed(error, spec.resumable)
            }
        }
    }

    fn settle(&self, slot: Option<Slot>, keep: bool) {
        if let Some(slot) = slot {
            self.checkpoints.settle(slot, keep);
        }
    }

    /// Settles an attempt's workspace once its engine is gone. When its
    /// exit is not proven, everything stays locked until this process ends.
    fn release(
        &self,
        slot: Option<Slot>,
        scratch: Option<OwnedScratch>,
        keep_checkpoint: bool,
        proven: bool,
    ) {
        if !proven {
            if let Some(slot) = slot {
                slot.hold_until_exit();
            }
            if let Some(scratch) = scratch {
                scratch.retain();
            }
            return;
        }
        self.settle(slot, keep_checkpoint);
        drop(scratch);
    }
}

/// Moves a finished output out of the attempt's workspace into scratch of
/// its own, so the workspace can go now and the output when it is used.
fn keep_output(root: &Path, source: &Path) -> io::Result<Output> {
    let holder = OwnedScratch::create(root)?;
    let name = source.file_name().unwrap_or("output".as_ref());
    let path = holder.path().join(name);
    fs::rename(source, &path)?;
    Ok(Output {
        path,
        _holder: holder,
    })
}

#[cfg(test)]
mod tests;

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
    fn effective_host_tier_caps_low_and_medium_without_raising_above_hardware() {
        // Low mode forces HostTier::Low even on 16 GiB / 16 cores.
        assert_eq!(
            effective_host_tier(16, Some(16 * GIB), PerformanceMode::Low),
            HostTier::Low
        );
        // Medium caps High hardware to Medium, but never raises Low hardware.
        assert_eq!(
            effective_host_tier(16, Some(16 * GIB), PerformanceMode::Medium),
            HostTier::Medium
        );
        assert_eq!(
            effective_host_tier(2, Some(2 * GIB), PerformanceMode::Medium),
            HostTier::Low
        );
        // High never raises Low hardware above Low.
        assert_eq!(
            effective_host_tier(2, Some(2 * GIB), PerformanceMode::High),
            HostTier::Low
        );
        assert_eq!(
            effective_host_tier(16, Some(16 * GIB), PerformanceMode::High),
            HostTier::High
        );
    }
}
