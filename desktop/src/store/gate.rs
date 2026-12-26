//! The end of this process's right to write into its store.
//!
//! An exit gives the store and the profile to the next start, and an update starts that one at once. The
//! threads of this process run on until it is gone: a Save whose drive answers just then, a checkpoint, a
//! notice. So the exit first closes this gate for good, and only then gives anything away.
//!
//! `write` holds the gate for one local change of our own files, never across a call to a drive of the user:
//! that could take for ever, and the exit waits for these changes. A step on such a drive asks
//! `reach::still_wanted` instead, which only looks whether the gate is closed. What the gate stops looks to the
//! next start like a crash at that point.
use std::{
    io,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

struct Gate {
    state: Mutex<State>,
    ended: Condvar,
}

struct State {
    writes: usize,
    is_closed: bool,
}

/// One change that is under way until this is dropped.
pub(crate) struct Write(&'static Gate);

static GATE: Gate = Gate::new();

pub(crate) fn write() -> io::Result<Write> {
    GATE.write()
}

pub(crate) fn is_closed() -> bool {
    GATE.lock().is_closed
}

/// No change begins from here on.
pub(crate) fn close() {
    GATE.close();
}

/// Whether the changes that were under way at `close` have ended, within `limit`.
pub(crate) fn has_drained(limit: Duration) -> bool {
    GATE.has_drained(limit)
}

pub(crate) fn refusal() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the app has ended")
}

impl Gate {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                writes: 0,
                is_closed: false,
            }),
            ended: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&'static self) -> io::Result<Write> {
        let mut state = self.lock();
        if state.is_closed {
            return Err(refusal());
        }
        state.writes += 1;
        Ok(Write(self))
    }

    fn close(&self) {
        self.lock().is_closed = true;
    }

    fn has_drained(&self, limit: Duration) -> bool {
        let waited = self
            .ended
            .wait_timeout_while(self.lock(), limit, |state| state.writes > 0);
        waited.unwrap_or_else(PoisonError::into_inner).0.writes == 0
    }
}

impl Drop for Write {
    fn drop(&mut self) {
        self.0.lock().writes -= 1;
        self.0.ended.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_waits_for_a_write_and_takes_no_other() {
        for is_slow in [false, true] {
            let gate: &'static Gate = Box::leak(Box::new(Gate::new()));
            let write = gate.write().unwrap();
            let (looked, has_looked) = std::sync::mpsc::channel::<()>();
            let writer = std::thread::spawn(move || {
                while !gate.lock().is_closed {
                    std::thread::yield_now();
                }
                assert!(gate.write().is_err());
                if is_slow {
                    has_looked.recv().unwrap();
                } else {
                    // chance-ok: only makes it likely that the end waits already; every order must pass
                    std::thread::sleep(Duration::from_millis(50));
                }
                drop(write);
            });
            let limit = Duration::from_millis(if is_slow { 100 } else { 30_000 });
            gate.close();
            assert_eq!(gate.has_drained(limit), !is_slow);
            let _ = looked.send(());
            writer.join().unwrap();
            assert!(gate.write().is_err());
        }
    }
}
