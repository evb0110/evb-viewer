//! The process-wide reservation ledger (section 5.5). Every tile charges its
//! CPU bytes before its request leaves and its GPU bytes when it is first
//! painted, and gives both back only after the renderer has let go of it.
//! A limit here is a promise the viewport keeps, not a measured allocation;
//! the lanes report observed process-tree memory beside it.

/// The first policy, the ≤2 GiB row of section 5.5, used on every host in
/// M05 (section 17). Visible work is reserved before anything else, no
/// speculative tiles are requested, one page decode runs at a time, and old
/// tiles stay only inside what is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// Retained CPU raster bytes across all windows.
    pub cpu_bytes: u64,
    /// Bytes of the same tiles uploaded to the GPU.
    pub gpu_bytes: u64,
    /// Tile requests a view process may hold at once.
    pub in_flight: usize,
}

impl Policy {
    pub const CONSTRAINED: Self = Self {
        cpu_bytes: 48 << 20,
        gpu_bytes: 48 << 20,
        in_flight: 1,
    };
}

/// What one tile holds against the ledger.
#[derive(Debug, Default, PartialEq, Eq)]
#[must_use = "a lease must go back to the ledger"]
pub struct Lease {
    cpu: u64,
    gpu: u64,
}

impl Lease {
    pub fn cpu(&self) -> u64 {
        self.cpu
    }
}

#[derive(Debug)]
pub struct Ledger {
    pub policy: Policy,
    cpu: u64,
    gpu: u64,
    /// Highest CPU and GPU charge seen, for the lanes.
    peak: (u64, u64),
    leases: u64,
}

impl Ledger {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            cpu: 0,
            gpu: 0,
            peak: (0, 0),
            leases: 0,
        }
    }

    /// Charges `bytes` of CPU raster, or refuses when the policy has no room.
    pub fn reserve(&mut self, bytes: u64) -> Option<Lease> {
        if self.cpu + bytes > self.policy.cpu_bytes {
            return None;
        }
        self.cpu += bytes;
        self.leases += 1;
        self.peak.0 = self.peak.0.max(self.cpu);
        Some(Lease { cpu: bytes, gpu: 0 })
    }

    /// Charges the GPU copy of a tile at its first paint. A GPU budget
    /// overrun is reported, never refused: the paint already happened.
    pub fn charge_gpu(&mut self, lease: &mut Lease, bytes: u64) {
        self.gpu = self.gpu - lease.gpu + bytes;
        lease.gpu = bytes;
        self.peak.1 = self.peak.1.max(self.gpu);
    }

    pub fn release(&mut self, lease: Lease) {
        self.cpu -= lease.cpu;
        self.gpu -= lease.gpu;
        self.leases -= 1;
    }

    pub fn cpu(&self) -> u64 {
        self.cpu
    }

    pub fn gpu(&self) -> u64 {
        self.gpu
    }

    pub fn leases(&self) -> u64 {
        self.leases
    }

    pub fn peak(&self) -> (u64, u64) {
        self.peak
    }

    pub fn is_empty(&self) -> bool {
        self.cpu == 0 && self.gpu == 0 && self.leases == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_past_the_cap_and_returns_to_zero() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 100,
            gpu_bytes: 100,
            in_flight: 1,
        });
        let mut first = ledger.reserve(60).unwrap();
        assert!(ledger.reserve(41).is_none());
        let second = ledger.reserve(40).unwrap();
        ledger.charge_gpu(&mut first, 50);
        assert_eq!((ledger.cpu(), ledger.gpu(), ledger.leases()), (100, 50, 2));
        ledger.release(first);
        ledger.release(second);
        assert!(ledger.is_empty());
        assert_eq!(ledger.peak(), (100, 50));
    }
}
