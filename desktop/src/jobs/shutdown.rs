//! Shutdown with the three clocks of section 10.3, as at BASE
//! (`electron/bootstrap/shutdown.ts` and `createShutdownPhaseRunners.ts`).
//!
//! Shutdown runs preservation, then best-effort cleanup. Preservation steps
//! run one after another, each bounded by its own timeout, with no global
//! cutoff. Then:
//! - graceful quit arms its clock only once preservation has settled: the
//!   20 s cleanup deadline plus a 3 s force margin;
//! - a fatal shutdown arms 113 s at once: the 90 s preservation term, the
//!   cleanup deadline and the margin;
//! - a system shutdown arms 4.5 s at once and drops any relaunch or update
//!   install that was to follow the quit.
//!
//! A retryable preservation failure holds a graceful quit: no cleanup runs,
//! no clock is armed and the application stays usable.
//!
//! The exit gets the moment by which the process must have ended: the earliest
//! clock still armed, and at most the force margin from then.
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, mpsc},
    thread,
    time::{Duration, Instant},
};

/// The shutdown timings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clocks {
    /// The default bound of one step.
    pub step: Duration,
    /// The shared deadline of the ordinary cleanup steps.
    pub cleanup: Duration,
    /// What a graceful quit adds to the cleanup deadline before it forces exit.
    pub force_margin: Duration,
    /// The preservation term of the fatal deadline.
    pub preservation: Duration,
    pub system: Duration,
}

impl Clocks {
    /// The timings at BASE.
    pub const BASE: Self = Self {
        step: Duration::from_millis(8_000),
        cleanup: Duration::from_millis(20_000),
        force_margin: Duration::from_millis(3_000),
        preservation: Duration::from_millis(90_000),
        system: Duration::from_millis(4_500),
    };

    /// Armed when graceful preservation settles: 23 s at BASE.
    pub fn graceful(&self) -> Duration {
        self.cleanup + self.force_margin
    }

    /// Armed when a fatal shutdown is asked for: 113 s at BASE.
    pub fn fatal(&self) -> Duration {
        self.preservation + self.cleanup + self.force_margin
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reason {
    Graceful,
    RecoveryRelaunch,
    SystemShutdown,
    Fatal,
}

/// What the steps of one shutdown see.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Context {
    pub reason: Reason,
    /// Keep workspace recovery state, set whenever preservation fell short.
    pub preserve_recovery_state: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Clock {
    Graceful,
    Fatal,
    System,
}

/// How the process ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Exit {
    /// Shutdown ran to the end.
    Finished { code: i32 },
    /// A clock fired first.
    Forced { clock: Clock, code: i32 },
}

pub enum StepError {
    Failed(String),
    /// Holds a graceful quit; the user may retry it.
    Retryable(String),
}

type StepRun = Box<dyn FnOnce() -> Result<(), StepError> + Send>;

pub struct Step {
    pub label: &'static str,
    pub run: StepRun,
    /// Overrides `Clocks::step`.
    pub timeout: Option<Duration>,
    /// A cleanup step that runs after the cleanup deadline instead of
    /// sharing it: the log flush, so the timeouts before it reach disk.
    pub after_deadline: bool,
    /// When true, exceeding the step timeout returns `StepError::Retryable` so an ordinary
    /// graceful quit holds instead of exiting while the step is still in flight.
    pub retryable_timeout: bool,
}

impl Step {
    pub fn new(
        label: &'static str,
        run: impl FnOnce() -> Result<(), StepError> + Send + 'static,
    ) -> Self {
        Self {
            label,
            run: Box::new(run),
            timeout: None,
            after_deadline: false,
            retryable_timeout: false,
        }
    }
}

/// What the application runs at shutdown. Cleanup steps are made after
/// preservation, from the context it left.
pub struct Phases {
    pub preservation: Box<dyn Fn(Context) -> Vec<Step> + Send + Sync>,
    pub cleanup: Box<dyn Fn(Context) -> Vec<Step> + Send + Sync>,
    pub log: Box<dyn Fn(&str) + Send + Sync>,
}

type AfterCleanup = Box<dyn FnOnce() + Send>;
type Held = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct State {
    context: Option<Context>,
    running: bool,
    fatal: Option<i32>,
    exited: bool,
    after_cleanup: Option<AfterCleanup>,
    on_held: Option<Held>,
    deadlines: [Option<Instant>; 3],
    watchdog: bool,
    #[cfg(test)]
    clock_override: Option<Instant>,
}

impl State {
    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.clock_override {
            return now;
        }
        Instant::now()
    }
}

struct Inner {
    clocks: Clocks,
    phases: Phases,
    exit: Box<dyn Fn(Exit, Instant) + Send + Sync>,
    state: Mutex<State>,
    wake: Condvar,
}

/// The one shutdown owner of the process.
#[derive(Clone)]
pub struct Coordinator {
    inner: Arc<Inner>,
}

fn slot(clock: Clock) -> usize {
    match clock {
        Clock::Graceful => 0,
        Clock::Fatal => 1,
        Clock::System => 2,
    }
}

impl Coordinator {
    /// `exit` ends the process by the moment it is given; it is called once.
    pub fn new(
        clocks: Clocks,
        phases: Phases,
        exit: impl Fn(Exit, Instant) + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                clocks,
                phases,
                exit: Box::new(exit),
                state: Mutex::new(State::default()),
                wake: Condvar::new(),
            }),
        }
    }

    /// A graceful quit or a recovery relaunch. `after_cleanup` (an update
    /// install or relaunch) runs instead of a plain exit; `on_held` runs if
    /// a retryable preservation failure holds the quit.
    pub fn request_quit(
        &self,
        reason: Reason,
        after_cleanup: Option<AfterCleanup>,
        on_held: Option<Held>,
    ) {
        let mut state = self.inner.lock();
        if state.exited || state.fatal.is_some() {
            return;
        }
        let system = state
            .context
            .is_some_and(|context| context.reason == Reason::SystemShutdown);
        if !system && after_cleanup.is_some() {
            state.after_cleanup = after_cleanup;
        }
        state.on_held = on_held;
        if state.running {
            return;
        }
        let reason = if system {
            Reason::SystemShutdown
        } else {
            reason
        };
        self.inner.start(
            &mut state,
            Context {
                reason,
                preserve_recovery_state: system,
            },
            true,
        );
    }

    pub fn request_fatal(&self, code: i32) {
        let mut state = self.inner.lock();
        if state.exited || state.fatal.is_some() {
            return;
        }
        state.fatal = Some(code);
        state.after_cleanup = None;
        let context = Context {
            reason: Reason::Fatal,
            preserve_recovery_state: true,
        };
        if state.running {
            state.context = Some(context);
        } else {
            self.inner.start(&mut state, context, false);
        }
        self.inner
            .arm(&mut state, Clock::Fatal, self.inner.clocks.fatal());
    }

    pub fn request_system_shutdown(&self) {
        let mut state = self.inner.lock();
        if state.exited {
            return;
        }
        // The process must end: no update install or relaunch follows.
        state.after_cleanup = None;
        if state.running {
            let fatal = state.fatal.is_some();
            if let Some(context) = &mut state.context
                && !fatal
            {
                context.reason = Reason::SystemShutdown;
                context.preserve_recovery_state = true;
            }
        } else if state.fatal.is_none() {
            let context = Context {
                reason: Reason::SystemShutdown,
                preserve_recovery_state: true,
            };
            self.inner.start(&mut state, context, true);
        }
        self.inner
            .arm(&mut state, Clock::System, self.inner.clocks.system);
    }

    #[cfg(test)]
    pub fn any_clock_armed(&self) -> bool {
        self.inner.lock().deadlines.iter().any(Option::is_some)
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn start(self: &Arc<Self>, state: &mut State, context: Context, graceful_clock: bool) {
        state.running = true;
        state.context = Some(context);
        let inner = self.clone();
        thread::Builder::new()
            .name("evb-shutdown".into())
            .spawn(move || inner.run(graceful_clock))
            .expect("the shutdown thread starts");
    }

    fn context(&self) -> Context {
        self.lock().context.expect("a shutdown context")
    }

    fn held(context: Context, retryable: bool) -> bool {
        retryable && matches!(context.reason, Reason::Graceful | Reason::RecoveryRelaunch)
    }

    fn run(self: Arc<Self>, graceful_clock: bool) {
        // Preservation: sequential, each step bounded on its own.
        let mut failed = false;
        let mut retryable = false;
        for step in (self.phases.preservation)(self.context()) {
            if Self::held(self.context(), retryable) {
                break;
            }
            match self.run_step(step, None) {
                Ok(()) => {}
                Err(StepError::Failed(_)) => failed = true,
                Err(StepError::Retryable(_)) => {
                    failed = true;
                    retryable = true;
                }
            }
        }
        {
            let mut state = self.lock();
            let context = state.context.as_mut().expect("a shutdown context");
            if failed {
                context.preserve_recovery_state = true;
                (self.phases.log)("Shutdown preservation was incomplete; retaining recovery state");
            }
            let context = *context;
            if Self::held(context, retryable) && state.fatal.is_none() {
                (self.phases.log)("Graceful quit was held for a retryable preservation failure");
                state.running = false;
                state.context = None;
                state.after_cleanup = None;
                let on_held = state.on_held.take();
                drop(state);
                if let Some(on_held) = on_held {
                    on_held();
                }
                return;
            }
            if graceful_clock {
                self.arm(&mut state, Clock::Graceful, self.clocks.graceful());
            }
        }

        // Cleanup: a shared deadline for the ordinary steps, then the rest.
        let steps = (self.phases.cleanup)(self.context());
        let (late, ordinary): (Vec<_>, Vec<_>) =
            steps.into_iter().partition(|step| step.after_deadline);
        let deadline = Instant::now() + self.clocks.cleanup;
        let count = ordinary.len();
        for (index, step) in ordinary.into_iter().enumerate() {
            let left = deadline.saturating_duration_since(Instant::now());
            let _ = self.run_step(step, Some(left / (count - index) as u32));
        }
        for step in late {
            let _ = self.run_step(step, None);
        }

        let mut state = self.lock();
        if state.exited {
            return;
        }
        if let Some(code) = state.fatal {
            self.finish(state, Exit::Finished { code });
            return;
        }
        let until = self.exit_by(&state);
        state.deadlines = [None; 3];
        let after_cleanup = state.after_cleanup.take();
        state.exited = true;
        drop(state);
        if let Some(after_cleanup) = after_cleanup {
            after_cleanup();
        }
        (self.exit)(Exit::Finished { code: 0 }, until);
    }

    /// Runs a step on its own thread and waits at most its bound. A step
    /// that overruns is left behind; it cannot hold shutdown.
    fn run_step(&self, step: Step, share: Option<Duration>) -> Result<(), StepError> {
        let bound = step.timeout.unwrap_or(self.clocks.step);
        let bound = share.map_or(bound, |share| bound.min(share));
        let retryable_timeout = step.retryable_timeout;
        let (sender, receiver) = mpsc::channel();
        let run = step.run;
        let spawned = thread::Builder::new()
            .name(format!("evb-shutdown-{}", step.label))
            .spawn(move || {
                let _ = sender.send(run());
            });
        let result = match spawned {
            Ok(_) => receiver.recv_timeout(bound).unwrap_or_else(|_| {
                Err(if retryable_timeout {
                    StepError::Retryable("timed out".into())
                } else {
                    StepError::Failed("timed out".into())
                })
            }),
            Err(error) => Err(StepError::Failed(error.to_string())),
        };
        if let Err(StepError::Failed(message) | StepError::Retryable(message)) = &result {
            (self.phases.log)(&format!("Shutdown step {} failed: {message}", step.label));
        }
        result
    }

    /// By when a process that exits now must have ended: its clocks keep counting.
    fn exit_by(&self, state: &State) -> Instant {
        let margin = state.now() + self.clocks.force_margin;
        state
            .deadlines
            .iter()
            .flatten()
            .fold(margin, |until, at| until.min(*at))
    }

    fn finish(&self, mut state: MutexGuard<'_, State>, exit: Exit) {
        let until = self.exit_by(&state);
        state.exited = true;
        state.deadlines = [None; 3];
        drop(state);
        self.wake.notify_all();
        (self.exit)(exit, until);
    }

    /// Arms `clock` once and makes sure the watchdog runs.
    fn arm(self: &Arc<Self>, state: &mut State, clock: Clock, after: Duration) {
        if state.deadlines[slot(clock)].is_none() {
            state.deadlines[slot(clock)] = Some(state.now() + after);
        }
        if !state.watchdog {
            state.watchdog = true;
            let inner = self.clone();
            thread::Builder::new()
                .name("evb-shutdown-clocks".into())
                .spawn(move || inner.watch())
                .expect("the shutdown clock thread starts");
        }
        self.wake.notify_all();
    }

    fn watch(&self) {
        let mut state = self.lock();
        loop {
            if state.exited {
                return;
            }
            let now = state.now();
            let next = [Clock::Graceful, Clock::Fatal, Clock::System]
                .into_iter()
                .filter_map(|clock| state.deadlines[slot(clock)].map(|at| (at, clock)))
                .min_by_key(|(at, _)| *at);
            match next {
                Some((at, clock)) if at <= now => {
                    let code = match clock {
                        Clock::Graceful => 1,
                        Clock::Fatal => state.fatal.unwrap_or(1),
                        Clock::System => i32::from(state.fatal.is_some()),
                    };
                    (self.phases.log)(&format!("Shutdown clock {clock:?} fired; forcing exit"));
                    self.finish(state, Exit::Forced { clock, code });
                    return;
                }
                Some((at, _)) => {
                    state = self
                        .wake
                        .wait_timeout(state, at - now)
                        .unwrap_or_else(|poison| poison.into_inner())
                        .0;
                }
                None => {
                    state = self
                        .wake
                        .wait(state)
                        .unwrap_or_else(|poison| poison.into_inner());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BASE divided by 100, so each clock fires in well under two seconds.
    const SCALED: Clocks = Clocks {
        step: Duration::from_millis(80),
        cleanup: Duration::from_millis(200),
        force_margin: Duration::from_millis(30),
        preservation: Duration::from_millis(900),
        system: Duration::from_millis(45),
    };

    #[test]
    fn the_clocks_are_those_at_base() {
        let base = Clocks::BASE;
        assert_eq!(base.step, Duration::from_secs(8));
        assert_eq!(base.graceful(), Duration::from_secs(23));
        assert_eq!(base.fatal(), Duration::from_secs(113));
        assert_eq!(base.system, Duration::from_millis(4_500));
    }

    struct Run {
        coordinator: Coordinator,
        exits: mpsc::Receiver<(Exit, Instant)>,
        log: Arc<Mutex<Vec<String>>>,
        started: Instant,
    }

    fn run(
        preservation: impl Fn(Context) -> Vec<Step> + Send + Sync + 'static,
        cleanup: impl Fn(Context) -> Vec<Step> + Send + Sync + 'static,
    ) -> Run {
        let (sender, exits) = mpsc::channel();
        let sender = Mutex::new(sender);
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = log.clone();
        let coordinator = Coordinator::new(
            SCALED,
            Phases {
                preservation: Box::new(preservation),
                cleanup: Box::new(cleanup),
                log: Box::new(move |line| lines.lock().unwrap().push(line.to_owned())),
            },
            move |exit, _| {
                let _ = sender.lock().unwrap().send((exit, Instant::now()));
            },
        );
        Run {
            coordinator,
            exits,
            log,
            started: Instant::now(),
        }
    }

    struct Gate {
        steps: mpsc::Receiver<mpsc::Sender<()>>,
        trace: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Gate {
        fn phase(
            labels: &'static [&'static str],
        ) -> (impl Fn(Context) -> Vec<Step> + Send + Sync + 'static, Self) {
            let timeout = Duration::from_secs(10);
            let (entered, steps) = mpsc::channel();
            let trace = Arc::new(Mutex::new(Vec::new()));
            let recorded = trace.clone();
            let phase = move |_: Context| {
                labels
                    .iter()
                    .map(|&label| {
                        let (entered, recorded) = (entered.clone(), recorded.clone());
                        let mut step = Step::new(label, move || {
                            recorded.lock().unwrap().push(label);
                            let (release, resume) = mpsc::channel();
                            if entered.send(release).is_ok() {
                                let _ = resume.recv_timeout(timeout);
                            }
                            Ok(())
                        });
                        step.timeout = Some(timeout);
                        step
                    })
                    .collect()
            };
            (phase, Self { steps, trace })
        }

        fn next(&self) -> mpsc::Sender<()> {
            self.steps
                .recv_timeout(Duration::from_secs(10))
                .expect("preservation step")
        }

        fn trace(&self) -> Vec<&'static str> {
            self.trace.lock().unwrap().clone()
        }
    }

    impl Run {
        fn freeze_clock(&self) {
            self.coordinator.inner.lock().clock_override = Some(self.started);
        }

        fn advance_to(&self, at: Instant) {
            let mut state = self.coordinator.inner.lock();
            assert!(!state.exited);
            state.clock_override = Some(at);
            self.coordinator.inner.wake.notify_all();
        }

        fn fire_clock_during_preservation(
            &self,
            gated: Gate,
            clock: Clock,
            after: Duration,
            first: mpsc::Sender<()>,
        ) -> Exit {
            let deadline = self.started + after;
            assert_eq!(
                self.coordinator.inner.lock().deadlines[slot(clock)],
                Some(deadline)
            );
            self.advance_to(self.started + after / 2);
            first.send(()).unwrap();
            let stalled = gated.next();
            self.advance_to(deadline);
            let (exit, _) = self.exit();
            assert_eq!(gated.trace(), ["p0", "p1"]);
            drop(gated);
            let _ = stalled.send(());
            exit
        }

        fn exit(&self) -> (Exit, Duration) {
            let (exit, at) = self
                .exits
                .recv_timeout(Duration::from_secs(10))
                .expect("an exit");
            // Exactly one exit.
            assert!(self.exits.recv_timeout(Duration::from_millis(300)).is_err());
            (exit, at - self.started)
        }
    }

    #[test]
    fn graceful_preservation_has_no_global_cutoff() {
        // Five preservation steps advance past the 230 ms graceful clock; that
        // clock is armed only once all preservation steps settle.
        let (preservation, gated) = Gate::phase(&["p0", "p1", "p2", "p3", "p4"]);
        let cleanup_trace = gated.trace.clone();
        let run = run(preservation, move |_| {
            let cleanup_trace = cleanup_trace.clone();
            vec![Step::new("cleanup", move || {
                cleanup_trace.lock().unwrap().push("cleanup");
                Ok(())
            })]
        });
        run.freeze_clock();
        run.coordinator.request_quit(Reason::Graceful, None, None);
        for step_index in 1..=5 {
            let release = gated.next();
            assert_eq!(
                run.coordinator.inner.lock().deadlines[slot(Clock::Graceful)],
                None
            );
            run.advance_to(run.started + Duration::from_millis(70 * step_index));
            release.send(()).unwrap();
        }
        assert_eq!(run.exit().0, Exit::Finished { code: 0 });
        assert_eq!(gated.trace(), ["p0", "p1", "p2", "p3", "p4", "cleanup"]);
    }

    #[test]
    fn the_graceful_clock_counts_from_settled_preservation() {
        // Hold each phase at its entry until the test advances the clock.
        // The only real timeout is a backstop for a missing transition.
        let timeout = Duration::from_secs(10);
        let (entered, phase) = mpsc::channel();
        let pause = move |_: Context| {
            let (release, resume) = mpsc::channel();
            entered.send(release).unwrap();
            resume.recv_timeout(timeout).unwrap();
            Vec::new()
        };
        let run = run(pause.clone(), pause);
        let inner = &run.coordinator.inner;
        inner.lock().clock_override = Some(run.started);
        run.coordinator.request_quit(Reason::Graceful, None, None);

        let preservation = phase.recv_timeout(timeout).expect("preservation");
        let settled = run.started + Duration::from_secs(5);
        {
            let mut state = inner.lock();
            assert_eq!(state.deadlines[slot(Clock::Graceful)], None);
            state.clock_override = Some(settled);
        }
        preservation.send(()).unwrap();

        let cleanup = phase.recv_timeout(timeout).expect("cleanup");
        {
            let mut state = inner.lock();
            let deadline = settled + SCALED.graceful();
            assert_eq!(state.deadlines[slot(Clock::Graceful)], Some(deadline));
            assert!(!state.exited);
            state.clock_override = Some(deadline);
            inner.wake.notify_all();
        }
        let (exit, _) = run.exit();
        cleanup.send(()).unwrap();
        assert_eq!(
            exit,
            Exit::Forced {
                clock: Clock::Graceful,
                code: 1
            }
        );
    }

    #[test]
    fn the_fatal_clock_bounds_a_stalled_preservation() {
        let (preservation, gated) = Gate::phase(&["p0", "p1", "p2"]);
        let run = run(preservation, |_| Vec::new());
        run.freeze_clock();
        run.coordinator.request_fatal(7);
        let first = gated.next();
        let exit = run.fire_clock_during_preservation(gated, Clock::Fatal, SCALED.fatal(), first);
        assert_eq!(
            exit,
            Exit::Forced {
                clock: Clock::Fatal,
                code: 7
            }
        );
        assert!(
            run.log
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("Fatal"))
        );
    }

    #[test]
    fn a_fatal_shutdown_that_settles_exits_with_its_code() {
        let run = run(
            |context| {
                assert_eq!(
                    context,
                    Context {
                        reason: Reason::Fatal,
                        preserve_recovery_state: true
                    }
                );
                vec![Step::new("preserve", || Ok(()))]
            },
            |_| Vec::new(),
        );
        run.coordinator.request_fatal(3);
        assert_eq!(run.exit().0, Exit::Finished { code: 3 });
    }

    #[test]
    fn the_system_clock_fires_and_drops_the_relaunch() {
        let relaunched = Arc::new(Mutex::new(false));
        let flag = relaunched.clone();
        let (preservation, gated) = Gate::phase(&["p0", "p1", "p2"]);
        let run = run(preservation, |_| Vec::new());
        run.freeze_clock();
        run.coordinator.request_quit(
            Reason::RecoveryRelaunch,
            Some(Box::new(move || *flag.lock().unwrap() = true)),
            None,
        );
        let first = gated.next();
        run.coordinator.request_system_shutdown();
        let exit = run.fire_clock_during_preservation(gated, Clock::System, SCALED.system, first);
        assert_eq!(
            exit,
            Exit::Forced {
                clock: Clock::System,
                code: 0
            }
        );
        assert!(!*relaunched.lock().unwrap());
    }

    /// Preservation ends 4 s after the system asked: the exit has the half second that is left, not a
    /// margin of its own.
    #[test]
    fn the_exit_after_a_late_preservation_keeps_the_system_clock() {
        let timeout = Duration::from_secs(10);
        let (entered, phase) = mpsc::channel();
        let (sender, exits) = mpsc::channel();
        let coordinator = Coordinator::new(
            Clocks::BASE,
            Phases {
                preservation: Box::new(move |_| {
                    let (release, resume) = mpsc::channel();
                    entered.send(release).unwrap();
                    resume.recv_timeout(timeout).unwrap();
                    Vec::new()
                }),
                cleanup: Box::new(|_| Vec::new()),
                log: Box::new(|_| {}),
            },
            move |exit, until| sender.send((exit, until)).unwrap(),
        );
        let started = Instant::now();
        coordinator.inner.lock().clock_override = Some(started);
        coordinator.request_system_shutdown();
        let preservation = phase.recv_timeout(timeout).expect("preservation");
        coordinator.inner.lock().clock_override = Some(started + Duration::from_secs(4));
        preservation.send(()).unwrap();
        let (exit, until) = exits.recv_timeout(timeout).expect("an exit");
        assert_eq!(exit, Exit::Finished { code: 0 });
        assert_eq!(until - started, Clocks::BASE.system);
    }

    #[test]
    fn a_settled_system_shutdown_preserves_and_skips_the_install() {
        let installed = Arc::new(Mutex::new(false));
        let flag = installed.clone();
        let seen = Arc::new(Mutex::new(None));
        let context_seen = seen.clone();
        let (preservation, gated) = Gate::phase(&["p0"]);
        let run = run(preservation, move |context| {
            *context_seen.lock().unwrap() = Some(context);
            Vec::new()
        });
        run.freeze_clock();
        run.coordinator.request_quit(
            Reason::Graceful,
            Some(Box::new(move || *flag.lock().unwrap() = true)),
            None,
        );
        let step = gated.next();
        run.coordinator.request_system_shutdown();
        step.send(()).unwrap();
        assert_eq!(run.exit().0, Exit::Finished { code: 0 });
        assert_eq!(gated.trace(), ["p0"]);
        assert!(!*installed.lock().unwrap());
        assert_eq!(
            *seen.lock().unwrap(),
            Some(Context {
                reason: Reason::SystemShutdown,
                preserve_recovery_state: true
            })
        );
    }

    #[test]
    fn a_retryable_failure_holds_the_quit_and_a_later_quit_runs() {
        let attempts = Arc::new(Mutex::new(0));
        let count = attempts.clone();
        let cleaned = Arc::new(Mutex::new(0));
        let cleanups = cleaned.clone();
        let run = run(
            move |_| {
                let mut attempts = count.lock().unwrap();
                *attempts += 1;
                let first = *attempts == 1;
                vec![
                    Step::new("save", move || match first {
                        true => Err(StepError::Retryable("the disk is full".into())),
                        false => Ok(()),
                    }),
                    Step::new("never-after-a-hold", move || {
                        assert!(!first);
                        Ok(())
                    }),
                ]
            },
            move |_| {
                *cleanups.lock().unwrap() += 1;
                Vec::new()
            },
        );
        let (held, was_held) = mpsc::channel();
        run.coordinator.request_quit(
            Reason::Graceful,
            None,
            Some(Box::new(move || held.send(()).unwrap())),
        );
        was_held
            .recv_timeout(Duration::from_secs(5))
            .expect("the quit is held");
        assert!(
            run.exits.recv_timeout(Duration::from_millis(400)).is_err(),
            "no clock fires"
        );
        assert_eq!(*cleaned.lock().unwrap(), 0);
        run.coordinator.request_quit(Reason::Graceful, None, None);
        assert_eq!(run.exit().0, Exit::Finished { code: 0 });
        assert_eq!(*cleaned.lock().unwrap(), 1);
    }
    /// The app's end-session handlers can ask again (a second SIGTERM, a query
    /// and then the end): the first request owns the shutdown.
    #[test]
    fn a_repeated_system_shutdown_preserves_once_and_exits_once() {
        let preserved = Arc::new(Mutex::new(0));
        let count = preserved.clone();
        let (preservation, gated) = Gate::phase(&["p0"]);
        let run = run(
            move |context| {
                *count.lock().unwrap() += 1;
                preservation(context)
            },
            |_| Vec::new(),
        );
        run.freeze_clock();
        run.coordinator.request_system_shutdown();
        let step = gated.next();
        for _ in 0..2 {
            run.coordinator.request_system_shutdown();
        }
        step.send(()).unwrap();
        assert_eq!(run.exit().0, Exit::Finished { code: 0 });
        run.coordinator.request_system_shutdown();
        run.coordinator.request_quit(Reason::Graceful, None, None);
        assert!(run.exits.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(*preserved.lock().unwrap(), 1);
        assert_eq!(gated.trace(), ["p0"]);
    }

    /// The last window can close after the system asked to end: that quit
    /// joins the system shutdown and runs no relaunch.
    #[test]
    fn a_quit_during_a_system_shutdown_stays_final() {
        let relaunched = Arc::new(Mutex::new(false));
        let flag = relaunched.clone();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let contexts = seen.clone();
        let (preservation, gated) = Gate::phase(&["p0"]);
        let run = run(preservation, move |context| {
            contexts.lock().unwrap().push(context);
            Vec::new()
        });
        run.freeze_clock();
        run.coordinator.request_system_shutdown();
        let step = gated.next();
        run.coordinator.request_quit(
            Reason::RecoveryRelaunch,
            Some(Box::new(move || *flag.lock().unwrap() = true)),
            None,
        );
        step.send(()).unwrap();
        assert_eq!(run.exit().0, Exit::Finished { code: 0 });
        assert_eq!(gated.trace(), ["p0"]);
        assert!(!*relaunched.lock().unwrap());
        assert_eq!(
            *seen.lock().unwrap(),
            [Context {
                reason: Reason::SystemShutdown,
                preserve_recovery_state: true
            }]
        );
    }

    /// A failed preservation step (a draft that could not be written) still
    /// reaches cleanup, which the app takes as "preservation settled", and
    /// the quit keeps recovery state.
    #[test]
    fn a_failed_preservation_step_keeps_recovery_state_and_still_cleans_up() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let contexts = seen.clone();
        let run = run(
            |_| {
                vec![
                    Step::new("workspace", || {
                        Err(StepError::Failed("a draft was not written".into()))
                    }),
                    Step::new("after", || Ok(())),
                ]
            },
            move |context| {
                contexts.lock().unwrap().push(context);
                Vec::new()
            },
        );
        run.coordinator.request_quit(Reason::Graceful, None, None);
        assert_eq!(run.exit().0, Exit::Finished { code: 0 });
        assert_eq!(
            *seen.lock().unwrap(),
            [Context {
                reason: Reason::Graceful,
                preserve_recovery_state: true
            }]
        );
        assert!(
            run.log
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("workspace failed"))
        );
    }
}
