//! Physical slots of a sheet in the selected document. Both the desktop and writer use this mapping.
use super::PrintViewMode;

pub(crate) struct Groups {
    pub(crate) len: usize,
    count: usize,
    mode: PrintViewMode,
    rtl: bool,
}

impl Groups {
    pub(crate) fn new(count: usize, mode: PrintViewMode, rtl: bool) -> Self {
        let len = match mode {
            PrintViewMode::Single => count,
            PrintViewMode::Facing => count.div_ceil(2),
            PrintViewMode::FacingFirstSingle => usize::from(count > 0) + count / 2,
        };
        Self {
            len,
            count,
            mode,
            rtl,
        }
    }

    pub(crate) fn at(&self, index: usize) -> Option<[Option<usize>; 2]> {
        if index >= self.len {
            return None;
        }
        let mut slots = match self.mode {
            PrintViewMode::Single => [Some(index), None],
            PrintViewMode::FacingFirstSingle if index == 0 => [None, Some(0)],
            mode => {
                let first = index * 2 - usize::from(mode == PrintViewMode::FacingFirstSingle);
                [Some(first), (first + 1 < self.count).then_some(first + 1)]
            }
        };
        if self.rtl {
            slots.swap(0, 1);
        }
        Some(slots)
    }
}
