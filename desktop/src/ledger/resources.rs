//! Process startup policy. Background work reads the same Low setting until restart.
use super::{GIB, host_memory};
use crate::shell::settings::PerformanceMode;
use std::sync::OnceLock;

static START_MODE: OnceLock<PerformanceMode> = OnceLock::new();

pub(crate) fn set_start_mode(mode: PerformanceMode) {
    let _ = START_MODE.set(mode);
}

/// The mode this run works in. A new choice in Settings counts from the next start.
pub(crate) fn start_mode() -> PerformanceMode {
    START_MODE.get().copied().unwrap_or_default()
}

pub(crate) fn memory_override() -> Option<u64> {
    std::env::var("EVB_MEMORY_MIB")
        .ok()?
        .parse::<u64>()
        .ok()
        .map(|mib| mib.saturating_mul(1 << 20))
}

#[derive(Clone, Copy)]
pub(crate) struct Resources {
    pub(crate) cpus: usize,
    pub(crate) total: Option<u64>,
    mode: PerformanceMode,
}

impl Resources {
    #[cfg(test)]
    pub(crate) fn for_test(cpus: usize, total: Option<u64>, mode: PerformanceMode) -> Self {
        Self { cpus, total, mode }
    }

    pub(crate) fn current() -> Self {
        static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
        Self {
            cpus: std::thread::available_parallelism().map_or(1, usize::from),
            total: *TOTAL.get_or_init(|| memory_override().or_else(host_memory)),
            mode: start_mode(),
        }
    }

    pub(crate) fn scheduling_memory(self) -> Option<u64> {
        if self.mode == PerformanceMode::Low {
            Some(self.total.map_or(2 * GIB, |total| total.min(2 * GIB)))
        } else {
            self.total
        }
    }

    pub(crate) fn scheduling_mb() -> Option<u64> {
        Self::current().scheduling_memory().map(|bytes| bytes >> 20)
    }

    pub(crate) fn worker(self, available: Option<u64>) -> (usize, Option<u64>) {
        if self.mode == PerformanceMode::Low {
            (1, Some(available.map_or(GIB, |free| free.min(GIB))))
        } else {
            (self.cpus, available)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn low_limits_background_work_on_a_large_host_but_auto_keeps_available_capacity() {
        let high = Resources {
            cpus: 16,
            total: Some(32 * GIB),
            mode: PerformanceMode::Auto,
        };
        assert_eq!(high.worker(Some(12 * GIB)), (16, Some(12 * GIB)));
        let low = Resources {
            mode: PerformanceMode::Low,
            ..high
        };
        assert_eq!(low.worker(Some(12 * GIB)), (1, Some(GIB)));
        assert_eq!(low.scheduling_memory(), Some(2 * GIB));
        assert_eq!(low.worker(Some(GIB / 2)), (1, Some(GIB / 2)));
    }
}
