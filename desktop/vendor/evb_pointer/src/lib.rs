//! The active GPUI pointer event. Native backends call `dispatch` around
//! their synchronous input callback. GPUI's ordinary mouse events and
//! keyboard modifiers keep their original meaning. `picker` carries the file
//! types of an Open dialog the same way, `clipboard` what a paste wants, and
//! `frames` what a scroll did to each frame.
use std::cell::{Cell, RefCell};
use std::time::Duration;

pub mod clipboard;
pub mod frames;
pub mod picker;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Source {
    #[default]
    Mouse,
    Pen,
    Eraser,
    Touch,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointerSample {
    pub source: Source,
    /// Normalized contact pressure and tilt in degrees when reported.
    pub pressure: Option<f32>,
    pub tilt: Option<[f32; 2]>,
    /// Logical window coordinates for this pointer only, oldest first.
    pub coalesced: Vec<[f32; 2]>,
}

thread_local! {
    static CURRENT: RefCell<PointerSample> = RefCell::new(PointerSample::default());
    /// Set by a press, a key or a command: the rest of the scroll under way moves nothing more.
    pub static SCROLL_ENDED: Cell<bool> = const { Cell::new(false) };
    /// How long the scroll event being delivered waited for the program, where the system tells.
    pub static SCROLL_WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    /// The wheel notches in the scroll event being delivered, where each moves a whole screen and
    /// so arrives in pixels, as a touchpad's packets do.
    pub static SCREEN_NOTCHES: Cell<Option<f32>> = const { Cell::new(None) };
}

/// Outside a native callback there is no tablet data.
pub fn current() -> PointerSample {
    CURRENT.with_borrow(Clone::clone)
}

impl PointerSample {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            ..Self::default()
        }
    }

    /// Some platforms include the terminal position in their history.
    /// Others send it separately with the mouse event.
    pub fn positions(&self, end: [f32; 2]) -> impl Iterator<Item = [f32; 2]> {
        self.coalesced
            .iter()
            .copied()
            .chain((self.coalesced.last() != Some(&end)).then_some(end))
    }

    pub fn dispatch<T>(self, callback: impl FnOnce() -> T) -> T {
        // Release the borrow before entering GPUI. A nested event may be
        // dispatched on this thread while a handler is still running.
        struct Restore(PointerSample);

        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT.set(std::mem::take(&mut self.0));
            }
        }
        let _restore = Restore(CURRENT.replace(self));
        callback()
    }
}

#[cfg(test)]
mod tests;
