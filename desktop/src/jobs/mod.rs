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

use crate::engine::{Error, RUN_EXIT_TIMEOUT, RunEvent, RunProcess, engine_path};
use checkpoint::{CheckpointStore, DirCheckpoints, Identity, Slot};
use scratch::OwnedScratch;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    env, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, mpsc},
    thread,
    time::Instant,
};

/// Queue limits, as at BASE (`jobBroker.ts`).
const MAX_QUEUED: usize = 256;
const MAX_QUEUED_PER_OWNER: usize = 64;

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

/// Where and how many: the engine, the scratch root and the limit on
/// engines running at once across all windows.
pub struct Config {
    pub engine: PathBuf,
    pub root: PathBuf,
    pub max_running: usize,
}

impl Config {
    /// The engine beside this executable and scratch in the temp directory.
    pub fn for_app() -> io::Result<Self> {
        Ok(Self {
            engine: engine_path()?,
            root: env::temp_dir().join("evb-viewer-next-jobs"),
            max_running: native_process_capacity(),
        })
    }
}

/// The process's supervisor, shared by every window: created, and its
/// predecessors' scratch swept, on first use.
pub fn app() -> io::Result<Supervisor> {
    static APP: std::sync::OnceLock<Supervisor> = std::sync::OnceLock::new();
    if let Some(supervisor) = APP.get() {
        return Ok(supervisor.clone());
    }
    let created = Supervisor::new(Config::for_app()?);
    let supervisor = APP.get_or_init(|| created).clone();
    supervisor.sweep();
    Ok(supervisor)
}

/// Engines that may run at once: half the logical cores, at least one, as
/// BASE `resolveMainJobBrokerCapacity` bounds native processes by cores.
pub fn native_process_capacity() -> usize {
    thread::available_parallelism().map_or(1, |cores| (cores.get() / 2).max(1))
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
        Self {
            shared: Arc::new(Shared {
                engine_identity: checkpoint::engine_identity(&config.engine),
                config,
                checkpoints,
                state: Mutex::new(State::default()),
                settled: Condvar::new(),
            }),
        }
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
        while state.running < self.config.max_running.max(1) {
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
            let spawned = thread::Builder::new()
                .name(format!("evb-job-{id}"))
                .spawn(move || {
                    let ending = shared.run_attempt(id, attempt, &spec, control, inbox);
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
        let process = match RunProcess::spawn(
            &self.config.engine,
            &inputs,
            &dir,
            &spec.job,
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
        let result = loop {
            match inbox.recv() {
                Ok(Msg::Engine(RunEvent::Progress { completed, total })) => {
                    self.report(id, attempt, Report::Progress { completed, total })
                }
                Ok(Msg::Engine(RunEvent::Finished(result))) => break result,
                Ok(Msg::Stop { keep_checkpoint }) => {
                    let proven = process.kill().is_ok();
                    self.release(slot, scratch, keep_checkpoint, proven);
                    return Ending::Stopped;
                }
                Err(_) => break Err(Error::new("exited", "the engine reports stopped")),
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
