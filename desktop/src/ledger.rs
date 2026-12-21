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
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The smallest share a window gets: 24 visible 512² RGBA tiles (5.5).
pub const FLOOR: u64 = 24 * MIB;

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

    pub fn policy(self) -> Policy {
        let (bytes, read_ahead_pages) = match self {
            Self::Constrained => return Policy::CONSTRAINED,
            // Room for the view, one more of its size and the view read
            // ahead (about 15 MiB each for P02 at scale 2), and little else
            // retained: a 96 MiB pool settled P02 at 220 MiB against G03's
            // 200 on BGK, 64 MiB keeps it near the ≤2 GiB tier's 187 (M15).
            // Direction-aware read-ahead depth scales 1/2/4 pages by tier (V-R04),
            // still strictly bounded by the ledger's free headroom.
            Self::Small => (64 * MIB, 1),
            Self::Medium => (64 * MIB, 2),
            Self::Large => (64 * MIB, 4),
        };
        // Two pipelined tile requests on non-constrained tiers: measured on BGK
        // (B1) to cut P02 blank/stale 57 -> 43 ms, ccitt116 zoom settle 112 -> 49 ms
        // and DjVu fitWidth settle 68 -> 9 ms without extra engine RSS; 3 in flight
        // gave no further gain. Constrained (≤2 GiB) stays at 1.
        Policy {
            cpu_bytes: bytes,
            gpu_bytes: bytes,
            in_flight: 2,
            read_ahead: read_ahead_pages > 0,
            read_ahead_pages,
        }
    }
}

/// Physical memory of this host, when the platform reports it.
pub fn host_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = text.lines().find(|line| line.starts_with("MemTotal:"))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kib * 1024)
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
}

impl Policy {
    pub const CONSTRAINED: Self = Self {
        cpu_bytes: 48 << 20,
        gpu_bytes: 48 << 20,
        in_flight: 1,
        read_ahead: false,
        read_ahead_pages: 0,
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
        (self.policy.cpu_bytes / windows)
            .max(FLOOR.min(self.policy.cpu_bytes))
            .min(self.policy.cpu_bytes)
    }

    fn totals(&self) -> (u64, u64) {
        self.accounts.values().fold((0, 0), |(cpu, gpu), account| {
            (cpu + account.cpu, gpu + account.gpu)
        })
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

    pub fn for_tier(tier: Tier) -> Self {
        let pool = Self::new(tier.policy());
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

    /// The CPU bytes this window may hold now.
    pub fn share(&self) -> u64 {
        self.pool.0.borrow().share()
    }

    /// Whether this view is off screen; a hidden view holds no share.
    pub fn set_hidden(&mut self, hidden: bool) -> bool {
        let mut state = self.pool.0.borrow_mut();
        let account = state.accounts.get_mut(&self.id).expect("joined");
        std::mem::replace(&mut account.hidden, hidden) != hidden
    }

    /// This window holds more than its share, after another window joined.
    pub fn over_share(&self) -> bool {
        self.cpu() > self.share()
    }

    /// Charges `bytes` of CPU raster, or refuses when this window's share or
    /// the whole pool has no room.
    pub fn reserve(&mut self, bytes: u64) -> Option<Lease> {
        let share = self.share();
        let (total, _) = self.pool.totals();
        let cap = self
            .policy()
            .cpu_bytes
            .max(share * self.pool.0.borrow().shown() as u64);
        if self.cpu() + bytes > share || total + bytes > cap {
            return None;
        }
        self.update(|account| {
            account.cpu += bytes;
            account.leases += 1;
            account.peak.0 = account.peak.0.max(account.cpu);
        });
        Some(Lease { cpu: bytes, gpu: 0 })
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

    /// Section 5.5 at M15: one, two, then three windows on the ≤2 GiB tier
    /// and three, then four on the >2–4 GiB tier. Shares split the pool,
    /// never below one visible view; closing a window returns everything it
    /// held, textures included, and the others may grow again.
    #[test]
    fn two_three_and_four_window_budgets_and_retirement_on_close() {
        let pool = Pool::for_tier(Tier::Constrained);
        let mut first = pool.join();
        assert_eq!(first.share(), 48 * MIB);
        let mut held = first.reserve(40 * MIB).unwrap();
        first.charge_gpu(&mut held, 40 * MIB);
        let mut second = pool.join();
        assert_eq!((first.share(), second.share()), (24 * MIB, 24 * MIB));
        assert!(
            first.over_share(),
            "the first window must shed retained tiles"
        );
        // The pool is full: the newcomer gets nothing until the first sheds.
        assert!(second.reserve(16 * MIB).is_none());
        first.release(held);
        let a = first.reserve(24 * MIB).unwrap();
        let b = second.reserve(24 * MIB).unwrap();
        assert!(first.reserve(1).is_none() && second.reserve(1).is_none());
        assert_eq!(pool.totals().0, 48 * MIB, "two windows: 48 MiB in all");
        let mut third = pool.join();
        assert_eq!(
            third.share(),
            FLOOR,
            "a third window keeps one visible view"
        );
        let c = third.reserve(FLOOR).unwrap();
        assert_eq!(pool.totals().0, 72 * MIB, "three windows: three floors");
        let mut texture = c;
        third.charge_gpu(&mut texture, FLOOR);
        // Close the third window without releasing: its account goes whole.
        drop(third);
        assert_eq!(pool.windows(), 2);
        assert_eq!(pool.totals(), (48 * MIB, 0));
        assert_eq!(pool.peak().0, 72 * MIB);
        let _ = texture;
        first.release(a);
        second.release(b);
        drop(second);
        assert_eq!(
            first.share(),
            48 * MIB,
            "the last window gets the pool back"
        );
        assert!(first.is_empty());

        let pool = Pool::for_tier(Tier::Small);
        let windows: Vec<Ledger> = (0..3).map(|_| pool.join()).collect();
        assert_eq!(
            windows[0].share(),
            FLOOR,
            "64 MiB over three is below the floor"
        );
        let fourth = pool.join();
        assert_eq!(fourth.share(), FLOOR);
        drop(fourth);
        assert_eq!(windows[2].share(), FLOOR);
        drop(windows);
        let two: Vec<Ledger> = (0..2).map(|_| pool.join()).collect();
        assert_eq!(two[1].share(), 32 * MIB);
    }

    /// P0: a background tab takes no share, so the shown view can hold a
    /// whole visible view; shown again, the split is even once more.
    #[test]
    fn a_hidden_view_takes_no_share_of_the_split() {
        let pool = Pool::for_tier(Tier::Constrained);
        let mut shown = pool.join();
        let mut hidden = pool.join();
        assert_eq!(shown.share(), FLOOR);
        assert!(hidden.set_hidden(true));
        assert!(!hidden.set_hidden(true), "unchanged");
        assert_eq!(shown.share(), pool.policy().cpu_bytes);
        let lease = shown.reserve(32 * MIB).expect("a whole visible view fits");
        assert!(hidden.set_hidden(false));
        assert!(shown.over_share(), "the shown view sheds to the even split");
        shown.release(lease);
    }
}
