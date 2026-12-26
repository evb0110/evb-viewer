//! Demand-driven wakeup gate for the Windows `VSyncProvider` thread.
//!
//! Kept free of Win32 types so the viewer's cross-platform test suite can
//! exercise its ordering and shutdown invariants on every host OS.

use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VSyncWait {
    /// A window (or platform wake) explicitly asked for a frame pass.
    Requested,
    /// No explicit request arrived before the cloaked-demand recheck timeout.
    Recheck,
    /// The graphics session is stopping and the thread should exit.
    Stopped,
}

#[derive(Default)]
struct State {
    requested: bool,
    stopped: bool,
}

/// Parks the vsync thread while every window is idle and wakes it as soon as a
/// window asks for a frame or the graphics session stops.
pub(crate) struct VSyncWaker {
    state: Mutex<State>,
    condvar: Condvar,
}

impl VSyncWaker {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            condvar: Condvar::new(),
        }
    }

    /// Marks work pending and wakes the vsync thread if it is parked.
    pub(crate) fn wake(&self) {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        state.requested = true;
        self.condvar.notify_one();
    }

    /// Blocks until a frame has been requested, [`Self::stop`] has been called,
    /// or `timeout` elapses (used only while a cloaked window has outstanding
    /// demand that could uncloak without a window message).
    ///
    /// Leaves `requested` set until the caller explicitly clears it via
    /// [`Self::take_request`] after `wait_for_vsync` and before scanning
    /// windows.
    pub(crate) fn wait_until_requested_or_timeout(&self, timeout: Option<Duration>) -> VSyncWait {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        match timeout {
            None => {
                while !state.requested && !state.stopped {
                    state = self
                        .condvar
                        .wait(state)
                        .unwrap_or_else(|err| err.into_inner());
                }
                if state.stopped {
                    VSyncWait::Stopped
                } else {
                    VSyncWait::Requested
                }
            }
            Some(duration) => {
                let deadline = Instant::now() + duration;
                while !state.requested && !state.stopped {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        return VSyncWait::Recheck;
                    };
                    if remaining.is_zero() {
                        return VSyncWait::Recheck;
                    }
                    let (next, result) = self
                        .condvar
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(|err| err.into_inner());
                    state = next;
                    if result.timed_out() && !state.requested && !state.stopped {
                        return VSyncWait::Recheck;
                    }
                }
                if state.stopped {
                    VSyncWait::Stopped
                } else {
                    VSyncWait::Requested
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_until_requested(&self) -> bool {
        matches!(
            self.wait_until_requested_or_timeout(None),
            VSyncWait::Requested
        )
    }

    /// Clears the pending request flag and returns its previous value.
    ///
    /// Called before `device_monitor()` and before clearing per-window
    /// `frame_requested` flags so that any `wake()` arriving during recovery or
    /// window scanning remains armed for the next pass.
    pub(crate) fn take_request(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        std::mem::replace(&mut state.requested, false)
    }

    /// Returns whether [`Self::stop`] has been called.
    pub(crate) fn is_stopped(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .stopped
    }

    /// Signals the vsync thread to exit and wakes it immediately if parked.
    pub(crate) fn stop(&self) {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        state.stopped = true;
        self.condvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        prelude::v1::test,
        sync::{Arc, Barrier, mpsc},
        thread,
        time::Duration,
    };

    #[test]
    fn wake_before_wait_proceeds_immediately_and_take_clears_request() {
        let waker = VSyncWaker::new();
        waker.wake();
        assert!(waker.wait_until_requested());
        assert!(waker.take_request());
        assert!(!waker.take_request());
        assert!(!waker.is_stopped());
    }

    #[test]
    fn wait_parks_until_wake_and_mid_pass_wake_stays_armed() {
        let waker = Arc::new(VSyncWaker::new());
        let ready = Arc::new(Barrier::new(2));
        let mid_pass = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();

        let worker = {
            let waker = Arc::clone(&waker);
            let ready = Arc::clone(&ready);
            let mid_pass = Arc::clone(&mid_pass);
            let resume = Arc::clone(&resume);
            thread::spawn(move || {
                ready.wait();
                assert!(waker.wait_until_requested());
                assert!(waker.take_request());
                // Synchronize mid-pass while the producer submits another wake
                // (e.g., during device recovery or window scanning).
                mid_pass.wait();
                resume.wait();
                assert!(waker.wait_until_requested());
                assert!(waker.take_request());
                tx.send(true).unwrap();
            })
        };

        ready.wait();
        waker.wake();
        mid_pass.wait();
        waker.wake();
        resume.wait();

        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
        worker.join().unwrap();
    }

    #[test]
    fn stop_unblocks_parked_waiter_immediately() {
        let waker = Arc::new(VSyncWaker::new());
        let ready = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();

        let worker = {
            let waker = Arc::clone(&waker);
            let ready = Arc::clone(&ready);
            thread::spawn(move || {
                ready.wait();
                tx.send(waker.wait_until_requested()).unwrap();
            })
        };

        ready.wait();
        waker.stop();
        assert!(waker.is_stopped());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(false));
        worker.join().unwrap();
    }

    #[test]
    fn stop_wins_even_when_a_wake_was_already_pending() {
        let waker = VSyncWaker::new();
        waker.wake();
        waker.stop();
        assert!(!waker.wait_until_requested());
        assert!(waker.is_stopped());
    }

    #[test]
    fn timed_wait_returns_recheck_without_consuming_later_request() {
        let waker = VSyncWaker::new();
        assert_eq!(
            waker.wait_until_requested_or_timeout(Some(Duration::from_millis(5))),
            VSyncWait::Recheck
        );
        assert!(!waker.take_request());

        waker.wake();
        assert_eq!(
            waker.wait_until_requested_or_timeout(Some(Duration::from_secs(5))),
            VSyncWait::Requested
        );
        assert!(waker.take_request());
    }

    #[test]
    fn timed_wait_wakes_immediately_on_wake_or_stop() {
        let waker = Arc::new(VSyncWaker::new());
        let ready = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();

        let worker = {
            let waker = Arc::clone(&waker);
            let ready = Arc::clone(&ready);
            thread::spawn(move || {
                ready.wait();
                tx.send(waker.wait_until_requested_or_timeout(Some(Duration::from_secs(30))))
                    .unwrap();
                assert!(waker.take_request());
                ready.wait();
                tx.send(waker.wait_until_requested_or_timeout(Some(Duration::from_secs(30))))
                    .unwrap();
            })
        };

        ready.wait();
        waker.wake();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(VSyncWait::Requested)
        );

        ready.wait();
        waker.stop();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(VSyncWait::Stopped)
        );
        worker.join().unwrap();
    }
}
