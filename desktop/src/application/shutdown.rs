//! The one shutdown owner of the application (section 10.3, W42), as at BASE
//! (`electron/bootstrap/shutdown.ts`, `mainProcess.ts`). Every quit of a
//! workspace session ends through `jobs::shutdown::Coordinator`:
//!
//! - The reader's quit closes each window once `session::quit` has settled
//!   its prompts, and the last close quits gracefully: preservation stops the
//!   jobs that are still running, keeping their engine checkpoints, cleanup
//!   sweeps their scratch, then GPUI quits and runs its `on_app_quit` handlers.
//! - An update install's exit keeps the windows for the next start.
//! - The system ending the session (SIGTERM and SIGHUP on Linux and macOS,
//!   `WM_QUERYENDSESSION`/`WM_ENDSESSION` on Windows) asks nothing. It writes
//!   every pending draft and checkpoint now, stops the jobs and exits within
//!   the 4.5 s system clock; the next start restores the windows.
//! - On macOS, AppKit's own termination requests (Dock-menu Quit, logout,
//!   restart, shutdown) take the reader's quit with its prompts. AppKit waits
//!   for its answer through the vendored `applicationShouldTerminate:`.
#[cfg(windows)]
mod end_session;
#[cfg(target_os = "macos")]
mod quit_event;
#[cfg(unix)]
mod signals;

use crate::{
    jobs::{
        self,
        shutdown::{Clocks, Context, Coordinator, Exit, Phases, Reason, Step, StepError},
    },
    workspace::session,
};
use futures::{
    FutureExt, StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::App;
use std::{
    cell::Cell,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Preservation {
    #[default]
    Pending,
    Written,
    Failed,
}

/// Outcome of preserving workspace state for an ordinary Quit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitPreserve {
    /// Ready to finish closing windows (`clean` = drafts and checkpoints reached disk).
    Ready { clean: bool },
    /// Preservation failed and quit should stay open with the recovery-held notice.
    WriteFailed,
    /// Workspace state changed while preserving: resume normal prompts without an error notice.
    Reconfirm,
}

enum Request {
    /// Make the session durable; answer whether all of it reached the disk.
    Preserve(std_mpsc::Sender<bool>),
    /// Preserve for an ordinary session quit, then re-verify close readiness before exiting.
    PreserveForQuit {
        attempt: u64,
        allow_unpreserved: bool,
        done: std_mpsc::Sender<QuitPreserve>,
    },
    /// The reason to show while unsaved work is preserved, if any document holds some.
    #[cfg_attr(not(windows), allow(dead_code))]
    Unsaved(std_mpsc::Sender<Option<String>>),
    /// The system does not end the session after all.
    #[cfg_attr(not(windows), allow(dead_code))]
    EndCalledOff,
    /// The system asked to terminate: the reader's quit, with its prompts.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Quit,
    /// An ordinary quit was held because preservation failed or timed out.
    QuitHeld { attempt: u64 },
    /// Shutdown has finished: finish closing windows for a session quit, then quit GPUI. The process
    /// ends at `until` in any case.
    Exit {
        finish_quit: Option<bool>,
        until: Instant,
    },
}

#[derive(Default)]
struct PreservationState {
    attempt: u64,
    result: Preservation,
    finish_quit: Option<bool>,
    /// Why the shutdown that reached its cleanup ends the app.
    reason: Option<Reason>,
    hold_silent: bool,
}

struct Shared {
    requests: mpsc::UnboundedSender<Request>,
    /// Preservation result and exit disposition for the active shutdown run.
    preserved: (Mutex<PreservationState>, Condvar),
    /// Monotonic attempt id for non-session shutdown runs so late results from timed-out runs are ignored.
    next_attempt: AtomicU64,
    /// Active session-quit attempt id forwarded to `Request::PreserveForQuit` and `Request::QuitHeld`.
    quit_attempt: AtomicU64,
    /// Set by `quit_session` when the user explicitly chose to quit despite failed preservation.
    allow_unpreserved: AtomicBool,
    /// Set by `quit_session` so a completed graceful quit closes workspace windows.
    session_quit: AtomicBool,
    /// Set once `system_shutdown` starts so repeated system notifications do not reset its result.
    system_started: AtomicBool,
}

impl Shared {
    fn new(requests: mpsc::UnboundedSender<Request>) -> Arc<Self> {
        Arc::new(Self {
            requests,
            preserved: (Mutex::new(PreservationState::default()), Condvar::new()),
            next_attempt: AtomicU64::new(0),
            quit_attempt: AtomicU64::new(0),
            allow_unpreserved: AtomicBool::new(false),
            session_quit: AtomicBool::new(false),
            system_started: AtomicBool::new(false),
        })
    }

    fn send(&self, request: Request) -> bool {
        self.requests.unbounded_send(request).is_ok()
    }

    fn begin_attempt(&self) -> u64 {
        let attempt = self.next_attempt.fetch_add(1, Ordering::SeqCst) + 1;
        let (preserved, _) = &self.preserved;
        let mut state = preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.attempt = attempt;
        state.result = Preservation::Pending;
        state.finish_quit = None;
        state.reason = None;
        state.hold_silent = false;
        attempt
    }

    fn current_attempt(&self) -> u64 {
        let (preserved, _) = &self.preserved;
        preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .attempt
    }

    fn record_preservation(&self, attempt: u64, result: Preservation) {
        let (preserved, wake) = &self.preserved;
        let mut state = preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.attempt != attempt {
            return;
        }
        state.result = result;
        wake.notify_all();
    }

    fn mark_hold_silent(&self, attempt: u64) {
        let (preserved, _) = &self.preserved;
        let mut state = preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.attempt == attempt {
            state.hold_silent = true;
        }
    }

    fn take_hold_silent(&self, attempt: u64) -> bool {
        let (preserved, _) = &self.preserved;
        let mut state = preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.attempt == attempt {
            std::mem::take(&mut state.hold_silent)
        } else {
            false
        }
    }

    fn settle_preservation(&self, context: Option<Context>) -> Option<bool> {
        let (preserved, wake) = &self.preserved;
        let mut state = preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.result == Preservation::Pending {
            state.result = Preservation::Failed;
        }
        if let Some(context) = context {
            state.reason = Some(context.reason);
            state.finish_quit = (context.reason == Reason::Graceful
                && self.session_quit.load(Ordering::SeqCst))
            .then_some(state.result == Preservation::Written);
        }
        let finish_quit = state.finish_quit;
        wake.notify_all();
        finish_quit
    }

    /// Why the app ends, as of now: a system end counts from its request on, also
    /// when it overtakes a quit whose exit is already queued. Without a settled
    /// shutdown it was a fatal one.
    fn reason(&self) -> Reason {
        if self.system_started.load(Ordering::SeqCst) {
            return Reason::SystemShutdown;
        }
        let (preserved, _) = &self.preserved;
        preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .reason
            .unwrap_or(Reason::Fatal)
    }

    /// Waits at most `bound` for preservation to settle and returns its result.
    fn wait_preservation_settled(&self, bound: Duration) -> Preservation {
        let (preserved, wake) = &self.preserved;
        let guard = preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (guard, _) = wake
            .wait_timeout_while(guard, bound, |state| state.result == Preservation::Pending)
            .unwrap_or_else(|poison| poison.into_inner());
        guard.result
    }

    /// Runs workspace preservation for a non-critical OS session-end query without ending the
    /// process if the query is refused or later cancelled.
    fn preserve_for_query(&self, bound: Duration) -> Preservation {
        let (done, written) = std_mpsc::channel();
        if !self.send(Request::Preserve(done)) {
            return Preservation::Failed;
        }
        match written.recv_timeout(bound) {
            Ok(true) => Preservation::Written,
            Ok(false) | Err(std_mpsc::RecvTimeoutError::Disconnected) => Preservation::Failed,
            Err(std_mpsc::RecvTimeoutError::Timeout) => Preservation::Pending,
        }
    }
}

struct Owner {
    coordinator: Coordinator,
    shared: Arc<Shared>,
}

impl Owner {
    fn new(
        clocks: Clocks,
        requests: mpsc::UnboundedSender<Request>,
        stop_jobs: impl Fn() -> bool + Send + Sync + 'static,
        sweep_jobs: impl Fn() + Send + Sync + 'static,
        on_exit: impl Fn(Exit, Option<bool>, Instant) + Send + Sync + 'static,
    ) -> Self {
        let shared = Shared::new(requests);
        let preserve_shared = shared.clone();
        let cleanup_shared = shared.clone();
        let exit_shared = shared.clone();
        let stop_jobs = Arc::new(stop_jobs);
        let sweep_jobs = Arc::new(sweep_jobs);
        let coordinator = Coordinator::new(
            clocks,
            Phases {
                preservation: Box::new(move |context| {
                    let shared = preserve_shared.clone();
                    let stop_jobs = stop_jobs.clone();
                    let attempt = shared.current_attempt();
                    let session_quit = context.reason == Reason::Graceful
                        && shared.session_quit.load(Ordering::SeqCst);
                    let allow_unpreserved = shared.allow_unpreserved.load(Ordering::SeqCst);
                    let quit_attempt = shared.quit_attempt.load(Ordering::SeqCst);
                    let mut workspace_step = Step::new("workspace", move || {
                        if session_quit {
                            let (done, outcome) = std_mpsc::channel();
                            if !shared.send(Request::PreserveForQuit {
                                attempt: quit_attempt,
                                allow_unpreserved,
                                done,
                            }) {
                                shared.record_preservation(attempt, Preservation::Failed);
                                return Err(StepError::Failed(
                                    "the application has stopped".into(),
                                ));
                            }
                            match outcome.recv() {
                                Ok(QuitPreserve::Ready { clean: true }) => {
                                    shared.record_preservation(attempt, Preservation::Written);
                                    Ok(())
                                }
                                Ok(QuitPreserve::Ready { clean: false }) => {
                                    shared.record_preservation(attempt, Preservation::Failed);
                                    Err(StepError::Failed(
                                        "a draft or checkpoint was not written".into(),
                                    ))
                                }
                                Ok(QuitPreserve::WriteFailed) => {
                                    shared.record_preservation(attempt, Preservation::Failed);
                                    Err(StepError::Retryable(
                                        "a draft or checkpoint was not written".into(),
                                    ))
                                }
                                Ok(QuitPreserve::Reconfirm) => {
                                    shared.mark_hold_silent(attempt);
                                    Err(StepError::Retryable(
                                        "workspace state changed while preserving".into(),
                                    ))
                                }
                                Err(_) => {
                                    shared.record_preservation(attempt, Preservation::Failed);
                                    Err(StepError::Failed(
                                        "the application stopped before it was preserved".into(),
                                    ))
                                }
                            }
                        } else {
                            let (done, written) = std_mpsc::channel();
                            if !shared.send(Request::Preserve(done)) {
                                shared.record_preservation(attempt, Preservation::Failed);
                                return Err(StepError::Failed(
                                    "the application has stopped".into(),
                                ));
                            }
                            match written.recv() {
                                Ok(true) => {
                                    shared.record_preservation(attempt, Preservation::Written);
                                    Ok(())
                                }
                                Ok(false) => {
                                    shared.record_preservation(attempt, Preservation::Failed);
                                    Err(StepError::Failed(
                                        "a draft or checkpoint was not written".into(),
                                    ))
                                }
                                Err(_) => {
                                    shared.record_preservation(attempt, Preservation::Failed);
                                    Err(StepError::Failed(
                                        "the application stopped before it was preserved".into(),
                                    ))
                                }
                            }
                        }
                    });
                    // An ordinary Quit holds instead of exiting if workspace preservation exceeds
                    // the step bound; forced, critical, system, and fatal exits keep their deadlines.
                    workspace_step.retryable_timeout = session_quit && !allow_unpreserved;
                    vec![
                        workspace_step,
                        Step::new("jobs", move || {
                            if stop_jobs() {
                                Ok(())
                            } else {
                                Err(StepError::Failed("a job outlived its stop".into()))
                            }
                        }),
                    ]
                }),
                cleanup: Box::new(move |context| {
                    cleanup_shared.settle_preservation(Some(context));
                    let sweep_jobs = sweep_jobs.clone();
                    vec![Step::new("scratch", move || {
                        sweep_jobs();
                        Ok(())
                    })]
                }),
                log: Box::new(|line| stderr_line!("evb-viewer-next: {line}")),
            },
            move |exit, until| {
                let finish_quit = exit_shared.settle_preservation(None);
                on_exit(exit, finish_quit, until);
            },
        );
        Self {
            coordinator,
            shared,
        }
    }

    fn quit_session(&self, quit_attempt: u64, allow_unpreserved: bool) {
        self.shared
            .allow_unpreserved
            .store(allow_unpreserved, Ordering::SeqCst);
        self.shared.session_quit.store(true, Ordering::SeqCst);
        self.shared
            .quit_attempt
            .store(quit_attempt, Ordering::SeqCst);
        let attempt = self.shared.begin_attempt();
        let held_shared = self.shared.clone();
        self.coordinator.request_quit(
            Reason::Graceful,
            None,
            Some(Box::new(move || {
                held_shared.session_quit.store(false, Ordering::SeqCst);
                if !held_shared.take_hold_silent(attempt) {
                    let _ = held_shared.send(Request::QuitHeld {
                        attempt: quit_attempt,
                    });
                }
            })),
        );
    }

    fn quit_without_windows(&self) {
        self.shared.allow_unpreserved.store(true, Ordering::SeqCst);
        self.shared.session_quit.store(false, Ordering::SeqCst);
        self.shared.begin_attempt();
        self.coordinator.request_quit(Reason::Graceful, None, None);
    }

    fn relaunch(&self) {
        self.shared.allow_unpreserved.store(true, Ordering::SeqCst);
        self.shared.session_quit.store(false, Ordering::SeqCst);
        self.shared.begin_attempt();
        self.coordinator
            .request_quit(Reason::RecoveryRelaunch, None, None);
    }

    fn system_shutdown(&self) {
        if !self.shared.system_started.swap(true, Ordering::SeqCst) {
            self.shared.begin_attempt();
        }
        self.coordinator.request_system_shutdown();
    }
}

/// Decision state for Windows `WM_QUERYENDSESSION` and `WM_ENDSESSION`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Default)]
pub(crate) struct EndSession {
    block_reason_active: bool,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl EndSession {
    /// Handles `WM_QUERYENDSESSION`. Returns `true` to allow ending the session, `false` to
    /// refuse and keep the block reason active.
    pub(crate) fn query<FUnsaved, FCreate, FDestroy, FPreserve, FSystem>(
        &mut self,
        critical: bool,
        mut unsaved_reason: FUnsaved,
        mut create_block_reason: FCreate,
        mut destroy_block_reason: FDestroy,
        preserve_for_query: FPreserve,
        start_system_shutdown: FSystem,
    ) -> bool
    where
        FUnsaved: FnMut() -> Option<String>,
        FCreate: FnMut(&str),
        FDestroy: FnMut(),
        FPreserve: FnOnce() -> Preservation,
        FSystem: FnOnce() -> Preservation,
    {
        let mut reason = unsaved_reason();
        if let Some(reason) = &reason {
            create_block_reason(reason);
            self.block_reason_active = true;
        }
        let result = if critical {
            start_system_shutdown()
        } else {
            preserve_for_query()
        };
        let preserved = result == Preservation::Written;
        // Preservation applies what stands in open fields, so a clean document may hold work now.
        if !preserved && !critical && reason.is_none() {
            reason = unsaved_reason();
            if let Some(reason) = &reason {
                create_block_reason(reason);
                self.block_reason_active = true;
            }
        }
        // Only unsaved work refuses, and a critical end cannot be refused.
        let allow = preserved || reason.is_none() || critical;
        if allow && self.block_reason_active {
            destroy_block_reason();
            self.block_reason_active = false;
        }
        allow
    }

    /// Handles `WM_ENDSESSION`. `ending == false` means a query was cancelled.
    fn end<FDestroy, FSystem>(
        &mut self,
        ending: bool,
        mut destroy_block_reason: FDestroy,
        start_system_shutdown: FSystem,
    ) where
        FDestroy: FnMut(),
        FSystem: FnOnce(),
    {
        if self.block_reason_active {
            destroy_block_reason();
            self.block_reason_active = false;
        }
        if ending {
            start_system_shutdown();
        }
    }
}

static OWNER: OnceLock<Owner> = OnceLock::new();

thread_local! {
    /// The quit under way answers macOS's question before a log-off, a restart or a
    /// shutdown. It takes the reader's way with its prompts, but the reader did not
    /// ask this app to quit. Only the main thread sees quits.
    static LOG_OFF: Cell<bool> = const { Cell::new(false) };
}

fn send(request: Request) -> bool {
    OWNER.get().is_some_and(|owner| owner.shared.send(request))
}

/// Runs workspace preservation for a non-critical OS session-end query.
#[cfg_attr(not(windows), allow(dead_code))]
fn preserve_for_query(bound: Duration) -> Preservation {
    match OWNER.get() {
        Some(owner) => owner.shared.preserve_for_query(bound),
        None => Preservation::Written,
    }
}

/// Waits at most `bound` for shutdown preservation to settle and returns its result.
#[cfg_attr(not(windows), allow(dead_code))]
fn wait_preservation_settled(bound: Duration) -> Preservation {
    match OWNER.get() {
        Some(owner) => owner.shared.wait_preservation_settled(bound),
        None => Preservation::Written,
    }
}

/// Holds the answer to an ending session until the process has ended by itself, at most `bound`. Windows may
/// end it right after the answer, and the last session write and the clean record follow preservation.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn hold_until_exit(bound: Duration, settle: impl FnOnce(Duration), wait: impl FnOnce(Duration)) {
    let started = Instant::now();
    settle(bound);
    wait(bound.saturating_sub(started.elapsed()));
}

/// What an orderly end leaves on the disk: the last log lines, and that drawing was not at fault.
fn write_traces() {
    crate::app_log::flush();
    #[cfg(windows)]
    super::graphics::settled();
}

/// The longest an orderly end waits for its traces: the disk may not answer.
const TRACES_WAIT: Duration = Duration::from_secs(1);

/// Writes the traces of an orderly end, waiting at most `bound`.
fn leave_traces(bound: Duration, write: impl FnOnce() + Send + 'static) {
    let (done, written) = std_mpsc::channel();
    let _ = thread::Builder::new()
        .name("evb-shutdown-traces".into())
        .spawn(move || {
            write();
            let _ = done.send(());
        });
    let _ = written.recv_timeout(bound);
}

fn wait_before_exit(
    exit: Exit,
    finish_quit: Option<bool>,
    until: Instant,
    send_request: impl FnOnce(Request) -> bool,
    now: impl Fn() -> Instant,
    sleep: impl FnOnce(Duration),
    traces: impl FnOnce(Duration),
) -> i32 {
    let code = match exit {
        Exit::Finished { code } => code,
        Exit::Forced { code, .. } => return code,
    };
    if send_request(Request::Exit { finish_quit, until }) {
        sleep(until.saturating_duration_since(now()));
    } else {
        let left = until.saturating_duration_since(now());
        traces(left.min(TRACES_WAIT));
    }
    code
}

/// Ends the process, at the latest at `until`. A forced exit touches no disk: it may be what does not answer.
/// The calling thread is the shutdown's own and has nothing else to do, so it is the clock of the rest: no
/// other thread has to start for the process to end.
fn process_exit(exit: Exit, finish_quit: Option<bool>, until: Instant) -> ! {
    let code = wait_before_exit(
        exit,
        finish_quit,
        until,
        send,
        Instant::now,
        thread::sleep,
        |bound| leave_traces(bound, write_traces),
    );
    #[cfg(windows)]
    give_up_files();
    std::process::exit(code)
}

/// What Unix does in `atexit`, and the requests to a drive that would hold the process. Nothing new begins
/// before these are given up, else it would hold the process in their place.
#[cfg(windows)]
fn give_up_files() {
    crate::store::gate::close();
    crate::jobs::files::let_go();
    crate::store::release_owned();
}

fn exit_reason() -> Reason {
    OWNER
        .get()
        .map_or(Reason::Fatal, |owner| owner.shared.reason())
}

/// Start writing immediately. Reserve half the remaining time for a fresh
/// checkpoint if the installer accepts and the owner applies restart answers.
fn preserve_on_exit(
    finish_quit: Option<bool>,
    settlement: Option<evb_desktop::updates::Settlement>,
    left: Duration,
    preserve: impl Fn(&mut App) -> gpui::Task<bool> + 'static,
    cx: &mut App,
) -> gpui::Task<bool> {
    let wait = settlement.map(|s| s.wait(cx.background_executor().timer(left / 2)));
    let first = finish_quit.map_or_else(|| preserve(cx), gpui::Task::ready);
    let Some(wait) = wait else {
        return first;
    };
    cx.spawn(async move |cx| {
        let (written, accepted) = futures::join!(first, wait);
        if accepted == Some(true) {
            cx.update(preserve).await
        } else {
            written
        }
    })
}

/// The last request of a shutdown. The windows of a system end stay usable while jobs stop, so what
/// the reader did there since the first preservation is written too, before the traces of the end.
/// Only the reader's own quit can stand in for a usable page (`update::confirm_by_quit`). `reason`
/// is asked right then, because the system can end the session while the last write is awaited. The
/// order matters if the time runs out on the way:
///
/// 1. The work is written.
/// 2. The reader's decisions are carried out, so discarded edits do not come back.
/// 3. The start is confirmed, only if all of the work reached the disk. A reader who quits although it
///    did not has accepted a loss, which proves nothing about this version.
/// 4. The traces, last: a disk that does not answer must not turn a good start into a failed one.
pub(crate) fn leave(
    finish_quit: Option<bool>,
    reason: impl Fn() -> Reason + 'static,
    until: Instant,
    write_traces: impl FnOnce() + Send + 'static,
    cx: &mut App,
) {
    let preserved = preserve_on_exit(
        finish_quit,
        super::update::begin_shutdown(cx),
        until.saturating_duration_since(Instant::now()),
        |cx| {
            if cx.has_global::<session::Session>() {
                session::preserve(cx)
            } else {
                gpui::Task::ready(false)
            }
        },
        cx,
    );
    cx.spawn(async move |cx| {
        let written = preserved.await;
        cx.update(|cx| {
            if let Some(clean) = finish_quit {
                session::finish_quit(clean, cx);
            }
            if written && reason() == Reason::Graceful && !LOG_OFF.get() {
                super::update::confirm_by_quit(cx);
            }
        });
        cx.background_executor()
            .spawn(async move {
                let left = until.saturating_duration_since(Instant::now());
                leave_traces(left.min(TRACES_WAIT), write_traces);
            })
            .await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// Becomes the shutdown owner of this process and installs the system's end-session handlers.
pub fn install(cx: &mut App) -> oneshot::Sender<bool> {
    let (requests, receiver) = mpsc::unbounded();
    let owner = Owner::new(
        Clocks::BASE,
        requests,
        || match jobs::existing_app() {
            Some(supervisor) => supervisor.stop_all(true, Instant::now() + Clocks::BASE.step),
            None => true,
        },
        || {
            if let Some(supervisor) = jobs::existing_app() {
                supervisor.sweep();
            }
        },
        |exit, finish_quit, until| process_exit(exit, finish_quit, until),
    );
    let shared = owner.shared.clone();
    if OWNER.set(owner).is_err() {
        return oneshot::channel().0;
    }
    let checked = listen(receiver, shared, cx);
    #[cfg(unix)]
    if let Err(error) = signals::install() {
        stderr_line!("evb-viewer-next: cannot handle termination signals: {error}");
    }
    #[cfg(windows)]
    end_session::install();
    #[cfg(target_os = "macos")]
    gpui_platform_macos::on_termination_request(|| {
        LOG_OFF.set(quit_event::is_log_off());
        send(Request::Quit);
    });
    checked
}

pub(super) fn prepared(done: oneshot::Sender<bool>, ok: bool, exiting: bool) -> bool {
    let _ = done.send(ok && !exiting);
    !exiting
}

fn listen(
    mut receiver: mpsc::UnboundedReceiver<Request>,
    shared: Arc<Shared>,
    cx: &mut App,
) -> oneshot::Sender<bool> {
    let (done, ready) = oneshot::channel::<bool>();
    let ready = ready.shared();
    cx.spawn(async move |cx| {
        while let Some(request) = receiver.next().await {
            cx.update(|cx| match request {
                Request::Preserve(done) if !cx.has_global::<session::Session>() => {
                    let ready = ready.clone();
                    let shared = shared.clone();
                    cx.spawn(async move |_| {
                        let ok = ready.await.unwrap_or(false);
                        let _ = done.send(ok && !shared.system_started.load(Ordering::SeqCst));
                    }).detach();
                }
                Request::Preserve(done) => {
                    let preserved = session::preserve(cx);
                    cx.spawn(async move |cx| {
                        let written = preserved.await;
                        cx.update(|cx| {
                            session::log(
                                serde_json::json!({"event": "shutdown-preserved", "written": written}),
                                cx,
                            )
                        });
                        let _ = done.send(written);
                    })
                    .detach();
                }
                Request::PreserveForQuit {
                    attempt,
                    allow_unpreserved,
                    done,
                } => {
                    let preserved = session::preserve(cx);
                    cx.spawn(async move |cx| {
                        let written = preserved.await;
                        let outcome = cx.update(|cx| {
                            session::log(
                                serde_json::json!({"event": "shutdown-preserved", "written": written}),
                                cx,
                            );
                            session::end_quit(attempt, written, allow_unpreserved, cx)
                        });
                        let _ = done.send(outcome);
                    })
                    .detach();
                }
                Request::Unsaved(done) => {
                    let running = cx.has_global::<session::Session>();
                    let preparing = !running && ready.clone().now_or_never().is_none();
                    let reason = (preparing || (running && session::unsaved(cx))).then(|| {
                        let strings = &cx
                            .global::<crate::shell::settings::Settings>()
                            .active
                            .strings;
                        strings
                            .text(if preparing { "errors.runtime.checkingSavedWork" } else { "activity.operationRecoverySnapshot" })
                            .to_owned()
                    });
                    let _ = done.send(reason);
                }
                Request::EndCalledOff => { if cx.has_global::<session::Session>() { session::end_called_off(cx); } },
                Request::Quit => session::quit(cx),
                Request::QuitHeld { attempt } => session::quit_held(attempt, cx),
                Request::Exit { finish_quit, until } => {
                    leave(finish_quit, exit_reason, until, write_traces, cx)
                }
            });
        }
    })
    .detach();
    done
}

/// The reader's quit while workspace windows are still open. Returns `false` when no shutdown
/// owner is installed (such as in unit tests).
pub fn quit_session(attempt: u64, allow_unpreserved: bool, _cx: &mut App) -> bool {
    match OWNER.get() {
        Some(owner) => {
            owner.quit_session(attempt, allow_unpreserved);
            true
        }
        None => false,
    }
}

/// The reader's quit after every window closed: graceful.
pub fn quit(cx: &mut App) {
    match OWNER.get() {
        Some(owner) => owner.quit_without_windows(),
        None => cx.quit(),
    }
}

/// An update install's exit: the windows stay for the next start.
pub fn relaunch(cx: &mut App) {
    match OWNER.get() {
        Some(owner) => owner.relaunch(),
        None => cx.quit(),
    }
}

/// A cancellable Windows query has not committed to exit.
pub(super) fn system_exiting() -> bool {
    OWNER
        .get()
        .is_some_and(|owner| owner.shared.system_started.load(Ordering::SeqCst))
}

/// The system ends the session: preserve everything, ask nothing, exit within the system clock.
/// Callable from any thread.
fn system_shutdown() {
    if let Some(owner) = OWNER.get() {
        stderr_line!("evb-viewer-next: the system ends the session; preserving it before exit");
        owner.system_shutdown();
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn pause_system_exit() -> std_mpsc::Sender<()> {
        let (requests, mut receiver) = mpsc::unbounded();
        let (started, stopping) = std_mpsc::channel();
        let (resume, wait) = std_mpsc::channel();
        let wait = Mutex::new(wait);
        let owner = Owner::new(
            Clocks::BASE,
            requests,
            move || {
                started.send(()).unwrap();
                wait.lock().unwrap().recv_timeout(Clocks::BASE.step).is_ok()
            },
            || {},
            |_, _, _| {},
        );
        assert!(OWNER.set(owner).is_ok());
        system_shutdown();
        let Some(Request::Preserve(done)) = futures::executor::block_on(receiver.next()) else {
            panic!("expected preservation");
        };
        done.send(true).unwrap();
        stopping.recv_timeout(Clocks::BASE.step).unwrap();
        resume
    }

    /// macOS asks this app to quit because the session ends.
    pub(crate) fn log_off() {
        LOG_OFF.set(true);
    }
}

/// The reader's quit stopped at a prompt or a busy window: a waiting system request is refused.
pub fn quit_cancelled() {
    LOG_OFF.set(false);
    #[cfg(target_os = "macos")]
    gpui_platform_macos::cancel_termination();
}

#[cfg(all(test, unix))]
#[test]
fn sighup_requests_preservation_with_a_broken_stderr_pipe() {
    use std::{io, process::Command};

    const CHILD: &str = "EVB_TEST_SHUTDOWN_BROKEN_STDERR";
    if std::env::var_os(CHILD).is_none() {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "application::shutdown::sighup_requests_preservation_with_a_broken_stderr_pipe",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stderr(writer)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }

    let (requests, mut receiver) = mpsc::unbounded();
    OWNER
        .set(Owner::new(
            Clocks::BASE,
            requests,
            || true,
            || {},
            |_, _, _| {},
        ))
        .ok()
        .unwrap();
    signals::install().unwrap();
    let (observed, preserved) = std_mpsc::channel();
    thread::spawn(move || {
        if let Some(Request::Preserve(done)) = futures::executor::block_on(receiver.next()) {
            done.send(true).unwrap();
            observed.send(()).unwrap();
        }
    });

    // SAFETY: the child has installed its SIGHUP handler.
    assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
    preserved
        .recv_timeout(Clocks::BASE.step)
        .expect("SIGHUP must request preservation");
}

/// The app never answers the last request of a shutdown. The process ends at its moment all the same.
#[cfg(test)]
#[test]
fn a_stalled_exit_ends_the_process_at_its_moment() {
    const CHILD: &str = "EVB_TEST_SHUTDOWN_STALLED_EXIT";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "application::shutdown::a_stalled_exit_ends_the_process_at_its_moment",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let (requests, _stalled) = mpsc::unbounded();
    let owner = Owner::new(Clocks::BASE, requests, || true, || {}, |_, _, _| {});
    assert!(OWNER.set(owner).is_ok());
    let until = Instant::now() + Duration::from_millis(100);
    thread::spawn(move || {
        // Generous child-process hang guard; exact deadline adherence is proved deterministically
        // in `process_exit_waits_exactly_until_the_supplied_instant`.
        let limit = until + Duration::from_secs(30);
        thread::sleep(limit.saturating_duration_since(Instant::now()));
        eprintln!("the process outlived its moment");
        std::process::exit(1);
    });
    process_exit(Exit::Finished { code: 0 }, None, until);
}

#[cfg(test)]
#[test]
fn process_exit_waits_exactly_until_the_supplied_instant() {
    let base = Instant::now();
    let until = base + Duration::from_millis(100);

    let mut sent = None;
    let mut slept = None;
    let mut traced = None;
    let code = wait_before_exit(
        Exit::Finished { code: 0 },
        Some(true),
        until,
        |request| {
            sent = Some(request);
            true
        },
        || base,
        |duration| slept = Some(duration),
        |bound| traced = Some(bound),
    );
    assert_eq!(code, 0);
    assert!(matches!(
        sent,
        Some(Request::Exit {
            finish_quit: Some(true),
            until: got,
        }) if got == until
    ));
    assert_eq!(slept, Some(Duration::from_millis(100)));
    assert_eq!(traced, None);

    // An instant already past must wait zero, never overrun.
    let mut past_slept = None;
    let _ = wait_before_exit(
        Exit::Finished { code: 0 },
        None,
        base,
        |_| true,
        || until,
        |duration| past_slept = Some(duration),
        |_| unreachable!(),
    );
    assert_eq!(past_slept, Some(Duration::ZERO));

    // When the receiver is gone, trace writing is capped at the remaining budget and TRACES_WAIT.
    let mut short_trace = None;
    let _ = wait_before_exit(
        Exit::Finished { code: 0 },
        None,
        until,
        |_| false,
        || base,
        |_| unreachable!(),
        |bound| short_trace = Some(bound),
    );
    assert_eq!(short_trace, Some(Duration::from_millis(100)));

    let mut capped_trace = None;
    let _ = wait_before_exit(
        Exit::Finished { code: 0 },
        None,
        base + TRACES_WAIT + Duration::from_secs(5),
        |_| false,
        || base,
        |_| unreachable!(),
        |bound| capped_trace = Some(bound),
    );
    assert_eq!(capped_trace, Some(TRACES_WAIT));

    // Forced exits never send, sleep, or touch disk traces.
    let forced = wait_before_exit(
        Exit::Forced {
            code: 7,
            clock: crate::jobs::shutdown::Clock::Graceful,
        },
        None,
        until,
        |_| unreachable!("forced exit must not send Exit"),
        || unreachable!(),
        |_| unreachable!("forced exit must not sleep"),
        |_| unreachable!("forced exit must not write traces"),
    );
    assert_eq!(forced, 7);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[gpui::test]
    fn shutdown_preserves_before_confirmation_and_repeats_only_on_acceptance(
        cx: &mut gpui::TestAppContext,
    ) {
        use futures::FutureExt;
        use std::rc::Rc;

        for (answer, first, lost) in [
            (None, true, false),
            (None, false, false),
            (None, true, true),
            (Some(false), true, false),
            (Some(true), false, false),
        ] {
            let calls = Rc::new(Cell::new(0));
            let writes = calls.clone();
            let (send, receive) = futures::channel::oneshot::channel();
            let mut task = cx.update(|cx| {
                preserve_on_exit(
                    None,
                    Some(evb_desktop::updates::Settlement(receive)),
                    Duration::from_secs(10),
                    move |_| {
                        writes.set(writes.get() + 1);
                        gpui::Task::ready(first || writes.get() == 2)
                    },
                    cx,
                )
            });
            assert_eq!(calls.get(), 1, "the installer cannot delay the first write");
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(4900));
            cx.run_until_parked();
            assert!((&mut task).now_or_never().is_none());
            if let Some(accepted) = answer {
                send.send(accepted).unwrap();
            } else if lost {
                drop(send);
            } else {
                // Keep the sender alive beyond the cutoff.
                cx.executor().advance_clock(Duration::from_millis(101));
            }
            cx.run_until_parked();
            let repeat = answer == Some(true);
            assert_eq!(calls.get(), if repeat { 2 } else { 1 });
            assert_eq!(task.now_or_never(), Some(first || repeat));
        }
    }

    const SCALED: Clocks = Clocks {
        step: Duration::from_millis(80),
        cleanup: Duration::from_millis(200),
        force_margin: Duration::from_millis(30),
        preservation: Duration::from_millis(900),
        system: Duration::from_millis(45),
    };

    /// For an exit that must finish by itself: no clock may end it on a slow machine.
    const UNHURRIED: Clocks = Clocks {
        step: Duration::from_secs(60),
        cleanup: Duration::from_secs(60),
        force_margin: Duration::from_secs(60),
        preservation: Duration::from_secs(60),
        system: Duration::from_secs(60),
    };

    struct Harness {
        owner: Owner,
        requests: mpsc::UnboundedReceiver<Request>,
        exits: std_mpsc::Receiver<(Exit, Option<bool>)>,
        jobs_stopped: Arc<AtomicUsize>,
        sweeps: Arc<AtomicUsize>,
    }

    fn harness(stop_ok: bool) -> Harness {
        harness_on(SCALED, stop_ok)
    }

    fn harness_on(clocks: Clocks, stop_ok: bool) -> Harness {
        let (tx, requests) = mpsc::unbounded();
        let (exit_tx, exits) = std_mpsc::channel();
        let exit_tx = Mutex::new(exit_tx);
        let jobs_stopped = Arc::new(AtomicUsize::new(0));
        let sweeps = Arc::new(AtomicUsize::new(0));
        let stopped = jobs_stopped.clone();
        let swept = sweeps.clone();
        let owner = Owner::new(
            clocks,
            tx,
            move || {
                stopped.fetch_add(1, Ordering::SeqCst);
                stop_ok
            },
            move || {
                swept.fetch_add(1, Ordering::SeqCst);
            },
            move |exit, finish_quit, _| {
                let _ = exit_tx.lock().unwrap().send((exit, finish_quit));
            },
        );
        Harness {
            owner,
            requests,
            exits,
            jobs_stopped,
            sweeps,
        }
    }

    #[gpui::test]
    fn a_system_end_waits_for_preparation_and_prevents_admission(cx: &mut gpui::TestAppContext) {
        use crate::application::startup;
        use futures::executor::block_on;
        for commit in [false, true] {
            let app = cx.new_app();
            let mut h = harness_on(UNHURRIED, true);
            let (entered, started) = std_mpsc::channel();
            let (release, paused) = std_mpsc::channel();
            let worker = thread::spawn(move || {
                startup::prepare(None, |_| {
                    entered.send(()).unwrap();
                    paused.recv().unwrap();
                    Ok(())
                })
            });
            started.recv().unwrap();
            let (tx, rx) = mpsc::unbounded();
            let checked = app.update(|cx| {
                cx.set_global(crate::shell::settings::Settings::load(None));
                listen(rx, h.owner.shared.clone(), cx)
            });
            let (reason, why) = std_mpsc::channel();
            let (query, answer) = std_mpsc::channel();
            tx.unbounded_send(Request::Unsaved(reason)).unwrap();
            tx.unbounded_send(Request::Preserve(query)).unwrap();
            app.run_until_parked();
            let reason = why.try_recv().unwrap();
            let mut end = EndSession::default();
            assert!(!end.query(
                false,
                || reason.clone(),
                |text| assert_eq!(text, "Checking saved work…"),
                || unreachable!(),
                || match answer.recv_timeout(Duration::ZERO) {
                    Err(std_mpsc::RecvTimeoutError::Timeout) => Preservation::Pending,
                    other => panic!("preparation still in flight: {other:?}"),
                },
                || unreachable!(),
            ));
            end.end(commit, || {}, || h.owner.system_shutdown());
            if commit {
                tx.unbounded_send(block_on(h.requests.next()).unwrap())
                    .unwrap();
            } else {
                tx.unbounded_send(Request::EndCalledOff).unwrap();
            }
            app.run_until_parked();
            assert_eq!(answer.try_recv(), Err(std_mpsc::TryRecvError::Empty));
            release.send(()).unwrap();
            let ok = worker.join().unwrap().0.is_ok();
            assert!(ok);
            let exiting = h.owner.shared.system_started.load(Ordering::SeqCst);
            let admitted = prepared(checked, ok, exiting);
            if admitted {
                app.update(session::tests::test_session);
            }
            app.run_until_parked();
            assert_eq!(app.read(|cx| cx.has_global::<session::Session>()), !commit);
            assert_eq!(answer.try_recv(), Ok(!commit));
            if commit {
                assert_ne!(
                    h.owner
                        .shared
                        .wait_preservation_settled(UNHURRIED.preservation),
                    Preservation::Written
                );
                h.exits.recv_timeout(UNHURRIED.system).unwrap();
            }
        }
    }

    #[gpui::test]
    fn logoff_during_failure_notice_or_after_preparation_before_admission(
        cx: &mut gpui::TestAppContext,
    ) {
        use futures::executor::block_on;
        for failed in [true, false] {
            let app = cx.new_app();
            let mut h = harness_on(UNHURRIED, true);
            let (tx, rx) = mpsc::unbounded();
            let checked = app.update(|cx| {
                cx.set_global(crate::shell::settings::Settings::load(None));
                listen(rx, h.owner.shared.clone(), cx)
            });
            assert!(prepared(checked, !failed, false));
            let (close, wait) = std_mpsc::channel();
            let (shown, opened) = std_mpsc::channel();
            let notice = failed.then(|| {
                app.spawn(async move |_| {
                    crate::application::startup::show_notice(move || {
                        shown.send(()).unwrap();
                        wait.recv().unwrap();
                    })
                    .await;
                })
            });
            app.run_until_parked();
            if failed {
                opened.recv_timeout(UNHURRIED.system).unwrap();
                let (reason, why) = std_mpsc::channel();
                let (query, answer) = std_mpsc::channel();
                tx.unbounded_send(Request::Unsaved(reason)).unwrap();
                tx.unbounded_send(Request::Preserve(query)).unwrap();
                app.run_until_parked();
                let reason = why.try_recv().unwrap();
                assert!(EndSession::default().query(
                    false,
                    || reason.clone(),
                    |_| unreachable!(),
                    || {},
                    || {
                        assert!(!answer.try_recv().unwrap());
                        Preservation::Failed
                    },
                    || unreachable!()
                ));
                close.send(()).unwrap();
                app.run_until_parked();
                drop(notice);
            } else {
                h.owner.system_shutdown();
                tx.unbounded_send(block_on(h.requests.next()).unwrap())
                    .unwrap();
                app.run_until_parked();
                assert_eq!(
                    h.owner
                        .shared
                        .wait_preservation_settled(UNHURRIED.preservation),
                    Preservation::Failed
                );
                assert!(!app.read(|cx| cx.has_global::<session::Session>()));
                h.exits.recv_timeout(UNHURRIED.system).unwrap();
            }
        }
    }

    #[test]
    fn ordinary_quit_write_failure_holds_until_explicit_choice_or_retry_success() {
        let mut h = harness_on(UNHURRIED, true);
        h.owner.quit_session(1, false);

        let Some(Request::PreserveForQuit {
            attempt: 1,
            allow_unpreserved: false,
            done,
        }) = futures::executor::block_on(h.requests.next())
        else {
            panic!("expected preservation request");
        };
        done.send(QuitPreserve::WriteFailed).unwrap();

        let held = futures::executor::block_on(h.requests.next());
        assert!(
            matches!(held, Some(Request::QuitHeld { attempt: 1 })),
            "write failure on ordinary quit must hold and notify the app"
        );
        assert!(
            !h.owner.coordinator.any_clock_armed(),
            "held quit must not arm a force clock"
        );
        assert!(
            h.exits.recv_timeout(Duration::from_millis(250)).is_err(),
            "held quit must not exit or arm a force clock"
        );
        assert_eq!(h.jobs_stopped.load(Ordering::SeqCst), 0);
        assert_eq!(h.sweeps.load(Ordering::SeqCst), 0);

        // One explicit choice lets the user quit even when the disk stays unwritable,
        // leaving recovery state intact (`finish_quit = Some(false)`).
        h.owner.quit_session(2, true);
        let Some(Request::PreserveForQuit {
            attempt: 2,
            allow_unpreserved: true,
            done,
        }) = futures::executor::block_on(h.requests.next())
        else {
            panic!("expected second preservation request");
        };
        done.send(QuitPreserve::Ready { clean: false }).unwrap();
        let (exit, finish_quit) = h
            .exits
            .recv_timeout(UNHURRIED.step)
            .expect("explicit quit must finish");
        assert_eq!(exit, Exit::Finished { code: 0 });
        assert_eq!(finish_quit, Some(false));
        assert_eq!(h.jobs_stopped.load(Ordering::SeqCst), 1);
        assert_eq!(h.sweeps.load(Ordering::SeqCst), 1);

        // Positive control: after a held quit, a normal retry that writes cleanly closes cleanly.
        let mut retry = harness_on(UNHURRIED, true);
        retry.owner.quit_session(1, false);
        let Some(Request::PreserveForQuit {
            attempt: 1, done, ..
        }) = futures::executor::block_on(retry.requests.next())
        else {
            panic!("expected first preservation request");
        };
        done.send(QuitPreserve::WriteFailed).unwrap();
        assert!(matches!(
            futures::executor::block_on(retry.requests.next()),
            Some(Request::QuitHeld { attempt: 1 })
        ));

        retry.owner.quit_session(2, false);
        let Some(Request::PreserveForQuit {
            attempt: 2, done, ..
        }) = futures::executor::block_on(retry.requests.next())
        else {
            panic!("expected retry preservation request");
        };
        done.send(QuitPreserve::Ready { clean: true }).unwrap();
        let (exit, finish_quit) = retry
            .exits
            .recv_timeout(UNHURRIED.step)
            .expect("clean retry quit must finish");
        assert_eq!(exit, Exit::Finished { code: 0 });
        assert_eq!(finish_quit, Some(true));
    }

    #[test]
    fn ordinary_quit_step_timeout_holds_and_ignores_late_result() {
        let mut h = harness(true);
        h.owner.quit_session(1, false);

        let Some(Request::PreserveForQuit {
            attempt: 1,
            allow_unpreserved: false,
            done: stale_done,
        }) = futures::executor::block_on(h.requests.next())
        else {
            panic!("expected preservation request");
        };

        // Hold `stale_done` past `SCALED.step` (80 ms): ordinary quit must hold instead of exiting.
        assert!(
            h.exits.recv_timeout(Duration::from_millis(200)).is_err(),
            "timed-out ordinary quit must not exit"
        );
        let held = futures::executor::block_on(h.requests.next());
        assert!(
            matches!(held, Some(Request::QuitHeld { attempt: 1 })),
            "workspace timeout on ordinary quit must hold and notify the app"
        );
        assert_eq!(h.jobs_stopped.load(Ordering::SeqCst), 0);
        assert_eq!(h.sweeps.load(Ordering::SeqCst), 0);

        // A late result arriving after the timeout must be ignored and must not cause an exit
        // or pollute a subsequent attempt.
        let _ = stale_done.send(QuitPreserve::Ready { clean: true });
        assert!(
            h.exits.recv_timeout(Duration::from_millis(150)).is_err(),
            "late result of a timed-out attempt must not trigger exit"
        );

        // Forced quit keeps the step deadline and exits if preservation stalls.
        let mut forced = harness(true);
        forced.owner.quit_session(1, true);
        let Some(Request::PreserveForQuit {
            allow_unpreserved: true,
            done: _stalled,
            ..
        }) = futures::executor::block_on(forced.requests.next())
        else {
            panic!("expected forced preservation request");
        };
        let (exit, finish_quit) = forced
            .exits
            .recv_timeout(Duration::from_secs(30))
            .expect("forced quit must still exit on step deadline");
        assert_eq!(exit, Exit::Finished { code: 0 });
        assert_eq!(finish_quit, Some(false));
    }

    #[test]
    fn job_outliving_stop_and_updater_relaunch_keep_their_rules() {
        // A job that outlives its stop does not hold an ordinary quit.
        let mut h = harness_on(UNHURRIED, false);
        h.owner.quit_session(1, false);
        let Some(Request::PreserveForQuit { done, .. }) =
            futures::executor::block_on(h.requests.next())
        else {
            panic!("expected preservation request");
        };
        done.send(QuitPreserve::Ready { clean: true }).unwrap();
        let (exit, finish_quit) = h
            .exits
            .recv_timeout(UNHURRIED.step)
            .expect("job timeout must not hold ordinary quit");
        assert_eq!(exit, Exit::Finished { code: 0 });
        assert_eq!(finish_quit, Some(true));

        // Updater relaunch after installer launch is irrevocable even if workspace write fails.
        let mut relaunch = harness_on(UNHURRIED, true);
        relaunch.owner.relaunch();
        let Some(Request::Preserve(done)) = futures::executor::block_on(relaunch.requests.next())
        else {
            panic!("expected relaunch preservation request");
        };
        done.send(false).unwrap();
        let (exit, finish_quit) = relaunch
            .exits
            .recv_timeout(UNHURRIED.step)
            .expect("updater relaunch must still exit");
        assert_eq!(exit, Exit::Finished { code: 0 });
        assert_eq!(finish_quit, None);
    }

    /// The reason that `leave` asks for, for each way out.
    #[test]
    fn an_exit_names_what_ended_the_app() {
        let exit = |h: &mut Harness| {
            loop {
                match futures::executor::block_on(h.requests.next()).expect("a request") {
                    Request::Preserve(done) => {
                        done.send(true).unwrap();
                        break;
                    }
                    Request::PreserveForQuit { done, .. } => {
                        done.send(QuitPreserve::Ready { clean: true }).unwrap();
                        break;
                    }
                    _ => {}
                }
            }
            h.exits.recv_timeout(UNHURRIED.system).expect("an exit");
            h.owner.shared.reason()
        };
        type Way = fn(&Owner);
        let ways: [(Way, Reason); 6] = [
            (|owner| owner.quit_session(1, false), Reason::Graceful),
            (Owner::quit_without_windows, Reason::Graceful),
            (Owner::relaunch, Reason::RecoveryRelaunch),
            (Owner::system_shutdown, Reason::SystemShutdown),
            // The system ends the session while the reader's quit is under way.
            (
                |owner| {
                    owner.quit_session(1, false);
                    owner.system_shutdown();
                },
                Reason::SystemShutdown,
            ),
            (|owner| owner.coordinator.request_fatal(3), Reason::Fatal),
        ];
        for (index, (leave, reason)) in ways.into_iter().enumerate() {
            let mut h = harness_on(UNHURRIED, true);
            leave(&h.owner);
            assert_eq!(exit(&mut h), reason, "{index}");
            // The exit is queued, but the app has not left yet.
            h.owner.system_shutdown();
            assert_eq!(h.owner.shared.reason(), Reason::SystemShutdown, "{index}");
        }

        // The system can also ask when only the cleanup of a quit is left.
        let (tx, mut requests) = mpsc::unbounded();
        let (sweeping, swept) = std_mpsc::channel();
        let (go_on, waiting) = std_mpsc::channel::<()>();
        let (sweeping, waiting) = (Mutex::new(sweeping), Mutex::new(waiting));
        let (ended, exits) = std_mpsc::channel();
        let owner = Owner::new(
            UNHURRIED,
            tx,
            || true,
            move || {
                sweeping.lock().unwrap().send(()).unwrap();
                waiting.lock().unwrap().recv().unwrap();
            },
            move |_, _, _| ended.send(()).unwrap(),
        );
        owner.quit_without_windows();
        let Some(Request::Preserve(done)) = futures::executor::block_on(requests.next()) else {
            panic!("expected preservation");
        };
        done.send(true).unwrap();
        swept.recv_timeout(UNHURRIED.system).unwrap();
        owner.system_shutdown();
        go_on.send(()).unwrap();
        exits.recv_timeout(UNHURRIED.system).unwrap();
        assert_eq!(owner.shared.reason(), Reason::SystemShutdown);
    }

    #[test]
    fn end_session_query_write_failure_keeps_block_reason_until_cancel_or_forced_end() {
        let mut h = harness_on(UNHURRIED, true);
        let mut end_session = EndSession::default();
        let mut block_reasons = Vec::new();
        let mut destroyed = 0usize;

        let shared = h.owner.shared.clone();
        let responder = thread::spawn(move || {
            // 1. Non-critical query: write fails.
            let Some(Request::Preserve(done)) = futures::executor::block_on(h.requests.next())
            else {
                panic!("expected first query preservation");
            };
            done.send(false).unwrap();
            // 2. Retry query after cancel: write succeeds.
            let Some(Request::Preserve(done)) = futures::executor::block_on(h.requests.next())
            else {
                panic!("expected second query preservation");
            };
            done.send(true).unwrap();
            // 3. Another non-critical query: write fails, then forced WM_ENDSESSION arrives.
            let Some(Request::Preserve(done)) = futures::executor::block_on(h.requests.next())
            else {
                panic!("expected third query preservation");
            };
            done.send(false).unwrap();
            let Some(Request::Preserve(done)) = futures::executor::block_on(h.requests.next())
            else {
                panic!("expected forced end-session preservation");
            };
            done.send(false).unwrap();
        });

        // 1. Write failure on non-critical log-off query with unsaved work: refuses and keeps block reason.
        let allow = end_session.query(
            false,
            || Some("Saving recovery copy".into()),
            |reason| block_reasons.push(reason.to_owned()),
            || destroyed += 1,
            || shared.preserve_for_query(UNHURRIED.preservation),
            || unreachable!("non-critical query must not start system shutdown"),
        );
        assert!(
            !allow,
            "write failure with unsaved work must refuse log-off"
        );
        assert_eq!(block_reasons.len(), 1);
        assert_eq!(destroyed, 0, "block reason must stay active while refusing");
        assert!(
            h.exits.recv_timeout(Duration::from_millis(200)).is_err(),
            "refused non-critical query must not exit on its own"
        );

        // 2. Cancelled query (WM_ENDSESSION wparam == 0): clears block reason, does not exit.
        end_session.end(
            false,
            || destroyed += 1,
            || unreachable!("cancelled query must not start system shutdown"),
        );
        assert_eq!(destroyed, 1, "cancelled query must clear the block reason");
        assert!(
            h.exits.recv_timeout(Duration::from_millis(200)).is_err(),
            "cancelled query must keep the app alive"
        );

        // 3. Subsequent non-critical query succeeds: clears block reason and allows log-off.
        let allow = end_session.query(
            false,
            || Some("Saving recovery copy".into()),
            |reason| block_reasons.push(reason.to_owned()),
            || destroyed += 1,
            || shared.preserve_for_query(UNHURRIED.preservation),
            || unreachable!(),
        );
        assert!(allow, "written preservation must allow log-off");
        assert_eq!(destroyed, 2, "success must destroy the block reason");

        // 4. Write failure followed by forced end (WM_ENDSESSION wparam != 0): exits cleanly.
        let allow = end_session.query(
            false,
            || Some("Saving recovery copy".into()),
            |reason| block_reasons.push(reason.to_owned()),
            || destroyed += 1,
            || shared.preserve_for_query(UNHURRIED.preservation),
            || unreachable!(),
        );
        assert!(!allow);
        assert_eq!(destroyed, 2);
        end_session.end(
            true,
            || destroyed += 1,
            || {
                h.owner.system_shutdown();
                let result = h.owner.shared.wait_preservation_settled(UNHURRIED.system);
                assert_eq!(result, Preservation::Failed);
            },
        );
        assert_eq!(destroyed, 3);
        let (exit, finish_quit) = h
            .exits
            .recv_timeout(UNHURRIED.system)
            .expect("forced end-session must exit");
        assert_eq!(exit, Exit::Finished { code: 0 });
        assert_eq!(finish_quit, None);
        responder.join().unwrap();
    }

    #[test]
    fn the_answer_to_an_ending_session_waits_for_the_exit() {
        let mut rest = None;
        hold_until_exit(Duration::from_secs(60), |_| {}, |left| rest = Some(left));
        assert!(
            rest.unwrap() > Duration::ZERO,
            "preservation alone must not answer"
        );
        let bound = Duration::from_millis(20);
        hold_until_exit(
            bound,
            |bound| thread::sleep(bound * 2),
            |left| rest = Some(left),
        );
        assert_eq!(rest, Some(Duration::ZERO), "one bound for both");
    }

    /// The profile's disk does not answer.
    #[test]
    fn an_end_is_not_held_up_by_a_disk_that_does_not_answer() {
        let (asked, asks) = std_mpsc::channel();
        let (release, stuck) = std_mpsc::channel::<()>();
        leave_traces(Duration::from_millis(50), move || {
            asked.send(()).unwrap();
            let _ = stuck.recv();
        });
        assert!(asks.recv_timeout(Duration::from_secs(30)).is_ok());
        drop(release);
    }

    #[test]
    fn end_session_critical_and_stalled_forced_shutdown_exit_on_their_rules() {
        // Critical query with write failure still allows and exits.
        let mut critical = harness_on(UNHURRIED, true);
        let mut end_session = EndSession::default();
        let mut destroyed = 0usize;
        let responder = thread::spawn(move || {
            let Some(Request::Preserve(done)) =
                futures::executor::block_on(critical.requests.next())
            else {
                panic!("expected critical preservation");
            };
            done.send(false).unwrap();
        });
        let allow = end_session.query(
            true,
            || Some("Saving recovery copy".into()),
            |_| {},
            || destroyed += 1,
            || unreachable!("critical query starts system shutdown directly"),
            || {
                critical.owner.system_shutdown();
                critical
                    .owner
                    .shared
                    .wait_preservation_settled(UNHURRIED.preservation)
            },
        );
        assert!(allow, "critical shutdown cannot be refused");
        assert_eq!(destroyed, 1);
        let (exit, finish_quit) = critical
            .exits
            .recv_timeout(UNHURRIED.system)
            .expect("critical shutdown must exit");
        assert_eq!(exit, Exit::Finished { code: 0 });
        assert_eq!(finish_quit, None);
        responder.join().unwrap();

        // Forced shutdown whose preservation stalls hits the system deadline and exits.
        let mut stalled = harness(true);
        let mut end_session = EndSession::default();
        let (release_tx, release_rx) = std_mpsc::channel::<()>();
        let keep_receiver = thread::spawn(move || {
            let _req = futures::executor::block_on(stalled.requests.next());
            let _ = release_rx.recv();
        });
        end_session.end(
            true,
            || {},
            || {
                stalled.owner.system_shutdown();
                let result = stalled
                    .owner
                    .shared
                    .wait_preservation_settled(Duration::from_secs(30));
                assert_eq!(result, Preservation::Failed);
            },
        );
        let (exit, finish_quit) = stalled
            .exits
            .recv_timeout(Duration::from_secs(30))
            .expect("system deadline must force exit");
        drop(release_tx);
        keep_receiver.join().unwrap();
        assert_eq!(
            exit,
            Exit::Forced {
                clock: crate::jobs::shutdown::Clock::System,
                code: 0
            }
        );
        assert_eq!(finish_quit, None);
    }
}
