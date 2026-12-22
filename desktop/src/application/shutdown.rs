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
#[cfg(unix)]
mod signals;

use crate::{
    jobs::{
        self,
        shutdown::{Clocks, Context, Coordinator, Exit, Phases, Reason, Step, StepError},
    },
    workspace::session,
};
use futures::{StreamExt, channel::mpsc};
use gpui::App;
use std::{
    sync::{Condvar, Mutex, OnceLock, mpsc as std_mpsc},
    thread,
    time::{Duration, Instant},
};

enum Request {
    /// Make the session durable; answer whether all of it reached the disk.
    Preserve(std_mpsc::Sender<bool>),
    /// The reason to show while unsaved work is preserved, if any document holds some.
    #[cfg_attr(not(windows), allow(dead_code))]
    Unsaved(std_mpsc::Sender<Option<String>>),
    /// The system asked to terminate: the reader's quit, with its prompts.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Quit,
    /// Shutdown has finished: GPUI quits.
    Exit,
}

struct Owner {
    coordinator: Coordinator,
    requests: mpsc::UnboundedSender<Request>,
    /// Preservation has settled.
    preserved: (Mutex<bool>, Condvar),
}

static OWNER: OnceLock<Owner> = OnceLock::new();

fn send(request: Request) -> bool {
    OWNER
        .get()
        .is_some_and(|owner| owner.requests.unbounded_send(request).is_ok())
}

fn settle_preservation() {
    if let Some(owner) = OWNER.get() {
        let (preserved, wake) = &owner.preserved;
        *preserved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = true;
        wake.notify_all();
    }
}

/// Waits at most `bound` for preservation to settle.
#[cfg_attr(not(windows), allow(dead_code))]
fn wait_preserved(bound: Duration) -> bool {
    let Some(owner) = OWNER.get() else {
        return true;
    };
    let (preserved, wake) = &owner.preserved;
    let guard = preserved
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let (guard, _) = wake
        .wait_timeout_while(guard, bound, |preserved| !*preserved)
        .unwrap_or_else(|poison| poison.into_inner());
    *guard
}

fn preservation(_: Context) -> Vec<Step> {
    vec![
        Step::new("workspace", || {
            let (done, written) = std_mpsc::channel();
            if !send(Request::Preserve(done)) {
                return Err(StepError::Failed("the application has stopped".into()));
            }
            match written.recv() {
                Ok(true) => Ok(()),
                Ok(false) => Err(StepError::Failed(
                    "a draft or checkpoint was not written".into(),
                )),
                Err(_) => Err(StepError::Failed(
                    "the application stopped before it was preserved".into(),
                )),
            }
        }),
        Step::new("jobs", || match jobs::existing_app() {
            Some(supervisor) if !supervisor.stop_all(true, Instant::now() + Clocks::BASE.step) => {
                Err(StepError::Failed("a job outlived its stop".into()))
            }
            _ => Ok(()),
        }),
    ]
}

fn cleanup(_: Context) -> Vec<Step> {
    settle_preservation();
    vec![Step::new("scratch", || {
        if let Some(supervisor) = jobs::existing_app() {
            supervisor.sweep();
        }
        Ok(())
    })]
}

fn exit(exit: Exit) {
    settle_preservation();
    match exit {
        Exit::Finished { code } => {
            // GPUI's quit gives its handlers 200 ms; the margin bounds a stalled one.
            let quitting = send(Request::Exit);
            let _ = thread::Builder::new()
                .name("evb-shutdown-exit".into())
                .spawn(move || {
                    if quitting {
                        thread::sleep(Clocks::BASE.force_margin);
                    }
                    std::process::exit(code);
                });
        }
        Exit::Forced { code, .. } => std::process::exit(code),
    }
}

/// Becomes the shutdown owner of this process and installs the system's end-session handlers.
pub fn install(cx: &mut App) {
    let (requests, mut receiver) = mpsc::unbounded();
    let coordinator = Coordinator::new(
        Clocks::BASE,
        Phases {
            preservation: Box::new(preservation),
            cleanup: Box::new(cleanup),
            log: Box::new(|line| stderr_line!("evb-viewer-next: {line}")),
        },
        exit,
    );
    let owner = Owner {
        coordinator,
        requests,
        preserved: (Mutex::new(false), Condvar::new()),
    };
    if OWNER.set(owner).is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        while let Some(request) = receiver.next().await {
            cx.update(|cx| match request {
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
                Request::Unsaved(done) => {
                    let reason = session::unsaved(cx).then(|| {
                        let strings = &cx
                            .global::<crate::shell::settings::Settings>()
                            .active
                            .strings;
                        strings
                            .text("activity.operationRecoverySnapshot")
                            .to_owned()
                    });
                    let _ = done.send(reason);
                }
                Request::Quit => session::quit(cx),
                Request::Exit => cx.quit(),
            });
        }
    })
    .detach();
    #[cfg(unix)]
    if let Err(error) = signals::install() {
        stderr_line!("evb-viewer-next: cannot handle termination signals: {error}");
    }
    #[cfg(windows)]
    end_session::install();
    #[cfg(target_os = "macos")]
    gpui_platform_macos::on_termination_request(|| {
        send(Request::Quit);
    });
}

/// The reader's quit after every window closed: graceful.
pub fn quit(cx: &mut App) {
    match OWNER.get() {
        Some(owner) => owner.coordinator.request_quit(Reason::Graceful, None, None),
        None => cx.quit(),
    }
}

/// An update install's exit: the windows stay for the next start.
pub fn relaunch(cx: &mut App) {
    match OWNER.get() {
        Some(owner) => owner
            .coordinator
            .request_quit(Reason::RecoveryRelaunch, None, None),
        None => cx.quit(),
    }
}

/// The system ends the session: preserve everything, ask nothing, exit within the system clock.
/// Callable from any thread.
fn system_shutdown() {
    if let Some(owner) = OWNER.get() {
        stderr_line!("evb-viewer-next: the system ends the session; preserving it before exit");
        owner.coordinator.request_system_shutdown();
    }
}

/// The reader's quit stopped at a prompt or a busy window: a waiting system request is refused.
pub fn quit_cancelled() {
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
        .set(Owner {
            coordinator: Coordinator::new(
                Clocks::BASE,
                Phases {
                    preservation: Box::new(preservation),
                    cleanup: Box::new(|_| Vec::new()),
                    log: Box::new(|_| {}),
                },
                |_| {},
            ),
            requests,
            preserved: (Mutex::new(false), Condvar::new()),
        })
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
