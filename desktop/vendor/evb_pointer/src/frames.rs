//! What a scroll did to each frame, for `--log`: times, distances and nothing of the document.
//! The platform opens `wheel` and `frame` around its callbacks, the viewer fills in what it did
//! there, and a thread of the program takes the records and writes them. Off, all of it is one
//! relaxed load. All times are seconds on the clock of AppKit's events, ticks and drawables.
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Many seconds of a scroll at 120 Hz. A record beyond it is counted, not kept.
pub const LIMIT: usize = 8192;
/// Frames this long after a wheel event are still part of the scroll.
const TAIL: f64 = 1.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wheel {
    /// When the system made the event, and when it reached the program.
    pub stamped: f64,
    pub arrived: f64,
    /// How far it moved the page.
    pub applied: [f64; 2],
    /// A wheel that turns in steps. Trackpads and smoothing programs send pixels.
    pub stepped: bool,
}

/// The refresh a frame callback answers, and the one its picture is meant for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tick {
    pub at: f64,
    pub target: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub id: u64,
    pub tick: Option<Tick>,
    /// The main thread's part, with the wait for a drawable in it. It lays out until `painting`,
    /// draws until `sending`, then hands the drawing to the renderer.
    pub started: f64,
    pub painting: Option<f64>,
    pub sending: Option<f64>,
    pub ended: f64,
    /// That wait. `None` when the frame drew nothing.
    pub waited: Option<f64>,
    pub view: Option<View>,
    pub limits: Option<Limits>,
    /// Page pictures drawn for the first time, which copies them to the GPU.
    pub uploads: u32,
}

/// The view that the wheel moves, in one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub scroll: [f64; 2],
    /// Seconds of the layout that went into choosing and placing its pages.
    pub placing: f64,
    /// Seconds spent in UI layout and tile planning.
    pub layout_plan: f64,
    /// Tiles in sight that were not there yet.
    pub missing: usize,
    /// Exact visible tile rows ready before any suppression.
    pub ready_rows: usize,
    /// Exact visible tile rows actually painted.
    pub painted_rows: usize,
}

/// What makes GPUI draw fewer frames than the display could show, and the size of its pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub low_power: bool,
    pub hot: bool,
    pub active: bool,
    pub scale: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Record {
    Wheel(Wheel),
    Frame(Frame),
    /// The time the display showed a frame. `None` for one it dropped.
    Shown {
        id: u64,
        at: Option<f64>,
    },
}

#[derive(Debug, Default)]
pub struct Records {
    pub kept: Vec<Record>,
    pub dropped: u64,
}

const SHOWN_CAP: usize = 512;

static ON: AtomicBool = AtomicBool::new(false);
static RECORDS: Mutex<Records> = Mutex::new(Records {
    kept: Vec::new(),
    dropped: 0,
});
static SHOWN: Mutex<std::collections::VecDeque<(u64, Option<f64>)>> =
    Mutex::new(std::collections::VecDeque::new());

thread_local! {
    static WHEEL: Cell<Option<([f64; 2], bool)>> = const { Cell::new(None) };
    static LAST_WHEEL: Cell<f64> = const { Cell::new(f64::NEG_INFINITY) };
    static FRAME: Cell<Option<Frame>> = const { Cell::new(None) };
    static CURRENT: Cell<Option<(u64, f64, Option<f64>)>> = const { Cell::new(None) };
    static WANT_SHOWN: Cell<Option<u64>> = const { Cell::new(None) };
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

/// Called once, before the first window opens.
pub fn start() {
    RECORDS.lock().unwrap().kept = Vec::with_capacity(LIMIT);
    ON.store(true, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Hands the records over, oldest first. Their space is made before the lock is taken, so that a
/// frame waits for a swap at most and never allocates.
pub fn take() -> Records {
    let empty = Records {
        kept: Vec::with_capacity(LIMIT),
        dropped: 0,
    };
    std::mem::replace(&mut *RECORDS.lock().unwrap(), empty)
}

fn keep(record: Record) {
    let mut records = RECORDS.lock().unwrap();
    if records.kept.len() < LIMIT {
        records.kept.push(record);
    } else {
        records.dropped += 1;
    }
}

pub fn now() -> f64 {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            safe fn clock_gettime_nsec_np(clock: u32) -> u64;
        }
        const CLOCK_UPTIME_RAW: u32 = 8;
        clock_gettime_nsec_np(CLOCK_UPTIME_RAW) as f64 / 1e9
    }
    #[cfg(not(target_os = "macos"))]
    {
        static START: std::sync::LazyLock<std::time::Instant> =
            std::sync::LazyLock::new(std::time::Instant::now);
        START.elapsed().as_secs_f64()
    }
}

/// Around the delivery of a wheel event that the system stamped at `stamped`.
pub fn wheel<T>(stamped: f64, deliver: impl FnOnce() -> T) -> T {
    if !on() {
        return deliver();
    }
    let arrived = now();
    WHEEL.set(None);
    let result = deliver();
    // One that moved no page, such as a list's, is no part of this.
    if let Some((applied, stepped)) = WHEEL.take() {
        LAST_WHEEL.set(now());
        keep(Record::Wheel(Wheel {
            stamped,
            arrived,
            applied,
            stepped,
        }));
    }
    result
}

/// How far the wheel event being delivered moved the page.
pub fn applied(by: [f64; 2], stepped: bool) {
    if on() {
        WHEEL.set(Some((by, stepped)));
    }
}

/// Around one frame callback of the platform.
pub fn frame<T>(tick: impl FnOnce() -> Option<Tick>, draw: impl FnOnce() -> T) -> T {
    if !on() {
        return draw();
    }
    let started = now();
    let id = NEXT.get();
    NEXT.set(id + 1);
    let tick = tick();
    let period = tick
        .map(|t| t.target - t.at)
        .filter(|&p| p > 0.0 && p < 1.0);
    CURRENT.set(Some((id, started, period)));
    WANT_SHOWN.set(None);
    let record_frame = started - LAST_WHEEL.get() <= TAIL;
    if record_frame {
        FRAME.set(Some(Frame {
            id,
            tick,
            started,
            painting: None,
            sending: None,
            ended: started,
            waited: None,
            view: None,
            limits: None,
            uploads: 0,
        }));
    }
    let result = draw();
    CURRENT.set(None);
    WANT_SHOWN.set(None);
    if record_frame && let Some(frame) = FRAME.take() {
        keep(Record::Frame(Frame {
            ended: now(),
            ..frame
        }));
    }
    result
}

/// Active platform frame `(id, started_secs, period_secs)` when inside `frame()`.
pub fn current() -> Option<(u64, f64, Option<f64>)> {
    CURRENT.get()
}

/// Marks the active frame so `drawable` attaches a presentation callback for it.
pub fn want_shown() -> Option<u64> {
    let (id, ..) = CURRENT.get()?;
    WANT_SHOWN.set(Some(id));
    Some(id)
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

/// Changes the frame being drawn, if the log has one.
fn update(change: impl FnOnce(&mut Frame)) -> Option<u64> {
    let mut frame = FRAME.get()?;
    change(&mut frame);
    FRAME.set(Some(frame));
    Some(frame.id)
}

/// What the frame being drawn shows of the view that the wheel moves.
pub fn view(view: View) {
    update(|frame| frame.view = Some(view));
}

/// Updates the painted sharp row count after GPU painting if any tile failed.
pub fn painted_rows(rows: usize) {
    update(|frame| {
        if let Some(view) = &mut frame.view {
            view.painted_rows = rows;
        }
    });
}

/// The layout is done and the first page area draws, under `limits`.
pub fn painting(limits: impl FnOnce() -> Limits) {
    update(|frame| {
        frame.painting.get_or_insert_with(now);
        frame.limits.get_or_insert_with(limits);
    });
}

/// `count` page pictures were drawn for the first time.
pub fn uploads(count: u32) {
    update(|frame| frame.uploads += count);
}

/// The drawing is complete and goes to the renderer.
pub fn sending() {
    update(|frame| frame.sending = Some(now()));
}

/// The frame being drawn waited this long for its drawable. Returns the frame to report as shown.
pub fn drawable(waited: f64) -> Option<u64> {
    let wanted = WANT_SHOWN.take();
    update(|frame| frame.waited = Some(waited)).or(wanted)
}

/// From any thread, once the display showed or dropped a frame.
pub fn shown(id: u64, at: Option<f64>) {
    if on() {
        let mut shown = SHOWN.lock().unwrap();
        if shown.len() >= SHOWN_CAP {
            shown.pop_front();
        }
        shown.push_back((id, at));
    }
    keep(Record::Shown { id, at });
}
