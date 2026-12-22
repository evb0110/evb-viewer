//! The process-wide reservation ledger (section 5.5). Every tile charges its
//! CPU bytes before its request leaves and its GPU bytes when it is first
//! painted, and gives both back only after the renderer has let go of it.
//! A limit here is a promise the viewport keeps, not a measured allocation;
//! the lanes report observed process-tree memory beside it.
//!
//! One `Pool` per process holds the host's tier policy. Each window joins
//! it with its own `Ledger` account and may hold its share: the pool split
//! evenly between the windows, never below one visible view (`FLOOR`). A
//! window that closes takes its renderer, and every texture it uploaded,
//! with it: its account leaves the pool whole and the others' shares grow
//! (GPU retirement across windows, M15). A view that is not on screen (a
//! background tab) gives its tiles back and takes no part in the split
//! until it renders again, so a shown view can always hold one visible
//! view's worth (P0, G08).
use crate::shell::settings::PerformanceMode;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    rc::Rc,
    sync::atomic::{AtomicU8, AtomicU64, Ordering},
};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The smallest per-side share a window gets: 24 visible 512² RGBA tiles (5.5).
pub const FLOOR: u64 = 24 * MIB;
/// Combined CPU + GPU floor per shown window: 24 visible 512² RGBA tiles in
/// both CPU and GPU memory (V-R06).
pub const COMBINED_FLOOR: u64 = FLOOR * 2;
/// Minimum and maximum RAM-scaled combined CPU + GPU raster pool (V-R06,
/// matching Stable's `HOST_RASTER_POOL_{MIN,MAX}_BYTES`).
pub const POOL_MIN_BYTES: u64 = 128 * MIB;
pub const POOL_MAX_BYTES: u64 = 1536 * MIB;
const POOL_VERY_LOW_4G_BYTES: u64 = 192 * MIB;

/// Combined CPU + GPU raster pool sized from physical RAM (V-R06):
/// - `<= 2 GiB`: 96 MiB combined (48 MiB CPU + 48 MiB GPU, M05/G03 constrained)
/// - `<= 4 GiB`: 192 MiB combined (Stable `very-low-4g`)
/// - `> 4 GiB`: 6% of physical RAM, clamped to `[128 MiB, 1536 MiB]`
/// - unknown: 192 MiB combined (bounded, never unlimited)
pub fn resolve_pool_bytes(bytes: Option<u64>) -> u64 {
    match bytes {
        None => POOL_VERY_LOW_4G_BYTES,
        Some(b) if b <= 2 * GIB => Policy::CONSTRAINED.pool_bytes(),
        Some(b) if b <= 4 * GIB => POOL_VERY_LOW_4G_BYTES,
        Some(b) => {
            let scaled = ((u128::from(b) * 6) / 100) as u64;
            scaled.clamp(POOL_MIN_BYTES, POOL_MAX_BYTES)
        }
    }
}

/// The section 5.5 host rows the native viewer distinguishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// ≤2 GiB: demand first, no speculation (M05's only policy).
    Constrained,
    /// >2 through 4 GiB: measured forward read-ahead.
    Small,
    /// >4 through 8 GiB.
    Medium,
    /// Larger. Unknown memory takes `Small`: bounded, never unlimited.
    Large,
}

impl Tier {
    pub fn for_memory(bytes: Option<u64>) -> Self {
        match bytes {
            None => Self::Small,
            Some(bytes) if bytes <= 2 * GIB => Self::Constrained,
            Some(bytes) if bytes <= 4 * GIB => Self::Small,
            Some(bytes) if bytes <= 8 * GIB => Self::Medium,
            Some(_) => Self::Large,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Constrained => "le2g",
            Self::Small => "le4g",
            Self::Medium => "le8g",
            Self::Large => "large",
        }
    }

    #[cfg(test)]
    pub fn policy(self) -> Policy {
        let memory = match self {
            Self::Constrained => return Policy::CONSTRAINED,
            Self::Small => Some(4 * GIB),
            Self::Medium => Some(8 * GIB),
            Self::Large => Some(32 * GIB),
        };
        Policy::for_memory(memory)
    }
}

static MEMORY_OVERRIDE_BYTES: AtomicU64 = AtomicU64::new(0);
static PERFORMANCE_MODE: AtomicU8 = AtomicU8::new(0);

fn encode_performance_mode(mode: PerformanceMode) -> u8 {
    match mode {
        PerformanceMode::Auto => 0,
        PerformanceMode::Low => 1,
        PerformanceMode::Medium => 2,
        PerformanceMode::High => 3,
    }
}

fn decode_performance_mode(raw: u8) -> PerformanceMode {
    match raw {
        1 => PerformanceMode::Low,
        2 => PerformanceMode::Medium,
        3 => PerformanceMode::High,
        _ => PerformanceMode::Auto,
    }
}

/// Records the process-wide CLI `--memory-mib` override (0 / `None` clears it).
pub fn set_memory_override(bytes: Option<u64>) {
    MEMORY_OVERRIDE_BYTES.store(bytes.unwrap_or(0), Ordering::Relaxed);
}

/// Active CLI `--memory-mib` override, if any.
pub fn memory_override() -> Option<u64> {
    match MEMORY_OVERRIDE_BYTES.load(Ordering::Relaxed) {
        0 => None,
        bytes => Some(bytes),
    }
}

/// Records the active `Settings.performance_mode` so the tile pool, job
/// supervisor, and engine budgets share one effective resource limit (R01 A2).
pub fn set_performance_mode(mode: PerformanceMode) {
    PERFORMANCE_MODE.store(encode_performance_mode(mode), Ordering::Relaxed);
}

/// Active `Settings.performance_mode` (defaults to `Auto`).
pub fn performance_mode() -> PerformanceMode {
    decode_performance_mode(PERFORMANCE_MODE.load(Ordering::Relaxed))
}

/// Single parser for `EVB_MEMORY_MIB` across the viewer, job supervisor, and engine.
pub fn env_memory_override() -> Option<u64> {
    std::env::var("EVB_MEMORY_MIB")
        .ok()
        .and_then(|mib| mib.parse::<u64>().ok())
        .filter(|&mib| mib > 0)
        .map(|mib| mib.saturating_mul(MIB))
}

/// Parses a Linux cgroup v2 `memory.max` or v1 `memory.limit_in_bytes` value.
/// Returns `None` for `"max"`, unparseable text, zero, or kernel unlimited sentinels.
pub(crate) fn parse_cgroup_memory_limit(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("max") {
        return None;
    }
    let bytes: u64 = trimmed.parse().ok()?;
    // Reject zero and Linux cgroup v1 PAGE_COUNTER_MAX (~2^63) sentinels.
    (bytes > 0 && bytes < (1u64 << 60)).then_some(bytes)
}

/// Reads the tightest finite Linux cgroup memory limit along the process's
/// cgroup hierarchy from `/proc/self/cgroup` contents under `cgroup_root`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn cgroup_memory_limit_from(proc_cgroup: &str, cgroup_root: &Path) -> Option<u64> {
    fn consider(best: &mut Option<u64>, path: std::path::PathBuf) {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Some(limit) = parse_cgroup_memory_limit(&raw)
        {
            *best = Some(best.map_or(limit, |prev| prev.min(limit)));
        }
    }

    let mut best: Option<u64> = None;

    // cgroup v2: line `0::<relpath>` -> walk from leaf up to `cgroup_root/memory.max`.
    if let Some(rel) = proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
    {
        let mut cur = cgroup_root.to_path_buf();
        let trimmed = rel.trim().trim_start_matches('/');
        if !trimmed.is_empty() {
            cur.push(trimmed);
        }
        loop {
            consider(&mut best, cur.join("memory.max"));
            if cur == cgroup_root || !cur.pop() {
                break;
            }
        }
        if best.is_some() {
            return best;
        }
    }

    // cgroup v1 fallback: controller list containing `memory`.
    if let Some(rel) = proc_cgroup.lines().find_map(|line| {
        let mut parts = line.splitn(3, ':');
        let _id = parts.next()?;
        let controllers = parts.next()?;
        let path = parts.next()?;
        controllers
            .split(',')
            .any(|ctrl| ctrl == "memory")
            .then_some(path)
    }) {
        let base = cgroup_root.join("memory");
        let mut cur = base.clone();
        let trimmed = rel.trim().trim_start_matches('/');
        if !trimmed.is_empty() {
            cur.push(trimmed);
        }
        loop {
            consider(&mut best, cur.join("memory.limit_in_bytes"));
            if cur == base || !cur.pop() {
                break;
            }
        }
    }

    best
}

/// Resolves the effective memory budget from physical (or cgroup-capped) RAM,
/// explicit test/CLI override (`--memory-mib` / `EVB_MEMORY_MIB`), and the
/// user's `PerformanceMode`. Never raises the effective limit above real RAM.
pub fn effective_memory_for(
    physical: Option<u64>,
    override_bytes: Option<u64>,
    mode: PerformanceMode,
) -> Option<u64> {
    if let Some(bytes) = override_bytes.filter(|&b| b > 0) {
        return Some(bytes);
    }
    match mode {
        PerformanceMode::Auto | PerformanceMode::High => physical,
        PerformanceMode::Low => Some(physical.map_or(2 * GIB, |p| p.min(2 * GIB))),
        PerformanceMode::Medium => Some(physical.map_or(8 * GIB, |p| p.min(8 * GIB))),
    }
}

/// Process-wide effective memory budget shared by the tile pool, job
/// supervisor, and `evb-engine run` budgets (R01 A2).
pub fn effective_memory() -> Option<u64> {
    effective_memory_for(
        host_memory(),
        memory_override().or_else(env_memory_override),
        performance_mode(),
    )
}

/// Available memory capped by [`effective_memory`].
pub fn effective_available_memory() -> Option<u64> {
    match (effective_memory(), host_available_memory()) {
        (Some(cap), Some(avail)) => Some(avail.min(cap)),
        (Some(cap), None) => Some(cap),
        (None, avail) => avail,
    }
}

/// Physical memory of this host (capped by Linux container cgroup limits when
/// present), when the platform reports it.
pub fn host_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = text.lines().find(|line| line.starts_with("MemTotal:"))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        let physical = kib * 1024;
        let cgroup = std::fs::read_to_string("/proc/self/cgroup")
            .ok()
            .and_then(|cg| cgroup_memory_limit_from(&cg, Path::new("/sys/fs/cgroup")));
        Some(cgroup.map_or(physical, |limit| physical.min(limit)))
    }
    #[cfg(target_os = "macos")]
    {
        let mut bytes: u64 = 0;
        let mut size = std::mem::size_of::<u64>();
        // SAFETY: a valid NUL-terminated name and an out-buffer of `size` bytes.
        let status = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut bytes).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0 && bytes > 0).then_some(bytes)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: the structure is zeroed with its length set, as the API requires.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.ullTotalPhys)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// Available physical memory of this host, when the platform reports it (PR-P08).
pub fn host_available_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = text
            .lines()
            .find(|line| line.starts_with("MemAvailable:"))
            .or_else(|| text.lines().find(|line| line.starts_with("MemFree:")))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        (kib > 0).then_some(kib * 1024)
    }
    #[cfg(target_os = "macos")]
    {
        fn sysctl_u64(name: &std::ffi::CStr) -> Option<u64> {
            let mut val: u64 = 0;
            let mut size = std::mem::size_of::<u64>();
            // SAFETY: a valid NUL-terminated sysctl name and an out-buffer of `size` bytes.
            let status = unsafe {
                libc::sysctlbyname(
                    name.as_ptr(),
                    (&raw mut val).cast(),
                    &raw mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            (status == 0).then_some(val)
        }
        fn sysctl_u32(name: &std::ffi::CStr) -> u64 {
            let mut val: u32 = 0;
            let mut size = std::mem::size_of::<u32>();
            // SAFETY: a valid NUL-terminated sysctl name and an out-buffer of `size` bytes.
            let status = unsafe {
                libc::sysctlbyname(
                    name.as_ptr(),
                    (&raw mut val).cast(),
                    &raw mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if status == 0 { u64::from(val) } else { 0 }
        }
        let page_size = sysctl_u64(c"hw.pagesize").filter(|&p| p > 0)?;
        let pages = sysctl_u32(c"vm.page_free_count")
            + sysctl_u32(c"vm.page_speculative_count")
            + sysctl_u32(c"vm.page_purgeable_count");
        (pages > 0).then(|| pages.saturating_mul(page_size))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: the structure is zeroed with its length set, as the API requires.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (unsafe { GlobalMemoryStatusEx(&mut status) } != 0 && status.ullAvailPhys > 0)
            .then_some(status.ullAvailPhys)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// What the pool admits across all windows of the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// Retained CPU raster bytes across all windows.
    pub cpu_bytes: u64,
    /// Bytes of the same tiles uploaded to the GPU.
    pub gpu_bytes: u64,
    /// Tile requests a view process may hold at once.
    pub in_flight: usize,
    /// Tiles just past the viewport may be requested after the visible ones.
    pub read_ahead: bool,
    /// Leading-edge pages to read ahead in the scroll direction (0/1/2/4 by tier, V-R04).
    pub read_ahead_pages: usize,
    /// Concurrent thumbnail renders for the sidebar rail (1/2/4 by tier, SB-T4).
    pub thumbnail_in_flight: usize,
    /// Virtualization overscan for thumbnail rows in logical pixels (320 low / 700 normal, SB-T5).
    pub thumbnail_virtual_overscan_px: u32,
    /// Render demand overscan for thumbnail rows in logical pixels (120 low / 420 normal, SB-T5).
    pub thumbnail_render_overscan_px: u32,
}

impl Policy {
    pub const CONSTRAINED: Self = Self {
        cpu_bytes: 48 << 20,
        gpu_bytes: 48 << 20,
        in_flight: 1,
        read_ahead: false,
        read_ahead_pages: 0,
        thumbnail_in_flight: 1,
        thumbnail_virtual_overscan_px: 320,
        thumbnail_render_overscan_px: 120,
    };

    /// Combined CPU + GPU budget across all windows (V-R06).
    pub const fn pool_bytes(&self) -> u64 {
        self.cpu_bytes.saturating_add(self.gpu_bytes)
    }

    /// Policy sized from host physical RAM (V-R06) and tier scheduling rules.
    pub fn for_memory(bytes: Option<u64>) -> Self {
        let tier = Tier::for_memory(bytes);
        if tier == Tier::Constrained {
            return Self::CONSTRAINED;
        }
        let pool = resolve_pool_bytes(bytes);
        let half = pool / 2;
        let read_ahead_pages = match tier {
            Tier::Constrained => 0,
            Tier::Small => 1,
            Tier::Medium => 2,
            Tier::Large => 4,
        };
        let (thumbnail_in_flight, thumbnail_virtual_overscan_px, thumbnail_render_overscan_px) =
            match tier {
                Tier::Constrained | Tier::Small => (1, 320, 120),
                Tier::Medium => (2, 700, 420),
                Tier::Large => (4, 700, 420),
            };
        // Two pipelined tile requests on non-constrained tiers (B1 BGK sweep).
        Self {
            cpu_bytes: half,
            gpu_bytes: pool - half,
            in_flight: 2,
            read_ahead: read_ahead_pages > 0,
            read_ahead_pages,
            thumbnail_in_flight,
            thumbnail_virtual_overscan_px,
            thumbnail_render_overscan_px,
        }
    }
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

    pub fn gpu(&self) -> u64 {
        self.gpu
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Account {
    cpu: u64,
    gpu: u64,
    leases: u64,
    /// Highest CPU and GPU charge seen, for the lanes.
    peak: (u64, u64),
    /// Not on screen: no share of its own while hidden.
    hidden: bool,
}

#[derive(Debug)]
struct State {
    policy: Policy,
    tier: Option<Tier>,
    accounts: BTreeMap<u64, Account>,
    next: u64,
    /// Highest whole-pool charge, CPU and GPU.
    peak: (u64, u64),
}

impl State {
    /// The views that split the pool: those on screen.
    fn shown(&self) -> usize {
        self.accounts
            .values()
            .filter(|account| !account.hidden)
            .count()
            .max(1)
    }

    fn share(&self) -> u64 {
        let windows = self.shown() as u64;
        let pool = self.policy.pool_bytes();
        (pool / windows).max(COMBINED_FLOOR.min(pool)).min(pool)
    }

    fn totals(&self) -> (u64, u64) {
        self.accounts.values().fold((0, 0), |(cpu, gpu), account| {
            (cpu + account.cpu, gpu + account.gpu)
        })
    }

    fn total_used(&self) -> u64 {
        let (cpu, gpu) = self.totals();
        cpu.saturating_add(gpu)
    }
}

/// The process's one pool. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Pool(Rc<RefCell<State>>);

impl Pool {
    pub fn new(policy: Policy) -> Self {
        Self(Rc::new(RefCell::new(State {
            policy,
            tier: None,
            accounts: BTreeMap::new(),
            next: 0,
            peak: (0, 0),
        })))
    }

    #[cfg(test)]
    pub fn for_tier(tier: Tier) -> Self {
        let pool = Self::new(tier.policy());
        pool.0.borrow_mut().tier = Some(tier);
        pool
    }

    /// Pool sized directly from host physical RAM (V-R06).
    pub fn for_memory(bytes: Option<u64>) -> Self {
        let tier = Tier::for_memory(bytes);
        let pool = Self::new(Policy::for_memory(bytes));
        pool.0.borrow_mut().tier = Some(tier);
        pool
    }

    /// A window's account. It leaves the pool when dropped.
    pub fn join(&self) -> Ledger {
        let mut state = self.0.borrow_mut();
        state.next += 1;
        let id = state.next;
        state.accounts.insert(id, Account::default());
        Ledger {
            pool: self.clone(),
            id,
        }
    }

    pub fn windows(&self) -> usize {
        self.0.borrow().accounts.len()
    }

    pub fn policy(&self) -> Policy {
        self.0.borrow().policy
    }

    pub fn tier(&self) -> Option<Tier> {
        self.0.borrow().tier
    }

    /// Bytes charged across every window, CPU and GPU.
    pub fn totals(&self) -> (u64, u64) {
        self.0.borrow().totals()
    }

    /// Combined CPU + GPU bytes charged across every window.
    pub fn total_used(&self) -> u64 {
        self.0.borrow().total_used()
    }

    pub fn peak(&self) -> (u64, u64) {
        self.0.borrow().peak
    }
}

/// One window's account in the pool.
#[derive(Debug)]
pub struct Ledger {
    pool: Pool,
    id: u64,
}

impl Ledger {
    /// A pool of its own, for tests.
    #[cfg(test)]
    pub fn new(policy: Policy) -> Self {
        Pool::new(policy).join()
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    fn with<T>(&self, read: impl FnOnce(&State, &Account) -> T) -> T {
        let state = self.pool.0.borrow();
        read(&state, &state.accounts[&self.id])
    }

    fn update<T>(&self, change: impl FnOnce(&mut Account) -> T) -> T {
        let mut state = self.pool.0.borrow_mut();
        let result = change(state.accounts.get_mut(&self.id).expect("joined"));
        let totals = state.totals();
        state.peak = (state.peak.0.max(totals.0), state.peak.1.max(totals.1));
        result
    }

    pub fn policy(&self) -> Policy {
        self.pool.policy()
    }

    /// The combined CPU + GPU bytes this window may hold now.
    pub fn share(&self) -> u64 {
        self.pool.0.borrow().share()
    }

    /// Combined CPU + GPU bytes held by this window (visible rasters, retained
    /// stand-ins, and uploaded GPU copies budgeted together; V-R06).
    pub fn used(&self) -> u64 {
        self.with(|_, account| account.cpu.saturating_add(account.gpu))
    }

    /// Whether this view is off screen; a hidden view holds no share.
    pub fn set_hidden(&mut self, hidden: bool) -> bool {
        let mut state = self.pool.0.borrow_mut();
        let account = state.accounts.get_mut(&self.id).expect("joined");
        std::mem::replace(&mut account.hidden, hidden) != hidden
    }

    /// This window holds more combined CPU + GPU bytes than its share.
    pub fn over_share(&self) -> bool {
        self.used() > self.share()
    }

    /// Provisional reservation (used for speculative read-ahead): charges
    /// `bytes` of CPU raster, or refuses when this window's combined CPU + GPU
    /// share or the whole pool has no room.
    pub fn reserve(&mut self, bytes: u64) -> Option<Lease> {
        let share = self.share();
        let total_used = self.pool.total_used();
        let cap = self
            .policy()
            .pool_bytes()
            .max(share.saturating_mul(self.pool.0.borrow().shown() as u64));
        if self.used().saturating_add(bytes) > share || total_used.saturating_add(bytes) > cap {
            return None;
        }
        Some(self.reserve_required(bytes))
    }

    /// Required reservation for visible viewport rasters (V-R06): always
    /// admitted even when the visible set exceeds the share (for example a 4K
    /// full-screen window or split panes), while keeping full CPU + GPU
    /// accounting so off-screen retained tiles shed cleanly afterward.
    pub fn reserve_required(&mut self, bytes: u64) -> Lease {
        self.update(|account| {
            account.cpu += bytes;
            account.leases += 1;
            account.peak.0 = account.peak.0.max(account.cpu);
        });
        Lease { cpu: bytes, gpu: 0 }
    }

    /// Charges the GPU copy of a tile at its first paint. A GPU budget
    /// overrun is reported, never refused: the paint already happened.
    pub fn charge_gpu(&mut self, lease: &mut Lease, bytes: u64) {
        let previous = lease.gpu;
        lease.gpu = bytes;
        self.update(|account| {
            account.gpu = account.gpu - previous + bytes;
            account.peak.1 = account.peak.1.max(account.gpu);
        });
    }

    pub fn release(&mut self, lease: Lease) {
        self.update(|account| {
            account.cpu -= lease.cpu;
            account.gpu -= lease.gpu;
            account.leases -= 1;
        });
    }

    pub fn cpu(&self) -> u64 {
        self.with(|_, account| account.cpu)
    }

    pub fn gpu(&self) -> u64 {
        self.with(|_, account| account.gpu)
    }

    pub fn leases(&self) -> u64 {
        self.with(|_, account| account.leases)
    }

    pub fn peak(&self) -> (u64, u64) {
        self.with(|_, account| account.peak)
    }

    pub fn is_empty(&self) -> bool {
        self.with(|_, account| account.cpu == 0 && account.gpu == 0 && account.leases == 0)
    }
}

impl Drop for Ledger {
    /// The window's renderer is gone: every texture and raster it held goes
    /// back with its account, whatever leases its tiles still carried.
    fn drop(&mut self) {
        self.pool.0.borrow_mut().accounts.remove(&self.id);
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
            read_ahead: false,
            read_ahead_pages: 0,
            ..Policy::CONSTRAINED
        });
        // Combined CPU + GPU pool is 200 bytes.
        let mut first = ledger.reserve(60).unwrap();
        ledger.charge_gpu(&mut first, 60);
        // Used is now 120 (60 CPU + 60 GPU); 81 more exceeds the 200 combined cap.
        assert!(ledger.reserve(81).is_none());
        let second = ledger.reserve(80).unwrap();
        assert_eq!(
            (ledger.cpu(), ledger.gpu(), ledger.used(), ledger.leases()),
            (140, 60, 200, 2)
        );
        // Required visible admission still succeeds over the combined cap (V-R06).
        let required = ledger.reserve_required(50);
        assert!(ledger.over_share());
        assert_eq!(ledger.used(), 250);
        ledger.release(required);
        ledger.release(first);
        ledger.release(second);
        assert!(ledger.is_empty());
        assert_eq!(ledger.peak(), (190, 60));
    }

    #[test]
    fn pool_scales_from_physical_ram_and_stays_bounded() {
        assert_eq!(resolve_pool_bytes(Some(2 * GIB)), 96 * MIB);
        assert_eq!(resolve_pool_bytes(Some(4 * GIB)), 192 * MIB);
        // SB-T4 / SB-T5: thumbnail concurrency (1/2/4) and overscan (320/120 low, 700/420 normal).
        let low = Policy::for_memory(Some(4 * GIB));
        assert_eq!(
            (
                low.thumbnail_in_flight,
                low.thumbnail_virtual_overscan_px,
                low.thumbnail_render_overscan_px
            ),
            (1, 320, 120)
        );
        let med = Policy::for_memory(Some(8 * GIB));
        assert_eq!(
            (
                med.thumbnail_in_flight,
                med.thumbnail_virtual_overscan_px,
                med.thumbnail_render_overscan_px
            ),
            (2, 700, 420)
        );
        let high = Policy::for_memory(Some(32 * GIB));
        assert_eq!(
            (
                high.thumbnail_in_flight,
                high.thumbnail_virtual_overscan_px,
                high.thumbnail_render_overscan_px
            ),
            (4, 700, 420)
        );
        assert_eq!(resolve_pool_bytes(None), 192 * MIB);
        let pool_8g = resolve_pool_bytes(Some(8 * GIB));
        assert!(
            pool_8g > 450 * MIB && pool_8g < 520 * MIB,
            "8 GiB host gets ~6% RAM ({pool_8g})"
        );
        let pool_16g = resolve_pool_bytes(Some(16 * GIB));
        assert!(
            pool_16g > 900 * MIB && pool_16g < 1050 * MIB,
            "16 GiB host gets ~6% RAM ({pool_16g})"
        );
        assert_eq!(resolve_pool_bytes(Some(32 * GIB)), POOL_MAX_BYTES);
        assert_eq!(resolve_pool_bytes(Some(64 * GIB)), POOL_MAX_BYTES);
        let pool = Pool::for_memory(Some(16 * GIB));
        assert_eq!(pool.tier(), Some(Tier::Large));
        assert_eq!(pool.policy().pool_bytes(), pool_16g);
    }

    #[test]
    fn tiers_follow_section_5_5_and_unknown_memory_is_bounded() {
        assert_eq!(Tier::for_memory(Some(2 * GIB)), Tier::Constrained);
        assert_eq!(Tier::for_memory(Some(2 * GIB + 1)), Tier::Small);
        assert_eq!(Tier::for_memory(Some(8 * GIB)), Tier::Medium);
        assert_eq!(Tier::for_memory(Some(64 * GIB)), Tier::Large);
        assert_eq!(Tier::for_memory(None), Tier::Small);
        assert_eq!(Tier::Constrained.policy(), Policy::CONSTRAINED);
        assert_eq!(Tier::Constrained.policy().in_flight, 1);
        assert_eq!(Tier::Small.policy().in_flight, 2);
        assert_eq!(Tier::Medium.policy().in_flight, 2);
        assert_eq!(Tier::Large.policy().in_flight, 2);
        assert!(!Tier::Constrained.policy().read_ahead);
        assert_eq!(Tier::Constrained.policy().read_ahead_pages, 0);
        assert!(Tier::Small.policy().read_ahead);
        assert_eq!(Tier::Small.policy().read_ahead_pages, 1);
        assert_eq!(Tier::Medium.policy().read_ahead_pages, 2);
        assert_eq!(Tier::Large.policy().read_ahead_pages, 4);
        assert!(host_memory().is_some_and(|bytes| bytes > 0));
    }

    /// Section 5.5 at M15 + V-R06 combined CPU+GPU budgeting: shares split the
    /// combined pool evenly, never below one visible view (`COMBINED_FLOOR`);
    /// closing a window returns everything it held, textures included.
    #[test]
    fn two_three_and_four_window_budgets_and_retirement_on_close() {
        let pool = Pool::for_tier(Tier::Constrained);
        let mut first = pool.join();
        assert_eq!(first.share(), 96 * MIB);
        let mut held = first.reserve(40 * MIB).unwrap();
        first.charge_gpu(&mut held, 40 * MIB);
        assert_eq!(first.used(), 80 * MIB);
        let mut second = pool.join();
        assert_eq!(
            (first.share(), second.share()),
            (COMBINED_FLOOR, COMBINED_FLOOR)
        );
        assert!(
            first.over_share(),
            "the first window must shed retained tiles"
        );
        // The combined pool is at 80 MiB of 96 MiB: 20 MiB provisional is refused.
        assert!(second.reserve(20 * MIB).is_none());
        first.release(held);
        let mut a = first.reserve(24 * MIB).unwrap();
        first.charge_gpu(&mut a, 24 * MIB);
        let mut b = second.reserve(24 * MIB).unwrap();
        second.charge_gpu(&mut b, 24 * MIB);
        assert!(first.reserve(1).is_none() && second.reserve(1).is_none());
        assert_eq!(pool.total_used(), 96 * MIB, "two windows: 96 MiB combined");
        let mut third = pool.join();
        assert_eq!(
            third.share(),
            COMBINED_FLOOR,
            "a third window keeps one visible view"
        );
        let mut c = third.reserve(24 * MIB).unwrap();
        third.charge_gpu(&mut c, 24 * MIB);
        assert_eq!(pool.total_used(), 144 * MIB, "three windows: three floors");
        // Close the third window without releasing: its account goes whole.
        drop(third);
        assert_eq!(pool.windows(), 2);
        assert_eq!(pool.totals(), (48 * MIB, 48 * MIB));
        assert_eq!(pool.peak(), (72 * MIB, 72 * MIB));
        let _ = c;
        first.release(a);
        second.release(b);
        drop(second);
        assert_eq!(
            first.share(),
            96 * MIB,
            "the last window gets the pool back"
        );
        assert!(first.is_empty());

        let pool = Pool::for_tier(Tier::Small);
        let windows: Vec<Ledger> = (0..5).map(|_| pool.join()).collect();
        assert_eq!(
            windows[0].share(),
            COMBINED_FLOOR,
            "192 MiB over five is below the combined floor"
        );
        drop(windows);
        let two: Vec<Ledger> = (0..2).map(|_| pool.join()).collect();
        assert_eq!(two[1].share(), 96 * MIB);
    }

    /// P0: a background tab takes no share, so the shown view can hold a
    /// whole visible view; shown again, the split is even once more.
    #[test]
    fn a_hidden_view_takes_no_share_of_the_split() {
        let pool = Pool::for_tier(Tier::Constrained);
        let mut shown = pool.join();
        let mut hidden = pool.join();
        assert_eq!(shown.share(), COMBINED_FLOOR);
        assert!(hidden.set_hidden(true));
        assert!(!hidden.set_hidden(true), "unchanged");
        assert_eq!(shown.share(), pool.policy().pool_bytes());
        let mut lease = shown.reserve(32 * MIB).expect("a whole visible view fits");
        shown.charge_gpu(&mut lease, 32 * MIB);
        assert!(hidden.set_hidden(false));
        assert!(shown.over_share(), "the shown view sheds to the even split");
        shown.release(lease);
    }

    #[test]
    fn effective_memory_caps_low_and_medium_without_exceeding_physical_ram() {
        // Explicit override wins regardless of mode.
        assert_eq!(
            effective_memory_for(Some(16 * GIB), Some(GIB), PerformanceMode::High),
            Some(GIB)
        );
        // Auto and High preserve physical RAM and never invent more than the host has.
        assert_eq!(
            effective_memory_for(Some(4 * GIB), None, PerformanceMode::Auto),
            Some(4 * GIB)
        );
        assert_eq!(
            effective_memory_for(Some(4 * GIB), None, PerformanceMode::High),
            Some(4 * GIB)
        );
        // Low caps to 2 GiB on large hosts and stays at 1 GiB on a 1 GiB host.
        assert_eq!(
            effective_memory_for(Some(16 * GIB), None, PerformanceMode::Low),
            Some(2 * GIB)
        );
        assert_eq!(
            effective_memory_for(Some(GIB), None, PerformanceMode::Low),
            Some(GIB)
        );
        // Medium caps to 8 GiB on large hosts and stays at 4 GiB on a 4 GiB host.
        assert_eq!(
            effective_memory_for(Some(32 * GIB), None, PerformanceMode::Medium),
            Some(8 * GIB)
        );
        assert_eq!(
            effective_memory_for(Some(4 * GIB), None, PerformanceMode::Medium),
            Some(4 * GIB)
        );
    }

    #[test]
    fn cgroup_memory_limit_parses_v2_hierarchy_and_ignores_sentinels() {
        assert_eq!(parse_cgroup_memory_limit("max\n"), None);
        assert_eq!(parse_cgroup_memory_limit("0\n"), None);
        assert_eq!(parse_cgroup_memory_limit("9223372036854771712\n"), None);
        assert_eq!(
            parse_cgroup_memory_limit("1073741824\n"),
            Some(1024 * 1024 * 1024)
        );

        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("user.slice");
        let leaf = parent.join("evb.scope");
        std::fs::create_dir_all(&leaf).unwrap();
        std::fs::write(dir.path().join("memory.max"), "max\n").unwrap();
        std::fs::write(parent.join("memory.max"), format!("{}\n", 2 * GIB)).unwrap();
        std::fs::write(leaf.join("memory.max"), format!("{}\n", GIB)).unwrap();
        assert_eq!(
            cgroup_memory_limit_from("0::/user.slice/evb.scope\n", dir.path()),
            Some(GIB)
        );

        // If leaf is "max", parent's tighter limit still applies.
        std::fs::write(leaf.join("memory.max"), "max\n").unwrap();
        assert_eq!(
            cgroup_memory_limit_from("0::/user.slice/evb.scope\n", dir.path()),
            Some(2 * GIB)
        );
    }
}
