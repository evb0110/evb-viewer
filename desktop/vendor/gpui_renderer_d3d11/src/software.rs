//! Drawing without the graphics driver, after it failed (EVB Viewer).
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};

/// Two lost devices within this time are a failing driver, not one reset.
const LOSS_WINDOW: Duration = Duration::from_secs(5 * 60);

type Notify = Box<dyn Fn() + Send + Sync>;
type AdapterNotify = Box<dyn Fn(Option<&str>) + Send + Sync>;

static SOFTWARE: AtomicBool = AtomicBool::new(false);
static PRESENTED: AtomicBool = AtomicBool::new(false);
static ON_FAILURE: OnceLock<Notify> = OnceLock::new();
static ON_ADAPTER: OnceLock<AdapterNotify> = OnceLock::new();
static ON_PRESENT: OnceLock<Notify> = OnceLock::new();
static DRILL: AtomicU8 = AtomicU8::new(0);

/// Uses Windows' own software adapter for every device made from now on.
pub fn draw_in_software() {
    SOFTWARE.store(true, Ordering::Release);
}

/// Whether the driver has been given up for the rest of this process.
pub fn draws_in_software() -> bool {
    SOFTWARE.load(Ordering::Acquire)
}

/// Sets what runs, on any thread, when a failing driver is given up.
pub fn on_driver_failure(notify: impl Fn() + Send + Sync + 'static) {
    let _ = ON_FAILURE.set(Box::new(notify));
}

/// Sets what runs whenever `get_adapter` selects a hardware DXGI adapter.
pub fn on_adapter_driver(notify: impl Fn(Option<&str>) + Send + Sync + 'static) {
    let _ = ON_ADAPTER.set(Box::new(notify));
}

pub(crate) fn note_adapter_driver(driver: Option<String>) {
    if let Some(notify) = ON_ADAPTER.get() {
        notify(driver.as_deref());
    }
}

/// Sets what runs once after the first swap-chain present succeeds.
pub fn on_first_present(notify: impl Fn() + Send + Sync + 'static) {
    let _ = ON_PRESENT.set(Box::new(notify));
}

pub(crate) fn note_first_present() {
    if !PRESENTED.load(Ordering::Relaxed)
        && !PRESENTED.swap(true, Ordering::AcqRel)
        && let Some(notify) = ON_PRESENT.get()
    {
        notify();
    }
}

/// Gives the driver up. False when software drawing has failed itself.
pub(crate) fn driver_failed(error: &anyhow::Error) -> bool {
    if SOFTWARE.swap(true, Ordering::AcqRel) {
        return false;
    }
    log::error!("The graphics driver failed, drawing in software: {error:#}");
    if let Some(notify) = ON_FAILURE.get() {
        notify();
    }
    true
}

#[derive(Default)]
pub(crate) struct Losses {
    last: Option<Instant>,
    /// The lost device has not been replaced yet.
    open: bool,
}

impl Losses {
    /// Records that the device is lost. True when it is a new loss and the one
    /// before it is recent. A driver update can leave one loss open for long.
    pub(crate) fn repeated(&mut self, now: Instant) -> bool {
        if std::mem::replace(&mut self.open, true) {
            return false;
        }
        self.last
            .replace(now)
            .is_some_and(|last| now.duration_since(last) < LOSS_WINDOW)
    }

    /// A new device took the place of the lost one.
    pub(crate) fn replaced(&mut self) {
        self.open = false;
    }
}

/// A driver failure to imitate, for a test of the real app.
#[derive(Clone, Copy)]
pub enum Drill {
    /// The driver makes a device that no window can use.
    Window = 1,
    /// The driver loses its device again and again.
    Loss = 2,
    /// Nothing makes a device, Windows' software adapter neither.
    Everything = 3,
}

pub fn simulate(drill: Drill) {
    DRILL.store(drill as u8, Ordering::Release);
}

fn failing(drill: Drill) -> Result<()> {
    if DRILL.load(Ordering::Acquire) == drill as u8 && !draws_in_software() {
        return Err(anyhow!("a driver failure a drill forced"));
    }
    Ok(())
}

pub(crate) fn check_drill() -> Result<()> {
    failing(Drill::Window)
}

pub(crate) fn check_loss_drill() -> Result<()> {
    failing(Drill::Loss)
}

pub(crate) fn check_device_drill() -> Result<()> {
    if DRILL.load(Ordering::Acquire) == Drill::Everything as u8 {
        return Err(anyhow!("a device failure a drill forced"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_second_loss_within_five_minutes_is_repeated() {
        let start = Instant::now();
        let mut losses = Losses::default();
        assert!(!losses.repeated(start));
        losses.replaced();
        assert!(!losses.repeated(start + LOSS_WINDOW));
        losses.replaced();
        assert!(losses.repeated(start + LOSS_WINDOW + Duration::from_secs(1)));
    }

    #[test]
    fn a_loss_that_takes_several_tries_is_one_loss() {
        let start = Instant::now();
        let mut losses = Losses::default();
        for second in 0..60 {
            assert!(!losses.repeated(start + Duration::from_secs(second)));
        }
        losses.replaced();
        assert!(losses.repeated(start + Duration::from_secs(61)));
    }
}
