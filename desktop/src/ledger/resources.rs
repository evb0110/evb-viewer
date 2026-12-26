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

    /// Effective scheduling memory bounded by what is currently free on the host,
    /// while respecting `PerformanceMode::Low` and explicit `EVB_MEMORY_MIB` overrides.
    pub(crate) fn live_scheduling_memory(self, available: Option<u64>) -> Option<u64> {
        if memory_override().is_some() {
            return self.scheduling_memory();
        }
        let base = self.scheduling_memory();
        match (base, available) {
            (Some(b), Some(a)) => Some(b.min(a)),
            (Some(b), None) => Some(b),
            (None, Some(a)) => Some(if self.mode == PerformanceMode::Low {
                a.min(2 * GIB)
            } else {
                a
            }),
            (None, None) => None,
        }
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

    #[test]
    fn live_scheduling_memory_follows_available_ram() {
        let host = Resources {
            cpus: 8,
            total: Some(16 * GIB),
            mode: PerformanceMode::Auto,
        };
        assert_eq!(
            host.live_scheduling_memory(Some(1536 << 20)),
            Some(1536 << 20)
        );
        assert_eq!(host.live_scheduling_memory(Some(12 * GIB)), Some(12 * GIB));
        assert_eq!(host.live_scheduling_memory(None), Some(16 * GIB));

        let low = Resources {
            mode: PerformanceMode::Low,
            ..host
        };
        assert_eq!(low.live_scheduling_memory(Some(12 * GIB)), Some(2 * GIB));
        assert_eq!(low.live_scheduling_memory(Some(GIB)), Some(GIB));
    }
}
