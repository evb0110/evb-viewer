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
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use crate::shell::settings::PerformanceMode;

#[cfg(target_os = "linux")]
mod linux_memory;
pub(crate) mod resources;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The smallest per-side share a window gets: 24 visible 512² RGBA tiles with a repeated-edge texel border (5.5).
pub const FLOOR: u64 = 24 * 514 * 514 * 4;
/// Combined CPU + GPU floor per shown window: 24 visible 512² RGBA tiles in
/// both CPU and GPU memory (V-R06).
pub const COMBINED_FLOOR: u64 = FLOOR * 2;
/// Minimum and maximum RAM-scaled combined CPU + GPU raster pool (V-R06,
/// matching Stable's `HOST_RASTER_POOL_{MIN,MAX}_BYTES`).
pub const POOL_MIN_BYTES: u64 = 128 * MIB;
pub const POOL_MAX_BYTES: u64 = 1536 * MIB;
const POOL_VERY_LOW_4G_BYTES: u64 = 192 * MIB;
/// Free-RAM hysteresis above the 512 MiB severe-pressure ceiling required
/// before speculative read-ahead may begin its recovery window.
const SPECULATIVE_RECOVERY_HYSTERESIS: u64 = 128 * MIB;
/// Sustained healthy free-RAM window required after low-memory pressure before
/// speculative read-ahead admission resumes.
pub const SPECULATIVE_RECOVERY_WINDOW: Duration = Duration::from_secs(30);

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

/// Physical memory of this host, when the platform reports it.
pub fn host_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = text.lines().find(|line| line.starts_with("MemTotal:"))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        linux_memory::Limits::read(Some(kib * 1024), false)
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

#[cfg(any(target_os = "linux", test))]
fn parse_linux_meminfo_available_bytes(meminfo: &str) -> Option<u64> {
    let line = meminfo
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))
        .or_else(|| meminfo.lines().find(|line| line.starts_with("MemFree:")))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib.saturating_mul(1024))
}

#[cfg(any(target_os = "macos", test))]
fn macos_available_memory_bytes(
    page_size: Option<u64>,
    free_pages: Option<u64>,
    external_pages: Option<u64>,
    purgeable_pages: Option<u64>,
) -> Option<u64> {
    let page_size = page_size.filter(|&p| p > 0)?;
    let pages = free_pages?
        .saturating_add(external_pages.unwrap_or(0))
        .saturating_add(purgeable_pages.unwrap_or(0));
    Some(pages.saturating_mul(page_size))
}

#[cfg(any(windows, test))]
fn windows_available_memory_bytes(ok: bool, avail_phys: u64) -> Option<u64> {
    ok.then_some(avail_phys)
}

const UNKNOWN_AVAILABLE_MEMORY: u64 = u64::MAX;

static LAST_AVAILABLE_MEMORY_BYTES: AtomicU64 = AtomicU64::new(UNKNOWN_AVAILABLE_MEMORY);

fn record_available_memory(sample: Option<u64>, slot: &AtomicU64) -> Option<u64> {
    if let Some(avail) = sample {
        slot.store(avail.min(UNKNOWN_AVAILABLE_MEMORY - 1), Ordering::Relaxed);
    }
    sample
}

fn read_remembered_available_memory(slot: &AtomicU64) -> Option<u64> {
    let value = slot.load(Ordering::Relaxed);
    (value != UNKNOWN_AVAILABLE_MEMORY).then_some(value)
}

/// Last successful `host_available_memory()` reading observed in this process.
pub fn last_known_available_memory() -> Option<u64> {
    read_remembered_available_memory(&LAST_AVAILABLE_MEMORY_BYTES)
}

/// Available physical memory of this host, falling back to the last valid
/// reading if the current OS query fails (`None`). A successful OS reading of
/// `0` bytes free is returned as `Some(0)` and remembered.
pub fn host_available_memory_or_last() -> Option<u64> {
    host_available_memory().or_else(last_known_available_memory)
}

/// Available physical memory of this host, when the platform reports it (PR-P08).
///
/// A successful OS reading of 0 bytes free returns `Some(0)` and updates the
/// single process-wide remembered sample; `None` is reserved for a genuinely
/// failed or unsupported OS query and leaves the remembered sample intact.
pub fn host_available_memory() -> Option<u64> {
    let sample = query_host_available_memory();
    record_available_memory(sample, &LAST_AVAILABLE_MEMORY_BYTES)
}

fn query_host_available_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let host = parse_linux_meminfo_available_bytes(&text)?;
        linux_memory::Limits::read(Some(host), true)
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
        fn sysctl_u32(name: &std::ffi::CStr) -> Option<u64> {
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
            (status == 0).then_some(u64::from(val))
        }
        // macOS keeps free pages few and fills the rest with cached files it drops
        // on demand, so counting only free pages leaves big jobs one worker. This
        // is what `MemAvailable` counts on Linux.
        macos_available_memory_bytes(
            sysctl_u64(c"hw.pagesize"),
            sysctl_u32(c"vm.page_free_count"),
            sysctl_u32(c"vm.page_pageable_external_count"),
            sysctl_u32(c"vm.page_purgeable_count"),
        )
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: the structure is zeroed with its length set, as the API requires.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        windows_available_memory_bytes(
            unsafe { GlobalMemoryStatusEx(&mut status) } != 0,
            status.ullAvailPhys,
        )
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

    /// Continuous pages need enough lead to decode the next page while the
    /// last rows of this one are crossing the screen.
    pub fn read_ahead_views(&self) -> usize {
        self.read_ahead_pages.min(2)
    }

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
    mode: PerformanceMode,
    total_memory: Option<u64>,
    override_memory: Option<u64>,
    dynamic: bool,
    accounts: BTreeMap<u64, Account>,
    next: u64,
    /// Highest whole-pool charge, CPU and GPU.
    peak: (u64, u64),
    /// Suppresses speculative read-ahead after low-memory pressure until
    /// available RAM recovers past hysteresis for `SPECULATIVE_RECOVERY_WINDOW`.
    speculative_suppressed: bool,
    recovered_since: Option<Instant>,
    /// Last successful live available-memory reading observed by this pool,
    /// reused if a subsequent OS query returns `None` so failed queries never
    /// expand the tile allowance back to total RAM.
    last_available_memory: Option<u64>,
}

fn policy_and_tier_for(
    mode: PerformanceMode,
    total_memory: Option<u64>,
    available_memory: Option<u64>,
    override_memory: Option<u64>,
) -> (Policy, Tier) {
    if let Some(overridden) = override_memory {
        return (
            Policy::for_memory(Some(overridden)),
            Tier::for_memory(Some(overridden)),
        );
    }
    let base = match mode {
        PerformanceMode::Auto => total_memory,
        PerformanceMode::Low => Some(total_memory.map_or(2 * GIB, |m| m.min(2 * GIB))),
        PerformanceMode::Medium => Some(match total_memory {
            Some(m) if m <= 4 * GIB => (8 * GIB).min(m),
            _ => 8 * GIB,
        }),
        PerformanceMode::High => Some(match total_memory {
            Some(m) if m <= 4 * GIB => (32 * GIB).min(m),
            _ => 32 * GIB,
        }),
    };
    let mut tier = Tier::for_memory(base);
    let mut policy = Policy::for_memory(base);
    // Keep normal page-turning, zoom, and read-ahead performance untouched
    // unless live available RAM is genuinely tight.
    if let Some(avail) = available_memory {
        if avail <= 512 * MIB {
            // Severe low-memory pressure: constrain to prevent OOM while still
            // holding at least one visible view (`COMBINED_FLOOR`).
            tier = Tier::Constrained;
            policy = Policy::CONSTRAINED;
            let pool = (avail / 8).clamp(COMBINED_FLOOR, Policy::CONSTRAINED.pool_bytes());
            let half = pool / 2;
            policy.cpu_bytes = half;
            policy.gpu_bytes = pool - half;
        } else if avail < policy.pool_bytes().saturating_mul(4) {
            // Moderate memory pressure: cap retained tile pool to 25% of free
            // RAM without dropping tier, in-flight pipelining, or read-ahead.
            let pool = (avail / 4).clamp(COMBINED_FLOOR, policy.pool_bytes());
            let half = pool / 2;
            policy.cpu_bytes = half;
            policy.gpu_bytes = pool - half;
        }
    }
    (policy, tier)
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
    #[cfg(test)]
    pub fn new(policy: Policy) -> Self {
        Self(Rc::new(RefCell::new(State {
            policy,
            tier: None,
            mode: PerformanceMode::Auto,
            total_memory: None,
            override_memory: None,
            dynamic: false,
            accounts: BTreeMap::new(),
            next: 0,
            peak: (0, 0),
            speculative_suppressed: false,
            recovered_since: None,
            last_available_memory: None,
        })))
    }

    #[cfg(test)]
    pub fn for_tier(tier: Tier) -> Self {
        let pool = Self::new(tier.policy());
        pool.0.borrow_mut().tier = Some(tier);
        pool
    }

    /// Pool sized directly from host physical RAM (V-R06).
    #[cfg(test)]
    pub fn for_memory(bytes: Option<u64>) -> Self {
        let tier = Tier::for_memory(bytes);
        let pool = Self::new(Policy::for_memory(bytes));
        pool.0.borrow_mut().tier = Some(tier);
        pool
    }

    /// Pool sized from performance mode, measured host RAM, and an optional
    /// explicit harness override.
    ///
    /// On known small hosts (at or below 4 GiB), manual synthetic targets are
    /// capped at measured RAM so Medium and High stay within what the machine
    /// has, while Low keeps its smaller target and Auto/unknown stay unchanged.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn for_mode(
        mode: PerformanceMode,
        host_memory: Option<u64>,
        override_memory: Option<u64>,
    ) -> Self {
        Self::for_mode_with_available(mode, host_memory, None, override_memory)
    }

    /// Pool sized from performance mode, total host RAM, live available RAM,
    /// and an optional explicit harness override.
    pub fn for_mode_with_available(
        mode: PerformanceMode,
        host_memory: Option<u64>,
        available_memory: Option<u64>,
        override_memory: Option<u64>,
    ) -> Self {
        let (policy, tier) =
            policy_and_tier_for(mode, host_memory, available_memory, override_memory);
        let speculative_suppressed =
            override_memory.is_none() && available_memory.is_some_and(|avail| avail <= 512 * MIB);
        Self(Rc::new(RefCell::new(State {
            policy,
            tier: Some(tier),
            mode,
            total_memory: host_memory,
            override_memory,
            dynamic: override_memory.is_none(),
            accounts: BTreeMap::new(),
            next: 0,
            peak: (0, 0),
            speculative_suppressed,
            recovered_since: None,
            last_available_memory: available_memory,
        })))
    }

    /// Suppresses speculative read-ahead immediately upon a low-memory pressure
    /// signal until free RAM stays recovered for `SPECULATIVE_RECOVERY_WINDOW`.
    /// Visible tiles stay unconditionally permitted via `Ledger::reserve_required`.
    pub fn note_low_memory_pressure(&self) -> bool {
        let mut state = self.0.borrow_mut();
        if !state.dynamic || state.override_memory.is_some() {
            return false;
        }
        let was_suppressed = state.speculative_suppressed;
        state.speculative_suppressed = true;
        state.recovered_since = None;
        let changed =
            !was_suppressed || state.policy.read_ahead || state.policy.read_ahead_pages != 0;
        state.policy.read_ahead = false;
        state.policy.read_ahead_pages = 0;
        changed
    }

    /// Whether speculative admission (read-ahead tiles, preview warming, hover
    /// pre-open) is currently permitted.
    pub fn speculative_allowed(&self) -> bool {
        let state = self.0.borrow();
        !state.speculative_suppressed && state.policy.read_ahead
    }

    /// Whether speculative admission is currently suppressed following low-memory
    /// pressure (independent of whether the host's base tier enables read-ahead).
    pub fn is_speculative_suppressed(&self) -> bool {
        self.0.borrow().speculative_suppressed
    }

    /// Remaining duration in the sustained healthy confirmation window when
    /// memory has already recorded a healthy sample while suppressed.
    pub fn speculative_recovery_remaining(&self, now: Instant) -> Option<Duration> {
        let state = self.0.borrow();
        if !state.speculative_suppressed {
            return None;
        }
        let since = state.recovered_since?;
        Some(SPECULATIVE_RECOVERY_WINDOW.saturating_sub(now.saturating_duration_since(since)))
    }

    /// Updates the pool's policy and tier from a fresh `available_memory`
    /// reading at `now`. Speculative admission returns only after sustained
    /// recovery above `512 MiB + SPECULATIVE_RECOVERY_HYSTERESIS` for
    /// `SPECULATIVE_RECOVERY_WINDOW`. A failed query (`None`) preserves the
    /// last valid budget and cancels any in-progress recovery confirmation so
    /// recovery falls back to bounded backoff instead of spinning.
    pub fn update_available_at(&self, available_memory: Option<u64>, now: Instant) -> bool {
        let mut state = self.0.borrow_mut();
        if !state.dynamic || state.override_memory.is_some() {
            return false;
        }
        let effective_available = match available_memory {
            Some(avail) => {
                state.last_available_memory = Some(avail);
                Some(avail)
            }
            None => state.last_available_memory,
        };
        let (mut policy, tier) = policy_and_tier_for(
            state.mode,
            state.total_memory,
            effective_available,
            state.override_memory,
        );
        let recovery_floor = (512 * MIB).saturating_add(SPECULATIVE_RECOVERY_HYSTERESIS);
        match available_memory {
            Some(avail) if avail <= 512 * MIB => {
                state.speculative_suppressed = true;
                state.recovered_since = None;
            }
            Some(avail) if state.speculative_suppressed => {
                if avail >= recovery_floor {
                    let since = *state.recovered_since.get_or_insert(now);
                    if now.saturating_duration_since(since) >= SPECULATIVE_RECOVERY_WINDOW {
                        state.speculative_suppressed = false;
                        state.recovered_since = None;
                    }
                } else {
                    state.recovered_since = None;
                }
            }
            Some(_) => {}
            None => {
                state.recovered_since = None;
            }
        }
        if state.speculative_suppressed {
            policy.read_ahead = false;
            policy.read_ahead_pages = 0;
        }
        let changed = state.policy != policy || state.tier != Some(tier);
        state.policy = policy;
        state.tier = Some(tier);
        changed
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

    /// Whether `reserve(bytes)` would succeed under this window's combined CPU + GPU
    /// share and the process-wide pool cap, without charging a lease.
    pub fn can_reserve(&self, bytes: u64) -> bool {
        let share = self.share();
        let total_used = self.pool.total_used();
        let cap = self
            .policy()
            .pool_bytes()
            .max(share.saturating_mul(self.pool.0.borrow().shown() as u64));
        self.used().saturating_add(bytes) <= share && total_used.saturating_add(bytes) <= cap
    }

    /// Provisional reservation (used for speculative read-ahead): charges
    /// `bytes` of CPU raster, or refuses when this window's combined CPU + GPU
    /// share or the whole pool has no room.
    pub fn reserve(&mut self, bytes: u64) -> Option<Lease> {
        if !self.can_reserve(bytes) {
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

    /// Cached files are memory a job may use. Leaving them out gave a busy Mac
    /// about 400 MB "available" and one-worker scan detection, four times slower.
    #[cfg(target_os = "macos")]
    #[test]
    fn available_memory_counts_cached_files() {
        let pages = |name: &str| -> u64 {
            let out = std::process::Command::new("/usr/sbin/sysctl")
                .args(["-n", name])
                .output()
                .unwrap();
            String::from_utf8(out.stdout)
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        let cached = pages("vm.page_pageable_external_count") * pages("hw.pagesize");
        // Half, because the number moves while the two readings are taken.
        assert!(host_available_memory().unwrap() >= cached / 2);
    }

    /// Section 5.5 at M15 + V-R06 combined CPU+GPU budgeting: shares split the
    /// combined pool evenly, never below one visible view (`COMBINED_FLOOR`);
    /// closing a window returns everything it held, textures included.
    #[test]
    fn two_three_and_four_window_budgets_and_retirement_on_close() {
        assert_eq!(FLOOR, 24 * 514 * 514 * 4);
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
        let mut a = first.reserve(FLOOR).unwrap();
        first.charge_gpu(&mut a, FLOOR);
        let mut b = second.reserve(FLOOR).unwrap();
        second.charge_gpu(&mut b, FLOOR);
        assert!(first.reserve(1).is_none() && second.reserve(1).is_none());
        assert_eq!(
            pool.total_used(),
            2 * COMBINED_FLOOR,
            "two windows: two floors"
        );
        let mut third = pool.join();
        assert_eq!(
            third.share(),
            COMBINED_FLOOR,
            "a third window keeps one visible view"
        );
        let mut c = third.reserve(FLOOR).unwrap();
        third.charge_gpu(&mut c, FLOOR);
        assert_eq!(
            pool.total_used(),
            3 * COMBINED_FLOOR,
            "three windows: three floors"
        );
        // Close the third window without releasing: its account goes whole.
        drop(third);
        assert_eq!(pool.windows(), 2);
        assert_eq!(pool.totals(), (2 * FLOOR, 2 * FLOOR));
        assert_eq!(pool.peak(), (3 * FLOOR, 3 * FLOOR));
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
    fn manual_performance_modes_stay_within_measured_small_hosts() {
        for mode in PerformanceMode::ALL {
            let pool = Pool::for_mode(mode, Some(2 * GIB), None);
            assert_eq!(pool.tier(), Some(Tier::Constrained), "2 GiB {mode:?}");
            assert_eq!(pool.policy(), Policy::CONSTRAINED, "2 GiB {mode:?}");
        }

        let low_4g = Pool::for_mode(PerformanceMode::Low, Some(4 * GIB), None);
        assert_eq!(low_4g.tier(), Some(Tier::Constrained));
        assert_eq!(low_4g.policy().pool_bytes(), 96 * MIB);

        for mode in [
            PerformanceMode::Auto,
            PerformanceMode::Medium,
            PerformanceMode::High,
        ] {
            let pool = Pool::for_mode(mode, Some(4 * GIB), None);
            assert_eq!(pool.tier(), Some(Tier::Small), "4 GiB {mode:?}");
            assert_eq!(pool.policy().pool_bytes(), 192 * MIB, "4 GiB {mode:?}");
            assert_eq!(pool.policy().read_ahead_pages, 1, "4 GiB {mode:?}");
        }

        // Larger hosts keep the full manual Low and High range.
        let low_16g = Pool::for_mode(PerformanceMode::Low, Some(16 * GIB), None);
        assert_eq!(low_16g.tier(), Some(Tier::Constrained));
        assert_eq!(low_16g.policy().pool_bytes(), 96 * MIB);

        let high_16g = Pool::for_mode(PerformanceMode::High, Some(16 * GIB), None);
        assert_eq!(high_16g.tier(), Some(Tier::Large));
        assert_eq!(high_16g.policy().pool_bytes(), POOL_MAX_BYTES);

        // Unknown host memory keeps Auto bounded and manual modes unchanged.
        let auto_unknown = Pool::for_mode(PerformanceMode::Auto, None, None);
        assert_eq!(auto_unknown.tier(), Some(Tier::Small));
        assert_eq!(auto_unknown.policy().pool_bytes(), 192 * MIB);
        let high_unknown = Pool::for_mode(PerformanceMode::High, None, None);
        assert_eq!(high_unknown.tier(), Some(Tier::Large));
        assert_eq!(high_unknown.policy().pool_bytes(), POOL_MAX_BYTES);

        // Explicit harness override takes precedence over both mode and host RAM.
        let overridden_up = Pool::for_mode(PerformanceMode::Low, Some(2 * GIB), Some(32 * GIB));
        assert_eq!(overridden_up.tier(), Some(Tier::Large));
        assert_eq!(overridden_up.policy().pool_bytes(), POOL_MAX_BYTES);
        let overridden_down = Pool::for_mode(PerformanceMode::High, Some(16 * GIB), Some(2 * GIB));
        assert_eq!(overridden_down.tier(), Some(Tier::Constrained));
        assert_eq!(overridden_down.policy(), Policy::CONSTRAINED);

        // Required visible tile reservations still succeed on a capped small host.
        let capped = Pool::for_mode(PerformanceMode::High, Some(4 * GIB), None);
        let mut ledger = capped.join();
        let required = ledger.reserve_required(200 * MIB);
        assert_eq!(required.cpu(), 200 * MIB);
        ledger.release(required);
    }

    #[test]
    fn pool_follows_live_available_memory_and_recovers() {
        let start = Instant::now();
        let pool = Pool::for_mode_with_available(
            PerformanceMode::Auto,
            Some(8 * GIB),
            Some(8 * GIB),
            None,
        );
        assert_eq!(pool.tier(), Some(Tier::Medium));
        let full_medium_pool = pool.policy().pool_bytes();
        assert!(full_medium_pool > 400 * MIB);
        assert!(pool.policy().read_ahead);

        // Normal multitasking free RAM (2 GiB free on an 8 GiB host) keeps full
        // tier, read-ahead, and pipelining with zero performance compromise.
        assert!(!pool.update_available_at(Some(2 * GIB), start));
        assert_eq!(pool.tier(), Some(Tier::Medium));
        assert_eq!(pool.policy().pool_bytes(), full_medium_pool);
        assert!(pool.policy().read_ahead);
        assert_eq!(pool.policy().in_flight, 2);

        // Tight free RAM (1 GiB free): caps pool smoothly without disabling
        // read-ahead or tile pipelining.
        assert!(pool.update_available_at(Some(GIB), start + Duration::from_secs(1)));
        assert_eq!(pool.tier(), Some(Tier::Medium));
        assert_eq!(pool.policy().pool_bytes(), 256 * MIB);
        assert!(pool.policy().read_ahead);
        assert_eq!(pool.policy().in_flight, 2);

        // Severe pressure (512 MiB free): drops to Constrained while keeping COMBINED_FLOOR.
        let t_low = start + Duration::from_secs(2);
        assert!(pool.update_available_at(Some(512 * MIB), t_low));
        assert_eq!(pool.tier(), Some(Tier::Constrained));
        assert!(pool.policy().pool_bytes() < 96 * MIB);
        assert!(pool.policy().pool_bytes() >= COMBINED_FLOOR);
        assert!(!pool.policy().read_ahead);
        assert!(!pool.speculative_allowed());

        // Visible tiles stay unconditionally permitted during speculative suppression.
        let mut ledger = pool.join();
        let visible = ledger.reserve_required(64 * MIB);
        assert_eq!(visible.cpu(), 64 * MIB);
        ledger.release(visible);

        // Brief recovery to 6 GiB restores pool bytes/tier immediately, but keeps
        // speculative read-ahead suppressed until recovery lasts SPECULATIVE_RECOVERY_WINDOW.
        let t_recover_start = t_low + Duration::from_secs(1);
        assert!(pool.update_available_at(Some(6 * GIB), t_recover_start));
        assert_eq!(pool.tier(), Some(Tier::Medium));
        assert_eq!(pool.policy().pool_bytes(), full_medium_pool);
        assert!(
            !pool.policy().read_ahead,
            "brief recovery must not immediately restore speculative read-ahead"
        );
        assert_eq!(pool.policy().read_ahead_pages, 0);

        // A dip below threshold + hysteresis (600 MiB < 640 MiB) resets the recovery timer.
        let t_dip = t_recover_start + Duration::from_secs(20);
        let _ = pool.update_available_at(Some(600 * MIB), t_dip);
        assert!(!pool.policy().read_ahead);

        // Sustained recovery past SPECULATIVE_RECOVERY_WINDOW restores read-ahead.
        let t_healthy = t_dip + Duration::from_secs(1);
        let _ = pool.update_available_at(Some(6 * GIB), t_healthy);
        assert!(!pool.policy().read_ahead);
        assert!(pool.update_available_at(Some(6 * GIB), t_healthy + SPECULATIVE_RECOVERY_WINDOW));
        assert_eq!(pool.tier(), Some(Tier::Medium));
        assert_eq!(pool.policy().pool_bytes(), full_medium_pool);
        assert!(pool.policy().read_ahead);
        assert_eq!(pool.policy().read_ahead_pages, 2);
        assert!(pool.speculative_allowed());

        // Explicit OS pressure notification suppresses speculation immediately even
        // when the raw available reading has not dipped below 512 MiB.
        assert!(pool.note_low_memory_pressure());
        assert!(!pool.policy().read_ahead);
        assert_eq!(pool.policy().read_ahead_pages, 0);
        let t_after_signal = t_healthy + SPECULATIVE_RECOVERY_WINDOW + Duration::from_secs(1);
        assert!(!pool.update_available_at(Some(6 * GIB), t_after_signal));
        assert!(!pool.policy().read_ahead);
        assert!(
            pool.update_available_at(Some(6 * GIB), t_after_signal + SPECULATIVE_RECOVERY_WINDOW)
        );
        assert!(pool.policy().read_ahead);

        // Explicit harness override is never overwritten by live available RAM.
        let overridden = Pool::for_mode_with_available(
            PerformanceMode::Auto,
            Some(16 * GIB),
            Some(16 * GIB),
            Some(16 * GIB),
        );
        assert!(!overridden.update_available_at(Some(512 * MIB), start));
        assert!(!overridden.note_low_memory_pressure());
        assert_eq!(overridden.tier(), Some(Tier::Large));
    }

    #[test]
    fn host_available_memory_parsers_distinguish_zero_from_failed_query() {
        assert_eq!(
            parse_linux_meminfo_available_bytes("MemAvailable: 0 kB\n"),
            Some(0)
        );
        assert_eq!(parse_linux_meminfo_available_bytes(""), None);
        assert_eq!(
            macos_available_memory_bytes(Some(16_384), Some(0), Some(0), Some(0)),
            Some(0)
        );
        assert_eq!(
            macos_available_memory_bytes(Some(16_384), None, Some(0), Some(0)),
            None
        );
        assert_eq!(windows_available_memory_bytes(true, 0), Some(0));
        assert_eq!(windows_available_memory_bytes(false, 0), None);
    }

    #[test]
    fn remembered_available_memory_and_pool_preserve_conservative_budget_on_failed_query() {
        let slot = AtomicU64::new(UNKNOWN_AVAILABLE_MEMORY);
        assert_eq!(read_remembered_available_memory(&slot), None);
        assert_eq!(record_available_memory(Some(0), &slot), Some(0));
        assert_eq!(read_remembered_available_memory(&slot), Some(0));
        // Subsequent failed OS query keeps the remembered `0` bytes reading.
        assert_eq!(record_available_memory(None, &slot), None);
        assert_eq!(read_remembered_available_memory(&slot), Some(0));
        assert_eq!(record_available_memory(Some(4 * GIB), &slot), Some(4 * GIB));
        assert_eq!(read_remembered_available_memory(&slot), Some(4 * GIB));

        let start = Instant::now();
        let pool = Pool::for_mode_with_available(
            PerformanceMode::Auto,
            Some(16 * GIB),
            Some(8 * GIB),
            None,
        );
        // Low reading constrains budget and suppresses speculation.
        assert!(pool.update_available_at(Some(256 * MIB), start));
        let constrained_pool = pool.policy().pool_bytes();
        assert_eq!(pool.tier(), Some(Tier::Constrained));
        assert!(!pool.speculative_allowed());

        // Failed OS query (`None`) after a low reading must keep the
        // constrained tile allowance instead of expanding back to 16 GiB.
        assert!(!pool.update_available_at(None, start + Duration::from_secs(1)));
        assert_eq!(pool.tier(), Some(Tier::Constrained));
        assert_eq!(pool.policy().pool_bytes(), constrained_pool);
        assert!(!pool.speculative_allowed());

        // Healthy reading starts 30 s confirmation; `None` at deadline clears
        // `recovered_since` so remaining confirmation becomes `None` (no 1 ms spin).
        let t_healthy = start + Duration::from_secs(15);
        assert!(pool.update_available_at(Some(8 * GIB), t_healthy));
        assert!(pool.speculative_recovery_remaining(t_healthy).is_some());
        let t_deadline = t_healthy + SPECULATIVE_RECOVERY_WINDOW;
        let _ = pool.update_available_at(None, t_deadline);
        assert!(!pool.speculative_allowed());
        assert_eq!(pool.speculative_recovery_remaining(t_deadline), None);
    }
}
