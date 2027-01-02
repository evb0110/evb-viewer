//! Platform frame boundaries and display presentation times for the interaction log.
//! Everything does nothing until [`start`] is called. Every clock is seconds on the host's
//! monotonic clock (on macOS, `CACurrentMediaTime`, the same base `CADisplayLink` and Metal use).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// One display-link refresh: when it fired and the presentation time it aimed at.
#[derive(Clone, Copy, Debug)]
pub struct Tick {
    pub at: f64,
    pub target: f64,
}

pub const SHOWN_CAP: usize = 512;

static ON: AtomicBool = AtomicBool::new(false);
static SHOWN: Mutex<VecDeque<(u64, Option<f64>)>> = Mutex::new(VecDeque::new());

thread_local! {
    static CURRENT: Cell<Option<(u64, f64, Option<f64>)>> = const { Cell::new(None) };
    static WANT_SHOWN: Cell<Option<u64>> = const { Cell::new(None) };
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

/// Turns collection on for the rest of the process.
pub fn start() {
    ON.store(true, Ordering::Release);
}

/// Whether collection has been started.
#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Seconds on the clock the display uses.
pub fn now() -> f64 {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "QuartzCore", kind = "framework")]
        unsafe extern "C" {
            fn CACurrentMediaTime() -> f64;
        }
        // SAFETY: Plain C function with no arguments.
        unsafe { CACurrentMediaTime() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        ORIGIN.get_or_init(Instant::now).elapsed().as_secs_f64()
    }
}

/// Records the active frame's start time and refresh period so the viewer can ask for its
/// presentation time.
pub fn frame<T>(tick: impl FnOnce() -> Option<Tick>, draw: impl FnOnce() -> T) -> T {
    if !on() {
        return draw();
    }
    let started = now();
    let id = NEXT.get();
    NEXT.set(id + 1);
    let period = tick()
        .map(|t| t.target - t.at)
        .filter(|&p| p > 0.0 && p < 1.0);
    CURRENT.set(Some((id, started, period)));
    WANT_SHOWN.set(None);
    let result = draw();
    CURRENT.set(None);
    WANT_SHOWN.set(None);
    result
}

/// Active platform frame `(id, started_secs, period_secs)` when inside [`frame`].
pub fn current() -> Option<(u64, f64, Option<f64>)> {
    CURRENT.get()
}

/// Marks the active frame so [`drawable`] attaches a presentation callback for it.
pub fn want_shown() -> Option<u64> {
    let (id, ..) = CURRENT.get()?;
    WANT_SHOWN.set(Some(id));
    Some(id)
}

/// Returns the frame id to report as shown if the active frame asked for it.
pub fn drawable() -> Option<u64> {
    WANT_SHOWN.take()
}

/// From any thread, once the display showed or dropped a frame.
pub fn shown(id: u64, at: Option<f64>) {
    if !on() {
        return;
    }
    let mut shown = SHOWN.lock().unwrap();
    if shown.len() >= SHOWN_CAP {
        shown.pop_front();
    }
    shown.push_back((id, at));
}

/// Looks up `(frame_id, presented_at)` entries recorded by the display without removing them,
/// so two panes in one frame both see the presentation time.
pub fn fill_shown(targets: &mut [(u64, Option<Option<f64>>)]) {
    let shown = SHOWN.lock().unwrap();
    for (id, slot) in targets {
        if slot.is_none()
            && let Some(&(_, at)) = shown.iter().rev().find(|&&(sid, _)| sid == *id)
        {
            *slot = Some(at);
        }
    }
}
