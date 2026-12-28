//! Tile identity and residency (section 5.3). A tile is one rectangle of a
//! page raster at one exact device transform. Its key names everything the
//! pixels depend on, so two requests with equal keys may share bytes and a
//! key never outlives the open document it came from. The state machine
//! charges the ledger before a request leaves and releases the charge only
//! after the renderer has painted a frame without the tile.
//!
//! ```text
//! unrequested → reserved → decoding → CPU ready → upload pending → visible
//!                     ↘ stale / failed / cancelled → retire
//! visible → retained only under reserve → reused or retired
//! retire → wait for outstanding renderer references → release bytes and lease
//! ```
//!
//! `I` is the presentation's image handle, kept across paints of the same
//! bytes. Tests use `()`.
use crate::engine::Error;
use crate::ledger::{Lease, Ledger};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

/// Consecutive failure cap per thumbnail before surfacing an error until retry (SB-T4).
pub const THUMBNAIL_MAX_ATTEMPTS: u8 = 3;
/// Per-thumbnail render timeout matching Stable's thumbnail scheduler (SB-T4).
pub const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(30);

/// CPU bytes split between page rasters and rail thumbnails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TileMemoryBreakdown {
    pub page_cpu_bytes: u64,
    pub thumbnail_cpu_bytes: u64,
}

/// The pixels of a tile are a function of exactly these fields.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    /// One open document. A reopen of the same path gets a new one.
    pub document: u64,
    pub revision: Arc<str>,
    /// Digest of the slice options sent with the request, live edits
    /// included (FNV-1a of their JSON text).
    pub appearance: u64,
    /// One-based page within the revision.
    pub page: u32,
    /// Page rotation plus view rotation, in degrees.
    pub rotation: u16,
    /// Device pixels per point, as `f64` bits.
    pub scale: u64,
    /// Exact post-rotation device grid used to resample a DjVu page.
    pub raster: (u32, u32),
    /// Rectangle in the page raster: x, y, width, height in device pixels.
    pub rect: [u32; 4],
}

/// Whether a thumbnail `width` serves a `wanted` one: large enough, and not scaled down so far
/// that it looks harsh.
pub fn thumbnail_fits(width: u32, wanted: u32) -> bool {
    width >= wanted && width * 2 <= wanted * 3
}

impl TileKey {
    pub fn bytes(&self) -> u64 {
        (u64::from(self.rect[2]) + 2)
            .saturating_mul(u64::from(self.rect[3]) + 2)
            .saturating_mul(4)
    }

    /// The same page content and turn, at any size.
    pub fn same_picture(&self, other: &Self) -> bool {
        self.document == other.document
            && self.revision == other.revision
            && self.appearance == other.appearance
            && self.page == other.page
            && self.rotation == other.rotation
    }

    /// The same page raster, any rectangle: tiles a paint may stand in for.
    pub fn same_raster(&self, other: &Self) -> bool {
        self.same_picture(other) && self.scale == other.scale && self.raster == other.raster
    }
}

/// One exact, lower-resolution whole-page raster for the existing sharp picture.
/// `inset` chooses another nearby size when a thumbnail already owns this key.
pub fn bounded_page_base(
    sharp: &TileKey,
    page: crate::layout::PageBox,
    cap: u32,
    inset: u32,
) -> Option<TileKey> {
    let (_, width, height) =
        crate::layout::page_transform(page.view_box, page.user_unit, 1.0, sharp.rotation);
    let long = width.max(height);
    let sharp_scale = f64::from_bits(sharp.scale);
    if !long.is_finite() || long <= 0.0 || !sharp_scale.is_finite() || sharp_scale <= 0.0 {
        return None;
    }
    let size = cap
        .min((long * sharp_scale * 0.5).floor().max(1.0) as u32)
        .checked_sub(inset)?;
    if size == 0 {
        return None;
    }
    let scale = f64::from(size) / long;
    let grid = crate::layout::pixel_grid(width * scale, height * scale, 1.0);
    let raster = (grid.pixel_width, grid.pixel_height);
    let key = TileKey {
        scale: scale.to_bits(),
        raster,
        rect: [0, 0, raster.0, raster.1],
        ..sharp.clone()
    };
    (!key.same_raster(sharp) && raster.0.max(raster.1) <= cap).then_some(key)
}

pub fn digest(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Returns free pages held by glibc arenas back to the OS after retired tile
/// buffers drop at rest, while keeping glibc's fast arena reuse during active
/// rendering.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim_allocator() {
    // SAFETY: glibc's malloc_trim(0) is thread-safe and only releases free
    // pages across allocator arenas back to the kernel.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn trim_allocator() {}

/// Keeps glibc returning a freed pixel buffer to the system at once, whichever thread allocated
/// it. By default the first large buffer freed raises the size up to which buffers share an
/// arena, and `malloc_trim` leaves the free end of every arena but the first alone, so each
/// thread's arena keeps the pictures of closed tabs. Setting the size, here to glibc's own start
/// value, turns the raising off. Call it before the first thread starts.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn return_freed_buffers() {
    // SAFETY: mallopt only changes allocator settings.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn return_freed_buffers() {}

const INLINE_READINESS_ROWS: usize = 16;

/// Per-frame readiness summary for one visible page's exact raster and visible
/// tile rows. Built once per frame in [`Tiles::summarize_frame`] without
/// keeping cross-frame state, and shared by quiet/suppression decisions, row
/// counters, and [`Tiles::reveal_page_with_summary`].
#[derive(Clone, Debug)]
pub struct PageReadiness {
    pub all_ready: bool,
    pub ready_rows: usize,
    pub has_painted_same_raster: bool,
    pub has_recent_page_paint: bool,
    has_stand_in_candidate: bool,
    inline_rows: [(u32, bool); INLINE_READINESS_ROWS],
    inline_len: usize,
    overflow_rows: Vec<(u32, bool)>,
}

impl PageReadiness {
    pub fn row_ready(&self, y: u32) -> bool {
        self.inline_rows[..self.inline_len]
            .iter()
            .chain(self.overflow_rows.iter())
            .find(|(row, _)| *row == y)
            .is_some_and(|(_, ready)| *ready)
    }
}

/// The tiles of a `width`×`height` page raster that meet `visible` (x0, y0,
/// x1, y1 in raster pixels), nearest the centre of `visible` first.
pub fn grid(width: u32, height: u32, visible: [i64; 4], size: u32) -> Vec<[u32; 4]> {
    let [x0, y0, x1, y1] = visible;
    let size_i = i64::from(size);
    let (x0, y0) = (x0.max(0), y0.max(0));
    let (x1, y1) = (x1.min(i64::from(width)), y1.min(i64::from(height)));
    if x0 >= x1 || y0 >= y1 {
        return Vec::new();
    }
    let mut tiles = Vec::new();
    for row in y0 / size_i..=(y1 - 1) / size_i {
        for column in x0 / size_i..=(x1 - 1) / size_i {
            let (x, y) = ((column * size_i) as u32, (row * size_i) as u32);
            tiles.push([x, y, size.min(width - x), size.min(height - y)]);
        }
    }
    let centre = ((x0 + x1) as f64 / 2.0, (y0 + y1) as f64 / 2.0);
    let distance = |tile: &[u32; 4]| {
        let dx = f64::from(tile[0]) + f64::from(tile[2]) / 2.0 - centre.0;
        let dy = f64::from(tile[1]) + f64::from(tile[3]) / 2.0 - centre.1;
        dx * dx + dy * dy
    };
    tiles.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
    tiles
}

/// The tiles of a `width`×`height` page raster that meet `visible`, ordered
/// nearest the leading edge of a scroll in `direction` (`>= 0` top-first for
/// downward scroll, `< 0` bottom-first for upward scroll; V-R04, V-R17).
pub fn leading_edge_grid(
    width: u32,
    height: u32,
    visible: [i64; 4],
    size: u32,
    direction: i8,
) -> Vec<[u32; 4]> {
    let mut tiles = grid(width, height, visible, size);
    if direction < 0 {
        tiles.sort_by_key(|tile| (std::cmp::Reverse(tile[1].saturating_add(tile[3])), tile[0]));
    } else {
        tiles.sort_by_key(|tile| (tile[1], tile[0]));
    }
    tiles
}

/// Whether the union of axis-aligned tile rectangles `[x, y, w, h]` covers every
/// pixel of `target` `[x0, y0, x1, y1]`.
fn rects_cover_box(rects: &[[u32; 4]], target: [u64; 4]) -> bool {
    let [tx0, ty0, tx1, ty1] = target;
    if tx0 >= tx1 || ty0 >= ty1 {
        return true;
    }
    let mut xs = Vec::with_capacity(rects.len() * 2 + 2);
    xs.push(tx0);
    xs.push(tx1);
    for &[rx, ry, rw, rh] in rects {
        if rw == 0 || rh == 0 {
            continue;
        }
        let x0 = u64::from(rx);
        let x1 = x0 + u64::from(rw);
        let y0 = u64::from(ry);
        let y1 = y0 + u64::from(rh);
        if x1 <= tx0 || x0 >= tx1 || y1 <= ty0 || y0 >= ty1 {
            continue;
        }
        xs.push(x0.clamp(tx0, tx1));
        xs.push(x1.clamp(tx0, tx1));
    }
    xs.sort_unstable();
    xs.dedup();
    let mut intervals = Vec::new();
    for strip in xs.windows(2) {
        let (xa, xb) = (strip[0], strip[1]);
        intervals.clear();
        for &[rx, ry, rw, rh] in rects {
            if rw == 0 || rh == 0 {
                continue;
            }
            let x0 = u64::from(rx);
            let x1 = x0 + u64::from(rw);
            if x0 <= xa && x1 >= xb {
                let y0 = u64::from(ry).max(ty0);
                let y1 = (u64::from(ry) + u64::from(rh)).min(ty1);
                if y0 < y1 {
                    intervals.push((y0, y1));
                }
            }
        }
        intervals.sort_unstable_by_key(|&(y0, _)| y0);
        let mut covered = ty0;
        for &(a, b) in &intervals {
            if a > covered {
                return false;
            }
            covered = covered.max(b);
            if covered >= ty1 {
                break;
            }
        }
        if covered < ty1 {
            return false;
        }
    }
    true
}

/// Maps `rect` from an old `(old_w, old_h)` page raster into the coordinate
/// space of a page rotated by `delta_degrees` clockwise (0, 90, 180 or 270),
/// returning `(transformed_rect, rotated_raster_size)` (V-R08).
pub fn rotate_rect(
    rect: [u32; 4],
    raster: (u32, u32),
    delta_degrees: u16,
) -> ([u32; 4], (u32, u32)) {
    let [x, y, rw, rh] = rect;
    let (w, h) = raster;
    match delta_degrees % 360 {
        90 => ([h.saturating_sub(y.saturating_add(rh)), x, rh, rw], (h, w)),
        180 => (
            [
                w.saturating_sub(x.saturating_add(rw)),
                h.saturating_sub(y.saturating_add(rh)),
                rw,
                rh,
            ],
            (w, h),
        ),
        270 => ([y, w.saturating_sub(x.saturating_add(rw)), rh, rw], (h, w)),
        _ => (rect, (w, h)),
    }
}

#[derive(Debug)]
enum State<I> {
    /// Charged, request not sent yet.
    Reserved,
    /// Request sent; the view process owes a reply.
    Decoding,
    /// Pixels received, presentation image not made yet.
    CpuReady,
    /// Image made, not painted yet.
    UploadPending(I),
    Visible(I),
    /// Painted before, not wanted by the current plan.
    Retained(I),
}

#[derive(Debug)]
struct Entry<I> {
    state: State<I>,
    lease: Lease,
    wanted: bool,
    /// Requested ahead of need (read-ahead): never painted, never waited for.
    ahead: bool,
    /// Sidebar thumbnail tile: never chosen as a viewport stand-in (D31 / R09).
    thumbnail: bool,
    /// Optional whole-page underlay; not a sharp tile or a thumbnail.
    base: bool,
    /// Last frame that painted it, for retained eviction order.
    painted: u64,
}

impl<I> Entry<I> {
    fn reserved(lease: Lease, ahead: bool) -> Self {
        Self {
            state: State::Reserved,
            lease,
            wanted: true,
            ahead,
            thumbnail: false,
            base: false,
            painted: 0,
        }
    }
}

/// Lossy JPEG preview decoded from the on-disk cache: serves the page list
/// until lossless engine pixels exist, and never answers a sharp page request.
#[derive(Debug)]
struct DiskThumbnail<I> {
    image: I,
    lease: Lease,
    wanted: bool,
    visible: bool,
    painted: u64,
}

/// What a reply did to the cache.
#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The key the reply answers; make its image.
    Ready(TileKey),
    /// The tile is no longer wanted and was retired.
    Stale,
    /// The reply answers no request this cache sent.
    Unexpected,
}

/// What one visible page paints in a frame under D33 complete reveal.
#[derive(Debug, PartialEq, Eq)]
pub enum PageReveal<'a, I> {
    /// Every visible tile of the page's current raster is ready.
    Complete(Vec<(&'a TileKey, &'a I)>),
    /// The current raster is incomplete, so only prior-scale stand-ins paint.
    StandIns(Vec<(&'a TileKey, &'a I)>),
    /// The current raster is incomplete and no stand-in exists: paper shell only.
    Shell,
}

/// Counters the lanes report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub requests: u64,
    pub rail_requests: u64,
    pub delivered: u64,
    pub stale: u64,
    pub refused: u64,
    pub evicted: u64,
    pub partial_visible_tile_frames: u64,
}

/// Prior raster identity selected as a stand-in group (`(revision, appearance, rotation, scale, raster)`).
type StandInGroup<'a> = (&'a str, u64, u16, u64, (u32, u32));

#[derive(Debug)]
struct InFlight {
    key: TileKey,
    generation: u64,
    base: bool,
    /// When `Some`, this decoding request was withdrawn from the reader and
    /// detached from `entries` so returning to `key` can dispatch a fresh
    /// request immediately while this CPU lease stays charged until the
    /// abandoned reply or cancellation arrives.
    abandoned_lease: Option<Lease>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ReadAhead {
    #[default]
    Continuous,
    /// A bounded prefix of exact continuous tiles, before the optional base.
    Landing(usize),
    /// Whole coming row, then the opposite row. Tests can group by raster.
    Paged(Option<usize>),
}

fn continuous_ahead_cap(view_bytes: u64, policy: crate::ledger::Policy) -> u64 {
    view_bytes
        .saturating_mul(policy.read_ahead_views() as u64)
        .clamp(16 << 20, 48 << 20)
}

#[derive(Debug)]
pub struct Tiles<I> {
    entries: HashMap<TileKey, Entry<I>>,
    /// Decoded on-disk JPEG thumbnails kept separate from lossless engine tiles.
    disk_thumbnails: HashMap<TileKey, DiskThumbnail<I>>,
    /// Viewport requests in send order with their generation.
    in_flight: VecDeque<InFlight>,
    /// Separate thumbnail lane requests in send order with generation and start time (SB-T4).
    rail_in_flight: VecDeque<(TileKey, u64, Instant)>,
    /// Consecutive thumbnail render failures per key (capped at `THUMBNAIL_MAX_ATTEMPTS`, SB-T4).
    rail_failures: HashMap<TileKey, u8>,
    /// Permanent reader refusals survive scrolling out of view. One key covers
    /// the whole raster, including rectangles that have never been requested.
    refusals: HashMap<u32, Vec<(TileKey, Error)>>,
    /// Pages the engine drew without the last rows of a damaged picture.
    damaged: HashMap<u32, Vec<TileKey>>,
    /// Keys pinned by the viewer's active held frame, kept with real CPU + GPU leases.
    held: std::collections::HashSet<TileKey>,
    replan: bool,
    /// Read-ahead waited for retiring leases to finish draining.
    ahead_deferred: bool,
    /// Smallest denied group, excluding visible GPU bytes that move into the ledger at paint.
    blocked: Option<u64>,
    /// Held second-view zoom admission waited for real lease retirement.
    held_deferred: bool,
    /// Retired tiles waiting for a frame painted without them.
    draining: Vec<(Option<I>, Lease, u64)>,
    /// The wanted visible keys in priority order (viewport tiles, then visible rail thumbnails).
    plan: Vec<TileKey>,
    /// Number of leading entries in `plan` that are visible viewport tiles.
    viewport_plan_len: usize,
    /// Ordered thumbnail demand: visible thumbnails first, then render-overscan thumbnails (SB-T4/T5).
    rail_plan: Vec<TileKey>,
    /// Viewport read-ahead keys, requested only after every wanted viewport tile.
    ahead: Vec<TileKey>,
    /// One bounded whole-page underlay for each visible partial raster.
    base_plan: Vec<TileKey>,
    /// Failed optional work must not repeatedly ask or refuse the real page.
    base_failures: std::collections::HashSet<TileKey>,
    read_ahead: ReadAhead,
    before_base: usize,
    frame: u64,
    pub counts: Counts,
}

impl<I> Default for Tiles<I> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            disk_thumbnails: HashMap::new(),
            in_flight: VecDeque::new(),
            rail_in_flight: VecDeque::new(),
            rail_failures: HashMap::new(),
            refusals: HashMap::new(),
            damaged: HashMap::new(),
            held: Default::default(),
            replan: false,
            ahead_deferred: false,
            blocked: None,
            held_deferred: false,
            draining: Vec::new(),
            plan: Vec::new(),
            viewport_plan_len: 0,
            rail_plan: Vec::new(),
            ahead: Vec::new(),
            base_plan: Vec::new(),
            base_failures: Default::default(),
            read_ahead: ReadAhead::Continuous,
            before_base: 0,
            frame: 1,
            counts: Counts::default(),
        }
    }
}

fn lease_bytes(lease: &Lease) -> u64 {
    lease.cpu().saturating_add(lease.gpu())
}

/// Whether a held frame and a newly requested zoom view can coexist in budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldCoexistence {
    FitsNow,
    WaitForRelease,
    CannotCoexist,
}

impl<I> Tiles<I> {
    pub fn held_deferred(&self) -> bool {
        self.held_deferred
    }

    pub fn has_live_leases(&self, keys: &[TileKey]) -> bool {
        keys.iter().all(|k| {
            self.image(k).is_some()
                && self
                    .entries
                    .get(k)
                    .is_some_and(|e| e.lease.cpu() >= k.bytes())
        })
    }

    pub fn set_held(&mut self, keys: impl IntoIterator<Item = TileKey>, ledger: &mut Ledger) {
        let idle =
            |e: &Entry<I>| !e.wanted && !matches!(e.state, State::Decoding | State::CpuReady);
        for k in std::mem::replace(&mut self.held, keys.into_iter().collect()) {
            if !self.held.contains(&k) && self.entries.get(&k).is_some_and(idle) {
                self.retire(&k, ledger);
            }
        }
    }

    pub fn clear_held(&mut self, retire_unwanted: bool, ledger: &mut Ledger) {
        self.held_deferred = false;
        if retire_unwanted {
            self.set_held([], ledger);
        } else {
            self.held.clear();
            self.shed_to_target(0, ledger.share(), &[], false, ledger);
        }
    }

    /// Whether the held frame and `wanted` fit now after evicting non-held work, or must wait.
    pub fn can_coexist_with_held(
        &mut self,
        wanted: &[TileKey],
        ledger: &mut Ledger,
    ) -> HeldCoexistence {
        self.held_deferred = false;
        if self.held.is_empty() || wanted.is_empty() {
            return HeldCoexistence::FitsNow;
        }
        let mut seen = std::collections::HashSet::with_capacity(wanted.len());
        let mut extra = 0u64;
        for k in wanted {
            if seen.insert(k) {
                let b = k.bytes();
                let have = self
                    .entries
                    .get(k)
                    .map_or(0, |e| e.lease.cpu().min(b) + e.lease.gpu().min(b));
                extra = extra.saturating_add(b.saturating_mul(2).saturating_sub(have));
            }
        }
        let cap = ledger.policy().pool_bytes().max(ledger.share());
        let fits = |used: u64| used.saturating_add(extra) <= cap;
        if extra == 0 || fits(ledger.pool().total_used()) {
            return HeldCoexistence::FitsNow;
        }
        let (mut evict, mut decoding) = (Vec::new(), 0u64);
        for (k, e) in &self.entries {
            if !self.held.contains(k) && !wanted.contains(k) {
                if matches!(e.state, State::Decoding) {
                    decoding = decoding.saturating_add(lease_bytes(&e.lease));
                } else {
                    let rank = u8::from(!e.ahead && !e.base) * (u8::from(!e.thumbnail) + 1);
                    evict.push((rank, e.painted, false, k.clone()));
                }
            }
        }
        for (k, e) in &self.disk_thumbnails {
            if !self.held.contains(k) && !wanted.contains(k) {
                evict.push((1, e.painted, true, k.clone()));
            }
        }
        evict.sort_by_key(|(rank, painted, _, _)| (*rank, *painted));
        for (_, _, disk, key) in evict {
            if disk {
                self.retire_disk_thumbnail(&key, ledger);
            } else {
                self.retire(&key, ledger);
            }
            self.counts.evicted += 1;
            if fits(ledger.pool().total_used()) {
                return HeldCoexistence::FitsNow;
            }
        }
        let pending = decoding.saturating_add(self.draining_bytes());
        if pending > 0 && fits(ledger.pool().total_used().saturating_sub(pending)) {
            for (k, e) in &mut self.entries {
                if !self.held.contains(k)
                    && !wanted.contains(k)
                    && matches!(e.state, State::Decoding)
                {
                    (e.wanted, e.ahead) = (false, false);
                }
            }
            self.ahead.clear();
            self.base_plan.clear();
            self.held_deferred = true;
            return HeldCoexistence::WaitForRelease;
        }
        HeldCoexistence::CannotCoexist
    }

    fn draining_bytes(&self) -> u64 {
        self.draining
            .iter()
            .map(|(_, l, _)| lease_bytes(l))
            .chain(
                self.in_flight
                    .iter()
                    .filter_map(|s| s.abandoned_lease.as_ref().map(lease_bytes)),
            )
            .sum()
    }

    pub fn admitted_ahead(&self) -> &[TileKey] {
        &self.ahead
    }

    pub fn set_read_ahead(&mut self, mode: ReadAhead) {
        self.replan |= self.read_ahead != mode;
        self.read_ahead = mode;
    }

    /// Sets the tiles the viewport wants, most urgent first. Tiles already
    /// held are reused, others are reserved while the ledger has room,
    /// shedding retained tiles first. Unsent reservations no longer wanted
    /// go back at once; a request in flight keeps its charge until its
    /// reply arrives.
    #[cfg(test)]
    pub fn plan(&mut self, wanted: Vec<TileKey>, ledger: &mut Ledger) {
        self.plan_ahead(wanted, Vec::new(), ledger);
    }

    /// `plan` with read-ahead: `ahead` are tiles just past the view, kept
    /// and requested after the wanted ones only while the ledger still has
    /// room for one more view on top (section 5.5: the visible path is
    /// reserved before prefetch, and speculation never sheds).
    #[cfg(test)]
    pub fn plan_ahead(&mut self, wanted: Vec<TileKey>, ahead: Vec<TileKey>, ledger: &mut Ledger) {
        self.plan_with_rail(wanted, Vec::new(), Vec::new(), ahead, ledger);
    }

    /// Plans viewport visible tiles (`wanted`, always admitted via V-R06),
    /// visible thumbnail rail tiles (`rail_visible`, provisional), render-overscan
    /// rail thumbnails (`rail_overscan`, provisional `ahead`), and speculative
    /// viewport read-ahead (`ahead`, provisional and bounded by combined headroom).
    pub fn plan_with_rail(
        &mut self,
        wanted: Vec<TileKey>,
        rail_visible: Vec<TileKey>,
        rail_overscan: Vec<TileKey>,
        ahead: Vec<TileKey>,
        ledger: &mut Ledger,
    ) {
        self.plan_with_bases(
            wanted,
            rail_visible,
            rail_overscan,
            ahead,
            Vec::new(),
            ledger,
        );
    }

    pub fn plan_with_bases(
        &mut self,
        mut wanted: Vec<TileKey>,
        mut rail_visible: Vec<TileKey>,
        mut rail_overscan: Vec<TileKey>,
        mut ahead: Vec<TileKey>,
        mut bases: Vec<TileKey>,
        ledger: &mut Ledger,
    ) {
        self.replan = false;
        self.ahead_deferred = false;
        self.blocked = None;
        // When a second account appears, withdraw only the previous sharp lead.
        // Ordinary rows still recover after pressure. A zoom target is not a guess.
        let mut withdrawn = Vec::new();
        if self.before_base > 0
            && !ledger.pool().single_view()
            && self.read_ahead == ReadAhead::Continuous
        {
            withdrawn = std::mem::take(&mut self.ahead);
            withdrawn.truncate(self.before_base);
            ahead.retain(|key| !withdrawn.contains(key));
        }
        self.before_base = 0;
        self.held_deferred = false;
        let mut primary_len = match self.read_ahead {
            ReadAhead::Paged(Some(n)) | ReadAhead::Landing(n) => Some(n.min(ahead.len())),
            _ => None,
        };
        if !self.refusals.is_empty() {
            if let Some(len) = &mut primary_len {
                *len = ahead[..*len]
                    .iter()
                    .filter(|key| !self.refused(key))
                    .count();
            }
            for keys in [
                &mut wanted,
                &mut rail_visible,
                &mut rail_overscan,
                &mut ahead,
            ] {
                keys.retain(|key| !self.refused(key));
            }
        }
        bases.retain(|key| {
            !self.refused(key)
                && !self.is_thumbnail(key)
                && !wanted.contains(key)
                && !rail_visible.contains(key)
                && !rail_overscan.contains(key)
                && !ahead.contains(key)
        });
        self.base_failures.retain(|key| bases.contains(key));
        self.base_plan = bases;
        let landing = matches!(self.read_ahead, ReadAhead::Landing(_));
        // Unsent optional work must compete again in the new order.
        if landing {
            for key in ahead.iter().chain(&self.base_plan) {
                if !self.held.contains(key)
                    && let std::collections::hash_map::Entry::Occupied(e) =
                        self.entries.entry(key.clone())
                    && matches!(e.get().state, State::Reserved)
                {
                    ledger.release(e.remove().lease);
                }
            }
        }
        for entry in self.entries.values_mut() {
            entry.wanted = false;
            entry.ahead = false;
        }
        for (key, entry) in &mut self.disk_thumbnails {
            entry.wanted = wanted.iter().any(|tile| tile.same_picture(key));
        }
        for key in &ahead {
            if let Some(entry) = self.entries.get_mut(key) {
                entry.wanted = true;
                entry.ahead = true;
                entry.base = false;
            }
        }
        for key in &rail_overscan {
            if let Some(entry) = self.entries.get_mut(key) {
                entry.wanted = true;
                entry.ahead = true;
                entry.thumbnail = true;
                entry.base = false;
            }
            if let Some(entry) = self.disk_thumbnails.get_mut(key) {
                entry.wanted = true;
            }
        }
        for key in &rail_visible {
            if let Some(entry) = self.entries.get_mut(key) {
                entry.wanted = true;
                entry.ahead = false;
                entry.thumbnail = true;
                entry.base = false;
            }
            if let Some(entry) = self.disk_thumbnails.get_mut(key) {
                entry.wanted = true;
            }
        }
        for key in &wanted {
            if let Some(entry) = self.entries.get_mut(key) {
                entry.wanted = true;
                entry.ahead = false;
                entry.thumbnail = false;
                entry.base = false;
            }
        }
        for key in &self.base_plan {
            if let Some(entry) = self.entries.get_mut(key) {
                entry.wanted = true;
                entry.ahead = true;
                // An already painted sharp raster keeps its ordinary stand-in role.
                if matches!(
                    entry.state,
                    State::Reserved | State::Decoding | State::CpuReady
                ) {
                    entry.base = true;
                }
            }
        }
        // Keep a larger committed thumbnail satisfying a smaller visible/overscan
        // demand alive so it is not evicted during bucket downsizes (SB-T4).
        let satisfied_holders: Vec<TileKey> = rail_visible
            .iter()
            .chain(&rail_overscan)
            .filter_map(|demand| self.larger_committed_thumbnail_key(demand).cloned())
            .collect();
        for holder in &satisfied_holders {
            if let Some(entry) = self.entries.get_mut(holder) {
                entry.wanted = true;
            } else if let Some(entry) = self.disk_thumbnails.get_mut(holder) {
                entry.wanted = true;
            }
        }
        for entry in self.disk_thumbnails.values_mut() {
            if !entry.wanted {
                entry.visible = false;
            }
        }
        // Painted tiles only read ahead again are old views, evicted first.
        for entry in self.entries.values_mut() {
            if entry.ahead
                && let State::Visible(_) = entry.state
            {
                let State::Visible(image) = std::mem::replace(&mut entry.state, State::Reserved)
                else {
                    unreachable!()
                };
                entry.state = State::Retained(image);
            }
        }
        let unwanted: Vec<TileKey> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.wanted)
            .map(|(key, _)| key.clone())
            .collect();
        for key in unwanted {
            let held = self.held.contains(&key);
            let entry = self.entries.get_mut(&key).expect("listed");
            if !held
                && entry.base
                && !matches!(entry.state, State::Decoding | State::CpuReady)
                && !wanted
                    .iter()
                    .any(|sharp| sharp.document == key.document && sharp.page == key.page)
            {
                self.retire(&key, ledger);
                continue;
            }
            match std::mem::replace(&mut entry.state, State::Reserved) {
                State::UploadPending(_) | State::Retained(_)
                    if !held && entry.painted == 0 && withdrawn.contains(&key) =>
                {
                    self.retire(&key, ledger);
                }
                State::Reserved if !held => {
                    let _ = self.retire(&key, ledger);
                }
                State::Reserved => entry.state = State::Reserved,
                State::Decoding => {
                    let thumbnail = entry.thumbnail;
                    entry.state = State::Decoding;
                    if !held && !thumbnail {
                        self.abandon_decoding(&key);
                    }
                }
                State::CpuReady => entry.state = State::CpuReady,
                State::UploadPending(image) | State::Visible(image) | State::Retained(image) => {
                    entry.state = State::Retained(image)
                }
            }
        }
        // V-R06: shed off-screen non-stand-in retained tiles first, then ALWAYS
        // admit every visible viewport tile (never refuse a visible tile on 4K
        // full-screen windows or split panes).
        let new_visible: Vec<&TileKey> = wanted
            .iter()
            .filter(|key| !self.entries.contains_key(*key))
            .collect();
        let needed_visible_combined: u64 = new_visible
            .iter()
            .map(|key| key.bytes().saturating_mul(2))
            .sum();
        if needed_visible_combined > 0
            && ledger.used().saturating_add(needed_visible_combined) > ledger.share()
        {
            self.shed(needed_visible_combined, &wanted, true, ledger);
        }
        for key in new_visible {
            let lease = ledger.reserve_required(key.bytes());
            self.entries
                .insert(key.clone(), Entry::reserved(lease, false));
        }
        // The visible tiles are required, including their still-unpainted GPU copies.
        // First shed ordinary retained work, then an optional base only if that is
        // still necessary for the actual visible share (not speculative headroom).
        let visible_gpu = self.pending_gpu(&wanted);
        if !self.base_plan.is_empty() || self.entries.values().any(|entry| entry.base) {
            self.shed(visible_gpu, &wanted, true, ledger);
            self.shed_bases_to_share(visible_gpu, &[], ledger);
        }
        for key in self.base_plan.clone().into_iter().filter(|_| !landing) {
            if self.entries.contains_key(&key) || self.base_failures.contains(&key) {
                continue;
            }
            let needed = key.bytes().saturating_mul(2).saturating_add(visible_gpu);
            self.shed(needed, &wanted, true, ledger);
            if !Self::base_fits(needed, ledger) {
                let speculative: Vec<_> = self
                    .entries
                    .iter()
                    .filter(|(entry_key, entry)| {
                        let protects_primary = match self.read_ahead {
                            ReadAhead::Paged(Some(_)) => {
                                primary_len.is_some_and(|len| ahead[..len].contains(*entry_key))
                            }
                            ReadAhead::Paged(None) => ahead
                                .first()
                                .is_some_and(|first| entry_key.same_raster(first)),
                            _ => false,
                        };
                        entry.ahead
                            && !entry.base
                            && matches!(entry.state, State::Reserved)
                            && !protects_primary
                    })
                    .map(|(key, _)| key.clone())
                    .collect();
                for speculative in speculative {
                    if Self::base_fits(needed, ledger) {
                        break;
                    }
                    self.retire(&speculative, ledger);
                }
            }
            if !Self::base_fits(needed, ledger) {
                continue;
            }
            let Some(lease) = ledger.reserve(key.bytes()) else {
                continue;
            };
            self.entries.insert(
                key,
                Entry {
                    base: true,
                    ..Entry::reserved(lease, true)
                },
            );
        }
        // Demand-first rail thumbnails: visible first, then render overscan.
        // R07.6 (Stable `pruneRenderFailures`): clear failure caps for pages that left
        // the active rail window so scrolling away and back retries them automatically.
        let active_rail_pages: std::collections::HashSet<u32> = rail_visible
            .iter()
            .chain(rail_overscan.iter())
            .map(|k| k.page)
            .collect();
        self.rail_failures
            .retain(|key, _| active_rail_pages.contains(&key.page));
        // Skip keys already satisfied by a larger committed bucket or capped at 3 failures.
        let mut rail_plan = Vec::with_capacity(rail_visible.len() + rail_overscan.len());
        let mut new_rail: Vec<(&TileKey, bool)> = Vec::new();
        for (key, is_overscan) in rail_visible
            .iter()
            .map(|k| (k, false))
            .chain(rail_overscan.iter().map(|k| (k, true)))
        {
            if self.thumbnail_failed(key) {
                continue;
            }
            if self.has_exact_or_larger_thumbnail(key) {
                continue;
            }
            rail_plan.push(key.clone());
            if !self.entries.contains_key(key) {
                new_rail.push((key, is_overscan));
            }
        }
        let base_gpu = self.pending_gpu(&self.base_plan);
        let reserve_rail = |bytes: u64, ledger: &mut Ledger| {
            if base_gpu > 0 && !Self::base_fits(bytes.saturating_add(base_gpu), ledger) {
                None
            } else {
                ledger.reserve(bytes)
            }
        };
        let mut shed_rail = false;
        for (index, &(key, is_overscan)) in new_rail.iter().enumerate() {
            let lease = match reserve_rail(key.bytes(), ledger) {
                Some(lease) => lease,
                None if !shed_rail && !is_overscan => {
                    shed_rail = true;
                    let needed: u64 = new_rail[index..]
                        .iter()
                        .filter(|(_, overscan)| !*overscan)
                        .map(|(key, _)| key.bytes().saturating_mul(2))
                        .sum();
                    self.shed(needed, &wanted, true, ledger);
                    match reserve_rail(key.bytes(), ledger) {
                        Some(lease) => lease,
                        None => {
                            self.counts.refused += 1;
                            continue;
                        }
                    }
                }
                None => {
                    if !is_overscan {
                        self.counts.refused += 1;
                    }
                    continue;
                }
            };
            self.entries.insert(
                key.clone(),
                Entry {
                    thumbnail: true,
                    ..Entry::reserved(lease, is_overscan)
                },
            );
        }
        let viewport_plan = wanted.clone();
        self.viewport_plan_len = wanted.len();
        let mut plan = wanted;
        plan.extend(rail_visible);
        self.plan = plan;
        self.rail_plan = rail_plan;
        // Old tiles stay only inside the reserve: keep room for one more view
        // of this size (combined CPU + GPU), and cap retained off-screen bytes
        // so large-RAM pools do not bloat idle RSS on ordinary documents, while
        // protecting active stand-ins needed for the current incomplete plan.
        let headroom_cpu: u64 = self.plan.iter().map(TileKey::bytes).sum();
        let headroom_combined = headroom_cpu.saturating_mul(2);
        let retained_target = ledger
            .share()
            .min(headroom_combined.saturating_mul(4).max(64 << 20));
        self.shed_to_target(
            headroom_combined,
            retained_target,
            &viewport_plan,
            true,
            ledger,
        );
        if matches!(self.read_ahead, ReadAhead::Paged(_)) {
            self.plan_paged_ahead(&viewport_plan, &ahead, primary_len, visible_gpu, ledger);
        } else if landing {
            self.admit_landing(
                &mut ahead,
                primary_len.unwrap_or(0),
                headroom_cpu,
                visible_gpu,
                ledger,
            );
        } else {
            let held = self
                .entries
                .iter()
                .filter(|(_, entry)| entry.ahead && !entry.thumbnail)
                .map(|(key, _)| key.bytes())
                .sum();
            let mut room = continuous_ahead_cap(headroom_cpu, ledger.policy()).saturating_sub(held);
            for key in &ahead {
                if self.entries.contains_key(key)
                    || key.bytes() > room
                    || ledger
                        .used()
                        .saturating_add(headroom_combined)
                        .saturating_add(base_gpu)
                        .saturating_add(key.bytes().saturating_mul(2))
                        > ledger.share()
                {
                    continue;
                }
                let Some(lease) = ledger.reserve(key.bytes()) else {
                    break;
                };
                room -= key.bytes();
                self.entries
                    .insert(key.clone(), Entry::reserved(lease, true));
            }
        }
        self.ahead = ahead;
    }

    // Reserve a whole landing or whole leading rows, and the optional
    // base, from the same CPU budget. Do not spend a draining lease early.
    fn admit_landing(
        &mut self,
        ahead: &mut Vec<TileKey>,
        n: usize,
        view: u64,
        mut gpu: u64,
        ledger: &mut Ledger,
    ) {
        let mut room = continuous_ahead_cap(view, ledger.policy());
        let mut selected = Vec::new();
        let visible_gpu = gpu;
        let mut admit = |group: &[TileKey], base: bool| {
            let bytes = group.iter().map(TileKey::bytes).sum::<u64>();
            if bytes > room {
                return false;
            }
            let mut extra = 0;
            let mut pending = 0;
            for key in group {
                let entry = self.entries.get(key);
                if entry.is_none() {
                    extra += key.bytes();
                }
                if entry.is_none_or(|e| e.lease.gpu() == 0) {
                    pending += key.bytes();
                }
            }
            let need = gpu + extra + pending;
            if !Self::base_fits(need, ledger) {
                self.blocked = Some(self.blocked.unwrap_or(u64::MAX).min(need - visible_gpu));
                return false;
            }
            room -= bytes;
            gpu += pending;
            for key in group {
                self.entries.entry(key.clone()).or_insert_with(|| Entry {
                    base,
                    ..Entry::reserved(ledger.reserve(key.bytes()).expect("group fits"), true)
                });
            }
            true
        };
        let (target, strips) = ahead.split_at(n);
        let exact = n > 0 && admit(target, false);
        if exact {
            selected.extend_from_slice(target);
        }
        let mut rows = strips.chunk_by(|a, b| a.page == b.page && a.rect[1] == b.rect[1]);
        let mut blocked = false;
        if !exact && let Some(first) = rows.next() {
            if admit(first, false) {
                selected.extend_from_slice(first);
            } else {
                blocked = true;
            }
        }
        self.before_base = selected.len();
        let mut rejected = Vec::new();
        for key in &self.base_plan {
            if !self.base_failures.contains(key) && !admit(std::slice::from_ref(key), true) {
                rejected.push(key.clone());
            }
        }
        for row in rows {
            if exact && target.contains(&row[0]) {
                continue;
            }
            if blocked || !admit(row, false) {
                break;
            }
            selected.extend_from_slice(row);
        }
        for key in ahead
            .iter()
            .filter(|key| !selected.contains(key))
            .chain(&rejected)
        {
            if self.held.contains(key) {
                continue;
            }
            if let Some(entry) = self.entries.get_mut(key) {
                (entry.ahead, entry.wanted) = (false, false);
                if matches!(entry.state, State::Decoding) {
                    self.abandon_decoding(key);
                } else if entry.painted == 0 {
                    self.retire(key, ledger);
                }
            }
        }
        *ahead = selected;
    }

    /// Paged mode: admit read-ahead whole-row atomically in strict direction
    /// order. The coming view is always one primary group when the window share
    /// allows it; underlays do not count against this cap, and behind/underlay
    /// entries give way instead of blocking the coming row.
    fn plan_paged_ahead(
        &mut self,
        viewport_plan: &[TileKey],
        ahead: &[TileKey],
        primary_len: Option<usize>,
        visible_gpu: u64,
        ledger: &mut Ledger,
    ) {
        let viewport_cpu: u64 = viewport_plan.iter().map(TileKey::bytes).sum();
        let ahead_views = ledger.policy().read_ahead_views();
        let ahead_cap_cpu = viewport_cpu
            .saturating_mul(ahead_views as u64)
            .saturating_add(viewport_cpu / 4);
        let mut groups: Vec<(Vec<&TileKey>, bool)> = Vec::new();
        if let Some(len) = primary_len {
            let len = len.min(ahead.len());
            if len > 0 {
                groups.push((ahead[..len].iter().collect(), true));
            }
            if len < ahead.len() {
                groups.push((ahead[len..].iter().collect(), false));
            }
        } else {
            for key in ahead {
                if let Some((group, _)) = groups.iter_mut().find(|(g, _)| g[0].same_raster(key)) {
                    group.push(key);
                } else {
                    let is_primary = groups.is_empty();
                    groups.push((vec![key], is_primary));
                }
            }
        }
        let pending_gpu = |tiles: &Self, keys: &[&TileKey]| -> u64 {
            keys.iter()
                .filter(|k| tiles.entries.get(**k).is_some_and(|e| e.lease.gpu() == 0))
                .map(|k| k.bytes())
                .sum()
        };
        let (mut admitted_cpu, mut admitted_gpu, mut admitted_groups) = (0u64, 0u64, 0usize);
        for (group, is_primary) in &groups {
            if admitted_groups >= ahead_views {
                break;
            }
            let is_primary = *is_primary;
            let group_cpu: u64 = group.iter().map(|k| k.bytes()).sum();
            if !is_primary && admitted_cpu.saturating_add(group_cpu) > ahead_cap_cpu {
                break;
            }
            let missing: Vec<&TileKey> = group
                .iter()
                .copied()
                .filter(|k| !self.entries.contains_key(*k))
                .collect();
            if !missing.is_empty() {
                let missing_combined = missing
                    .iter()
                    .map(|k| k.bytes())
                    .sum::<u64>()
                    .saturating_mul(2);
                let base_need = visible_gpu
                    .saturating_add(admitted_gpu)
                    .saturating_add(pending_gpu(self, group))
                    .saturating_add(missing_combined);
                let needed_now = |t: &Self| base_need.saturating_add(t.pending_gpu(&t.base_plan));
                if is_primary && !Self::base_fits(needed_now(self), ledger) {
                    for &key in groups
                        .iter()
                        .filter(|(_, primary)| !*primary)
                        .flat_map(|(keys, _)| keys.iter())
                    {
                        if !viewport_plan.contains(key)
                            && let Some(entry) = self.entries.get_mut(key)
                        {
                            entry.wanted = false;
                            entry.ahead = false;
                            if !matches!(entry.state, State::Decoding | State::CpuReady) {
                                self.retire(key, ledger);
                                self.counts.evicted += 1;
                            }
                        }
                    }
                    let needed = needed_now(self);
                    if !Self::base_fits(needed, ledger) {
                        self.shed(needed, viewport_plan, true, ledger);
                    }
                    if !Self::base_fits(needed_now(self), ledger) {
                        let drop_painted = self.all_ready(viewport_plan);
                        let bases: Vec<TileKey> = self
                            .entries
                            .iter()
                            .filter(|(_, e)| {
                                e.base
                                    && (matches!(e.state, State::Reserved)
                                        || (drop_painted
                                            && !matches!(
                                                e.state,
                                                State::Decoding | State::CpuReady
                                            )))
                            })
                            .map(|(k, _)| k.clone())
                            .collect();
                        for base_key in bases {
                            if Self::base_fits(needed_now(self), ledger) {
                                break;
                            }
                            self.retire(&base_key, ledger);
                            self.counts.evicted += 1;
                        }
                    }
                }
                let need = needed_now(self);
                if !Self::base_fits(need, ledger) {
                    self.ahead_deferred |=
                        is_primary && Self::fits_after(need, ledger, self.draining_bytes());
                    break;
                }
                for key in missing {
                    let lease = ledger.reserve(key.bytes()).expect("group fits");
                    self.entries
                        .insert(key.clone(), Entry::reserved(lease, true));
                }
            }
            admitted_cpu = admitted_cpu.saturating_add(group_cpu);
            admitted_gpu = admitted_gpu.saturating_add(pending_gpu(self, group));
            admitted_groups += 1;
        }
        for &key in groups[admitted_groups..]
            .iter()
            .flat_map(|(keys, _)| keys.iter())
        {
            if !viewport_plan.contains(key)
                && let Some(entry) = self.entries.get_mut(key)
            {
                entry.wanted = false;
                entry.ahead = false;
                if matches!(entry.state, State::Reserved) {
                    self.retire(key, ledger);
                }
            }
        }
    }

    /// Evicts retained tiles, off-screen and least recently painted first,
    /// until the combined CPU + GPU bytes they give back cover the `needed`
    /// bytes past `ledger.share()`.
    fn shed(
        &mut self,
        needed: u64,
        target_plan: &[TileKey],
        protect_stand_ins: bool,
        ledger: &mut Ledger,
    ) {
        self.shed_to_target(
            needed,
            ledger.share(),
            target_plan,
            protect_stand_ins,
            ledger,
        );
    }

    /// Evicts retained tiles until `ledger.used() + needed <= target_bytes`
    /// (counting both CPU and GPU bytes; V-R06). Unpainted tiles release their
    /// leases immediately; painted images wait for a frame without them. When
    /// `protect_stand_ins` is set, active stand-ins for `target_plan` are kept
    /// so zoom, rotation, edit, save and page-op transitions do not flash blank.
    fn shed_to_target(
        &mut self,
        needed: u64,
        target_bytes: u64,
        target_plan: &[TileKey],
        protect_stand_ins: bool,
        ledger: &mut Ledger,
    ) {
        let shortfall = ledger
            .used()
            .saturating_add(needed)
            .saturating_sub(target_bytes);
        if shortfall == 0 {
            return;
        }
        let mut coming = self
            .draining
            .iter()
            .map(|(_, lease, _)| lease_bytes(lease))
            .sum::<u64>();
        // R05.1: protect only the active stand-in group(s) actually painted for
        // each wanted raster (plus a whole-page base only when it is being
        // painted underneath a partial stand-in), so superseded intermediate
        // zoom rasters and unpainted bases shed immediately under budget pressure.
        let mut active_stand_in_groups: Vec<(u64, u32, StandInGroup<'_>)> = Vec::new();
        let mut seen_probes: Vec<&TileKey> = Vec::new();
        for wanted in target_plan {
            if seen_probes.iter().any(|probe| probe.same_raster(wanted)) {
                continue;
            }
            seen_probes.push(wanted);
            if let Some(group) = self.best_stand_in_group(wanted) {
                active_stand_in_groups.push((wanted.document, wanted.page, group));
                let page_keys: Vec<&TileKey> = target_plan
                    .iter()
                    .filter(|key| key.same_raster(wanted))
                    .collect();
                if !self.all_ready(page_keys.iter().copied())
                    && !self.group_covers_keys(wanted, group, &page_keys)
                    && let Some(base) = self.whole_page_base_group(wanted)
                    && base != group
                {
                    active_stand_in_groups.push((wanted.document, wanted.page, base));
                }
            }
        }
        let is_stand_in = |key: &TileKey, entry: &Entry<I>| {
            !entry.thumbnail
                && active_stand_in_groups.iter().any(|&(doc, page, group)| {
                    key.document == doc
                        && key.page == page
                        && (
                            key.revision.as_ref(),
                            key.appearance,
                            key.rotation,
                            key.scale,
                            key.raster,
                        ) == group
                })
        };
        let mut retained: Vec<(bool, bool, bool, u64, bool, TileKey)> = self
            .entries
            .iter()
            .filter(|(_, entry)| matches!(entry.state, State::Retained(_)))
            .filter_map(|(key, entry)| {
                let stand_in = is_stand_in(key, entry);
                if self.held.contains(key)
                    || self.base_plan.contains(key)
                    || (protect_stand_ins && stand_in)
                {
                    return None;
                }
                let same_active_scale = entry.thumbnail
                    || target_plan.iter().any(|wanted| {
                        key.revision == wanted.revision
                            && key.scale == wanted.scale
                            && key.rotation == wanted.rotation
                    });
                Some((
                    stand_in,
                    same_active_scale,
                    entry.wanted,
                    entry.painted,
                    false,
                    key.clone(),
                ))
            })
            .collect();
        retained.extend(
            self.disk_thumbnails
                .iter()
                .filter(|(_, entry)| !entry.wanted)
                .map(|(key, entry)| (false, true, false, entry.painted, true, key.clone())),
        );
        retained.sort_by_key(|(stand_in, same_active_scale, wanted, painted, _, _)| {
            (*stand_in, *same_active_scale, *wanted, *painted)
        });
        for (_, _, _, _, is_disk, key) in retained {
            if coming >= shortfall {
                break;
            }
            let lease = if is_disk {
                self.disk_thumbnails.get(&key).map(|e| &e.lease)
            } else {
                self.entries.get(&key).map(|e| &e.lease)
            };
            let release_bytes = lease.map_or(key.bytes(), lease_bytes);
            coming += release_bytes;
            if is_disk {
                let _ = self.retire_disk_thumbnail(&key, ledger);
            } else {
                let _ = self.retire(&key, ledger);
            }
            self.counts.evicted += 1;
        }
    }

    fn shed_bases_to_share(&mut self, needed: u64, anticipated: &[TileKey], ledger: &mut Ledger) {
        let shortfall = ledger
            .used()
            .saturating_add(needed)
            .saturating_sub(ledger.share())
            .max(
                ledger
                    .pool()
                    .total_used()
                    .saturating_add(needed)
                    .saturating_sub(ledger.policy().pool_bytes()),
            );
        let mut coming = self
            .draining
            .iter()
            .map(|(_, lease, _)| lease_bytes(lease))
            .sum::<u64>();
        if coming >= shortfall {
            return;
        }
        let mut candidates: Vec<_> = self
            .entries
            .iter()
            .filter(|(key, entry)| {
                !self.held.contains(*key)
                    && (entry.base || self.base_plan.contains(key))
                    && !matches!(entry.state, State::Decoding | State::CpuReady)
            })
            .map(|(key, entry)| (entry.wanted, entry.painted, key.clone()))
            .collect();
        candidates.sort_by_key(|(wanted, painted, _)| (*wanted, *painted));
        for (_, _, key) in candidates {
            if coming >= shortfall {
                break;
            }
            if let Some(entry) = self.entries.get(&key) {
                coming = coming.saturating_add(lease_bytes(&entry.lease));
                if anticipated.contains(&key) && entry.lease.gpu() == 0 {
                    coming = coming.saturating_add(key.bytes());
                }
            }
            self.retire(&key, ledger);
            self.counts.evicted += 1;
        }
    }

    /// Even during zoom grace (when no request plan changes), a base's first
    /// paint must fit after ordinary eviction; the actual GPU lease is still
    /// charged exactly once by painted().
    pub fn needs_base_paint(&self) -> bool {
        self.entries.values().any(|entry| {
            entry.base
                && entry.lease.gpu() == 0
                && matches!(
                    entry.state,
                    State::Retained(_) | State::Visible(_) | State::UploadPending(_)
                )
        })
    }

    fn anticipated_base_paints(&self, wanted: &[TileKey]) -> Vec<TileKey> {
        let mut anticipated = Vec::new();
        let mut seen = Vec::<&TileKey>::new();
        for probe in wanted {
            if seen.iter().any(|other| other.same_raster(probe)) {
                continue;
            }
            seen.push(probe);
            let keys: Vec<_> = wanted
                .iter()
                .filter(|key| key.same_raster(probe))
                .cloned()
                .collect();
            if let PageReveal::StandIns(images) = self.reveal_page(probe, &keys) {
                anticipated.extend(images.into_iter().filter_map(|(key, _)| {
                    self.entries
                        .get(key)
                        .filter(|entry| entry.base && entry.lease.gpu() == 0)
                        .map(|_| key.clone())
                }));
            }
        }
        anticipated
    }

    pub fn prepare_base_paint(&mut self, wanted: &[TileKey], ledger: &mut Ledger) {
        if !self.needs_base_paint() {
            return;
        }
        let anticipated = self.anticipated_base_paints(wanted);
        let gpu = anticipated.iter().map(TileKey::bytes).sum::<u64>();
        if gpu == 0 || Self::base_fits(gpu, ledger) {
            return;
        }
        let global_shortfall = ledger
            .pool()
            .total_used()
            .saturating_add(gpu)
            .saturating_sub(ledger.policy().pool_bytes());
        let target = ledger.share().min(
            ledger
                .used()
                .saturating_add(gpu)
                .saturating_sub(global_shortfall),
        );
        self.shed_to_target(gpu, target, wanted, true, ledger);
        self.shed_bases_to_share(gpu, &anticipated, ledger);
        // A draining texture is not available budget until a later frame.
        // Re-evaluate the chosen underlay after eviction (an older one can
        // become the next candidate), and decline only uncharged bases.
        loop {
            let pending = self.anticipated_base_paints(wanted);
            let bytes = pending.iter().map(TileKey::bytes).sum::<u64>();
            if bytes == 0 || Self::base_fits(bytes, ledger) {
                break;
            }
            let Some(key) = pending.last() else { break };
            self.retire(key, ledger);
            self.counts.evicted += 1;
        }
    }

    fn retire_disk_thumbnail(&mut self, key: &TileKey, ledger: &mut Ledger) -> Option<I> {
        let entry = self.disk_thumbnails.remove(key)?;
        if entry.lease.gpu() == 0 {
            ledger.release(entry.lease);
            Some(entry.image)
        } else {
            self.draining
                .push((Some(entry.image), entry.lease, self.frame));
            None
        }
    }

    fn retire(&mut self, key: &TileKey, ledger: &mut Ledger) -> Option<I> {
        let entry = self.entries.remove(key)?;
        match entry.state {
            State::UploadPending(image) | State::Visible(image) | State::Retained(image) => {
                if entry.lease.gpu() == 0 {
                    // Never painted by the renderer: no GPU reference exists,
                    // so release the CPU lease immediately.
                    ledger.release(entry.lease);
                    Some(image)
                } else {
                    self.draining.push((Some(image), entry.lease, self.frame));
                    None
                }
            }
            _ => {
                ledger.release(entry.lease);
                None
            }
        }
    }

    /// The next visible viewport tile request to send, if the policy allows one more
    /// wanted visible tile in flight. Abandoned tiles stay in `in_flight` with their
    /// memory leases charged until their reply arrives, without blocking visible work.
    pub fn next_visible_request(&mut self, generation: u64, ledger: &Ledger) -> Option<TileKey> {
        if self.visible_in_flight_len() >= ledger.policy().in_flight {
            return None;
        }
        let key = self.plan[..self.viewport_plan_len]
            .iter()
            .find(|key| {
                self.entries
                    .get(*key)
                    .is_some_and(|entry| matches!(entry.state, State::Reserved))
            })?
            .clone();
        self.entries.get_mut(&key).expect("found").state = State::Decoding;
        self.in_flight.push_back(InFlight {
            key: key.clone(),
            generation,
            base: false,
            abandoned_lease: None,
        });
        self.counts.requests += 1;
        Some(key)
    }

    /// The area around the tiles of `key`'s page that are still to be drawn
    /// for the same view, `[x, y, width, height]` from `key`'s corner. `None`
    /// for the last one and for thumbnails.
    pub fn unfinished_area(&self, key: &TileKey) -> Option<[i32; 4]> {
        let area = |keys: &[TileKey]| {
            let [mut left, mut top, width, height] = key.rect;
            let (mut right, mut bottom) = (left + width, top + height);
            for other in keys.iter().filter(|other| {
                other.same_raster(key)
                    && self.entries.get(*other).is_some_and(|entry| {
                        matches!(entry.state, State::Reserved | State::Decoding)
                    })
            }) {
                let [x, y, width, height] = other.rect;
                (left, top) = (left.min(x), top.min(y));
                (right, bottom) = (right.max(x + width), bottom.max(y + height));
            }
            [left, top, right - left, bottom - top]
        };
        let visible = &self.plan[..self.viewport_plan_len];
        let area = if visible.contains(key) {
            area(visible)
        } else if self.ahead.contains(key) {
            area(&self.ahead)
        } else {
            return None;
        };
        let [x, y, width, height] = area;
        (area != key.rect).then(|| {
            [
                x as i32 - key.rect[0] as i32,
                y as i32 - key.rect[1] as i32,
                width as i32,
                height as i32,
            ]
        })
    }

    /// The single optional whole-page request, after sharp tiles and visible text.
    pub fn next_base_request(&mut self, generation: u64) -> Option<TileKey> {
        if !self.in_flight.is_empty()
            || !self.rail_in_flight.is_empty()
            || !self.visible_work_done()
            || self.reserved_ahead(self.before_base).is_some()
        {
            return None;
        }
        let key = self
            .base_plan
            .iter()
            .find(|key| {
                self.entries
                    .get(*key)
                    .is_some_and(|entry| entry.base && matches!(entry.state, State::Reserved))
            })?
            .clone();
        self.entries.get_mut(&key).expect("found").state = State::Decoding;
        self.in_flight.push_back(InFlight {
            key: key.clone(),
            generation,
            base: true,
            abandoned_lease: None,
        });
        self.counts.requests += 1;
        Some(key)
    }

    pub fn defer_base(&mut self, generation: u64) {
        if let Some(position) = self.in_flight.iter().position(|slot| {
            slot.generation == generation && slot.base && slot.abandoned_lease.is_none()
        }) {
            let slot = self.in_flight.remove(position).expect("positioned");
            if let Some(entry) = self.entries.get_mut(&slot.key) {
                entry.state = State::Reserved;
            }
            self.counts.requests = self.counts.requests.saturating_sub(1);
        }
    }

    fn pending_gpu(&self, keys: &[TileKey]) -> u64 {
        keys.iter()
            .filter(|key| self.entries.get(*key).is_some_and(|e| e.lease.gpu() == 0))
            .map(TileKey::bytes)
            .sum()
    }

    pub fn base_plan(&self) -> &[TileKey] {
        &self.base_plan
    }

    pub fn is_base(&self, key: &TileKey) -> bool {
        self.entries.get(key).is_some_and(|entry| entry.base)
    }

    pub fn base_in_flight(&self) -> bool {
        self.in_flight.iter().any(|slot| slot.base)
    }

    fn base_fits(needed: u64, ledger: &Ledger) -> bool {
        Self::fits_after(needed, ledger, 0)
    }

    fn fits_after(needed: u64, ledger: &Ledger, released: u64) -> bool {
        let cost = |used: u64| used.saturating_sub(released).saturating_add(needed);
        cost(ledger.used()) <= ledger.share()
            && cost(ledger.pool().total_used()) <= ledger.policy().pool_bytes()
    }

    pub fn base_pending(&self) -> bool {
        self.base_in_flight()
            || self.base_plan.iter().any(|key| {
                self.entries
                    .get(key)
                    .is_some_and(|entry| entry.base && matches!(entry.state, State::Reserved))
            })
    }

    pub fn prediction(&self) -> bool {
        matches!(self.read_ahead, ReadAhead::Landing(_))
    }

    pub fn waiting_for_prediction(&self) -> bool {
        self.prediction() && self.first_unmet(&self.ahead).is_some()
    }

    pub fn can_retry_group(&self, ledger: &Ledger) -> bool {
        let fits = |need| Self::base_fits(self.pending_gpu(self.viewport_plan()) + need, ledger);
        // Paged admission can evict a previously admitted base to fit the coming spread.
        self.blocked.is_some_and(fits)
            || (!self.prediction()
                && self.base_plan.iter().any(|k| {
                    !self.entries.contains_key(k)
                        && !self.base_failures.contains(k)
                        && fits(2 * k.bytes())
                }))
    }

    pub fn base_failed(&mut self, generation: u64, cancelled: bool, ledger: &mut Ledger) {
        if let Some(slot) = self
            .in_flight
            .iter()
            .find(|slot| slot.generation == generation)
            && slot.base
            && slot.abandoned_lease.is_none()
            && !cancelled
            && self.base_plan.contains(&slot.key)
        {
            self.base_failures.insert(slot.key.clone());
        }
        self.deliver(generation, false, cancelled, ledger);
    }

    fn reserved_ahead(&self, limit: usize) -> Option<&TileKey> {
        self.ahead.iter().take(limit).find(|key| {
            self.entries
                .get(*key)
                .is_some_and(|entry| matches!(entry.state, State::Reserved))
        })
    }

    /// The next offscreen read-ahead viewport tile request to send, if the policy allows one more in flight.
    pub fn next_ahead_request(&mut self, generation: u64, ledger: &Ledger) -> Option<TileKey> {
        if self.in_flight.len() >= ledger.policy().in_flight
            || self.base_in_flight()
            || (self.prediction() && !ledger.pool().single_view())
        {
            return None;
        }
        let limit = if self.base_pending() {
            self.before_base
        } else {
            self.ahead.len()
        };
        let key = self.reserved_ahead(limit)?.clone();
        self.entries.get_mut(&key).expect("found").state = State::Decoding;
        self.in_flight.push_back(InFlight {
            key: key.clone(),
            generation,
            base: false,
            abandoned_lease: None,
        });
        self.counts.requests += 1;
        Some(key)
    }

    /// The next viewport tile request to send, if the policy allows one more in flight.
    /// Viewport tiles (visible, then read-ahead) stay isolated from the thumbnail lane.
    #[cfg(test)]
    pub fn next_request(&mut self, generation: u64, ledger: &Ledger) -> Option<TileKey> {
        self.next_visible_request(generation, ledger)
            .or_else(|| self.next_ahead_request(generation, ledger))
    }

    /// The next of the `priority` thumbnails, ahead of full-res viewport tiles.
    /// Respects `policy.thumbnail_in_flight`.
    pub fn next_priority_rail_request(
        &mut self,
        generation: u64,
        priority: &[TileKey],
        ledger: &Ledger,
    ) -> Option<TileKey> {
        if self.rail_in_flight.len() >= ledger.policy().thumbnail_in_flight.max(1) {
            return None;
        }
        self.start_thumbnail(generation, Some(priority))
    }

    fn start_thumbnail(
        &mut self,
        generation: u64,
        priority: Option<&[TileKey]>,
    ) -> Option<TileKey> {
        let key = priority
            .unwrap_or(&self.rail_plan)
            .iter()
            .find(|key| {
                self.entries
                    .get(*key)
                    .is_some_and(|entry| entry.thumbnail && matches!(entry.state, State::Reserved))
            })?
            .clone();
        self.entries.get_mut(&key).expect("found").state = State::Decoding;
        self.rail_in_flight
            .push_back((key.clone(), generation, Instant::now()));
        self.counts.requests += 1;
        self.counts.rail_requests += 1;
        Some(key)
    }

    /// The next thumbnail request for the separate rail lane (SB-T4):
    /// respects `policy.thumbnail_in_flight` (1/2/4 by tier), orders visible
    /// thumbnails before render overscan, and yields while visible viewport
    /// tiles are still waiting to be sent.
    pub fn next_rail_request(&mut self, generation: u64, ledger: &Ledger) -> Option<TileKey> {
        if self.rail_in_flight.len() >= ledger.policy().thumbnail_in_flight.max(1) {
            return None;
        }
        let viewport_waiting = self.plan.iter().any(|key| {
            self.entries
                .get(key)
                .is_some_and(|entry| !entry.thumbnail && matches!(entry.state, State::Reserved))
        });
        if viewport_waiting {
            return None;
        }
        self.start_thumbnail(generation, None)
    }

    /// Expires thumbnail renders that exceeded `THUMBNAIL_TIMEOUT` (30 s, SB-T4).
    /// Increments their failure counter and returns the expired generations.
    pub fn expire_timed_out_thumbnails(&mut self, now: Instant, ledger: &mut Ledger) -> Vec<u64> {
        let mut expired = Vec::new();
        let mut index = 0;
        while index < self.rail_in_flight.len() {
            if now.saturating_duration_since(self.rail_in_flight[index].2) >= THUMBNAIL_TIMEOUT {
                let (key, generation, _) = self.rail_in_flight.remove(index).expect("indexed");
                *self.rail_failures.entry(key.clone()).or_insert(0) = self
                    .rail_failures
                    .get(&key)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(1);
                let _ = self.retire(&key, ledger);
                expired.push(generation);
            } else {
                index += 1;
            }
        }
        expired
    }

    pub fn refused(&self, key: &TileKey) -> bool {
        self.refusal(key).is_some()
    }

    pub fn has_refusal_for_page(&self, page: u32) -> bool {
        self.refusals
            .get(&page)
            .is_some_and(|keys| !keys.is_empty())
    }

    /// Why the reader will not draw this raster of the page.
    pub fn refusal(&self, key: &TileKey) -> Option<&Error> {
        self.refusals
            .get(&key.page)?
            .iter()
            .find(|(old, _)| old.same_raster(key))
            .map(|(_, error)| error)
    }

    pub fn refuse(&mut self, key: TileKey, error: Error) {
        if !self.refused(&key) {
            self.refusals
                .entry(key.page)
                .or_default()
                .push((key, error));
            self.replan = true;
        }
    }

    /// Whether this page is shown, but a picture on it misses rows.
    pub fn damaged(&self, key: &TileKey) -> bool {
        self.damaged
            .get(&key.page)
            .is_some_and(|keys| keys.iter().any(|old| old.same_picture(key)))
    }

    pub fn note_damaged(&mut self, key: &TileKey) {
        if !self.damaged(key) {
            let keys = self.damaged.entry(key.page).or_default();
            keys.retain(|old| old.revision == key.revision);
            keys.push(key.clone());
        }
    }

    /// Refusal and Retry change demand even when the viewport has not moved.
    pub fn needs_plan(&self) -> bool {
        self.replan
    }

    /// Detaches a decoding viewport entry whose reader interest is being
    /// withdrawn, keeping its CPU lease charged on its in-flight slot until
    /// its reply or cancellation arrives so returning to `key` can dispatch a
    /// fresh decode immediately.
    fn abandon_decoding(&mut self, key: &TileKey) {
        let Some(slot) = self
            .in_flight
            .iter_mut()
            .find(|slot| slot.abandoned_lease.is_none() && slot.key == *key)
        else {
            return;
        };
        if let Some(entry) = self.entries.remove(key) {
            slot.abandoned_lease = Some(entry.lease);
        }
    }

    fn retire_in_flight(&mut self, slot: InFlight, ledger: &mut Ledger) {
        if let Some(lease) = slot.abandoned_lease {
            ledger.release(lease);
        } else {
            let _ = self.retire(&slot.key, ledger);
        }
    }

    /// Invalidates the current plan immediately on a page turn so stale
    /// replies cannot dispatch work for the previous row before the next
    /// `prepare()`, while preserving ready or in-flight tiles of `keep_pages`
    /// and rail thumbnails. Already-visible tiles keep their state until
    /// `plan_with_bases` commits the new row so a same-frame reversal back to
    /// a partly painted page preserves its sharp rows. Returns the keys the
    /// reader should keep active.
    pub fn invalidate_for_turn(
        &mut self,
        keep_pages: std::ops::RangeInclusive<u32>,
        ledger: &mut Ledger,
    ) -> Vec<TileKey> {
        self.replan = true;
        let mut retire_reserved = Vec::new();
        let mut abandon_decoding = Vec::new();
        let mut keep = Vec::new();
        for (key, entry) in &mut self.entries {
            if entry.thumbnail || keep_pages.contains(&key.page) {
                keep.push(key.clone());
                continue;
            }
            entry.wanted = false;
            entry.ahead = false;
            match entry.state {
                State::Reserved => retire_reserved.push(key.clone()),
                State::Decoding => abandon_decoding.push(key.clone()),
                State::CpuReady
                | State::UploadPending(_)
                | State::Visible(_)
                | State::Retained(_) => {}
            }
        }
        for key in retire_reserved {
            let _ = self.retire(&key, ledger);
        }
        for key in abandon_decoding {
            self.abandon_decoding(&key);
        }
        keep.retain(|key| !self.refused(key));
        keep
    }

    /// Explicit Retry affects only this page, including its rail preview.
    pub fn retry_page(&mut self, page: u32) {
        self.refusals.remove(&page);
        self.base_failures.retain(|key| key.page != page);
        self.replan = true;
    }

    pub fn retry_failed_thumbnail(&mut self, page: u32) {
        self.retry_page(page);
        self.rail_failures.retain(|key, _| key.page != page);
    }

    /// A permanent refusal is final on the first answer. Other failures keep
    /// the consecutive thumbnail failure limit (3 attempts, SB-T4).
    pub fn thumbnail_failed(&self, key: &TileKey) -> bool {
        self.refused(key)
            || self
                .rail_failures
                .get(key)
                .copied()
                .is_some_and(|count| count >= THUMBNAIL_MAX_ATTEMPTS)
    }

    pub fn still_wanted(&self, key: &TileKey) -> bool {
        self.entries.get(key).is_some_and(|entry| entry.wanted)
    }

    /// The view process replies in send order. A tile reply carries no
    /// page number, so only its queued request can identify that page.
    pub fn pending(&self, generation: u64) -> Option<&TileKey> {
        self.in_flight
            .iter()
            .find(|slot| slot.generation == generation)
            .map(|slot| &slot.key)
            .or_else(|| {
                self.rail_in_flight
                    .iter()
                    .find(|(_, sent, _)| *sent == generation)
                    .map(|(key, _, _)| key)
            })
    }

    /// Accounts for a cancelled tile request without charging a thumbnail failure attempt.
    pub fn cancelled(&mut self, generation: u64, ledger: &mut Ledger) -> Delivery {
        self.deliver(generation, false, true, ledger)
    }

    /// Accounts for a tile reply or a failure for `generation`. Every in-flight
    /// slot—including abandoned or unwanted work—retires only on its own reply,
    /// its own cancellation, or confirmed process loss (`lost_in_flight`), never
    /// by inferring completion order from local generation numbers.
    pub fn delivered(&mut self, generation: u64, ok: bool, ledger: &mut Ledger) -> Delivery {
        self.deliver(generation, ok, false, ledger)
    }

    fn deliver(
        &mut self,
        generation: u64,
        ok: bool,
        cancelled: bool,
        ledger: &mut Ledger,
    ) -> Delivery {
        if let Some(position) = self
            .in_flight
            .iter()
            .position(|slot| slot.generation == generation)
        {
            let slot = self.in_flight.remove(position).expect("positioned");
            if let Some(lease) = slot.abandoned_lease {
                self.counts.stale += u64::from(ok);
                ledger.release(lease);
                self.replan |= self.held_deferred || self.can_retry_group(ledger);
                if self.ahead_deferred
                    && self
                        .in_flight
                        .iter()
                        .all(|other| other.abandoned_lease.is_none())
                {
                    self.replan = true;
                }
                return Delivery::Stale;
            }
            let key = slot.key;
            let wanted = self.entries.get(&key).is_some_and(|entry| entry.wanted);
            if !ok || !wanted {
                self.counts.stale += u64::from(ok);
                let _ = self.retire(&key, ledger);
                self.replan |= self.held_deferred
                    || (cancelled && wanted && (slot.base || self.ahead.contains(&key)));
                return Delivery::Stale;
            }
            self.counts.delivered += 1;
            self.entries.get_mut(&key).expect("in flight").state = State::CpuReady;
            return Delivery::Ready(key);
        }
        let Some(position) = self
            .rail_in_flight
            .iter()
            .position(|(_, sent, _)| *sent == generation)
        else {
            return Delivery::Unexpected;
        };
        let (key, _, _) = self.rail_in_flight.remove(position).expect("positioned");
        let wanted = self.entries.get(&key).is_some_and(|entry| entry.wanted);
        if !ok {
            if wanted && !cancelled {
                let attempts = self.rail_failures.entry(key.clone()).or_insert(0);
                *attempts = attempts.saturating_add(1);
            }
            let _ = self.retire(&key, ledger);
            return Delivery::Stale;
        }
        self.rail_failures.remove(&key);
        if !wanted {
            self.counts.stale += 1;
            let _ = self.retire(&key, ledger);
            return Delivery::Stale;
        }
        self.counts.delivered += 1;
        self.entries.get_mut(&key).expect("rail in flight").state = State::CpuReady;
        Delivery::Ready(key)
    }

    /// The view process ended: no reply will come for anything in flight.
    pub fn lost_in_flight(&mut self, ledger: &mut Ledger) {
        let had = !self.in_flight.is_empty() || !self.rail_in_flight.is_empty();
        let mut released_abandoned = false;
        while let Some(slot) = self.in_flight.pop_front() {
            released_abandoned |= slot.abandoned_lease.is_some();
            self.retire_in_flight(slot, ledger);
        }
        if released_abandoned && self.ahead_deferred {
            self.replan = true;
        }
        while let Some((key, _, _)) = self.rail_in_flight.pop_front() {
            self.retire(&key, ledger);
        }
        self.replan |= had && self.held_deferred;
    }

    /// A delivered raster could not be converted into an uploadable image.
    /// Its request has already left the queue; retire the CPU-ready lease.
    pub fn discard_ready(&mut self, key: &TileKey, ledger: &mut Ledger) {
        if self
            .entries
            .get(key)
            .is_some_and(|entry| matches!(entry.state, State::CpuReady))
        {
            let _ = self.retire(key, ledger);
        }
    }

    /// Attaches the presentation image made from a ready engine tile, retiring
    /// any same-key disk thumbnail now superseded by lossless pixels.
    pub fn uploaded(&mut self, key: &TileKey, image: I, ledger: &mut Ledger) {
        if let Some(entry) = self.entries.get_mut(key)
            && matches!(entry.state, State::CpuReady)
        {
            let base = entry.base;
            entry.state = if base {
                State::Retained(image)
            } else {
                State::UploadPending(image)
            };
            let _ = self.retire_disk_thumbnail(key, ledger);
            if base {
                // The current optional picture is ready. Superseded optional
                // pictures for this visible page no longer need their lease.
                let stale: Vec<_> = self
                    .entries
                    .iter()
                    .filter(|(old, entry)| {
                        *old != key
                            && old.document == key.document
                            && old.page == key.page
                            && entry.base
                            && !entry.wanted
                            && matches!(
                                entry.state,
                                State::Retained(_) | State::Visible(_) | State::UploadPending(_)
                            )
                    })
                    .map(|(old, _)| old.clone())
                    .collect();
                for old in stale {
                    self.retire(&old, ledger);
                }
            }
        }
    }

    /// Image preparation failed after the optional reply. Retire its CPU charge
    /// and stop retrying it until the view moves or retries explicitly.
    pub fn discard_base_ready(&mut self, key: &TileKey, ledger: &mut Ledger) -> bool {
        if !self
            .entries
            .get(key)
            .is_some_and(|entry| entry.base && matches!(entry.state, State::CpuReady))
        {
            return false;
        }
        if self.base_plan.contains(key) {
            self.base_failures.insert(key.clone());
        }
        self.retire(key, ledger);
        true
    }

    /// Reuse only a single matching raster that covers every visible tile.
    pub fn covered_picture<'a>(
        &'a self,
        probe: &TileKey,
        keys: &[TileKey],
    ) -> Vec<(&'a TileKey, &'a I)> {
        if let Some(group) = self.best_stand_in_group(probe)
            && group.0 == probe.revision.as_ref()
            && group.1 == probe.appearance
            && group.2 == probe.rotation
            && self.group_covers_keys(probe, group, &keys.iter().collect::<Vec<_>>())
        {
            return self.group_tiles(probe.document, probe.page, group);
        }
        self.whole_page_stand_in(probe).into_iter().collect()
    }

    pub fn cached_page(&self, key: &TileKey) -> Option<&I> {
        self.disk_thumbnails.get(key).map(|entry| &entry.image)
    }

    /// Leave rail demand alone. Only displace unused pictures for viewport loads.
    pub fn preview_slot(&mut self, loading: usize, ledger: &mut Ledger) -> bool {
        if self.disk_thumbnails.len() + loading < 4 {
            return true;
        }
        if self.disk_thumbnails.len() + loading == 4
            && let Some(key) = self
                .disk_thumbnails
                .iter()
                .filter(|(_, e)| !e.wanted && !e.visible)
                .min_by_key(|(_, e)| e.painted)
                .map(|(key, _)| key.clone())
        {
            self.retire_disk_thumbnail(&key, ledger);
            return true;
        }
        false
    }

    /// Inserts a pre-decoded thumbnail from the on-disk preview cache directly
    /// into the thumbnail cache under the ledger share (D44). Returns `false`
    /// if a larger/equal thumbnail is already present or the ledger is full.
    pub fn insert_cached_thumbnail(&mut self, key: TileKey, image: I, ledger: &mut Ledger) -> bool {
        if self.has_exact_or_larger_thumbnail(&key) {
            return false;
        }
        let Some(lease) = ledger.reserve(key.bytes()) else {
            return false;
        };
        let frame = self.frame;
        self.disk_thumbnails.insert(
            key,
            DiskThumbnail {
                image,
                lease,
                wanted: true,
                visible: false,
                painted: frame,
            },
        );
        true
    }

    /// The lossless engine image to paint for a wanted key, if it has one.
    pub fn image(&self, key: &TileKey) -> Option<&I> {
        match &self.entries.get(key)?.state {
            State::UploadPending(image) | State::Visible(image) | State::Retained(image) => {
                Some(image)
            }
            _ => None,
        }
    }

    /// Live CPU bytes split between page tiles and rail thumbnails.
    pub fn memory_breakdown(&self) -> TileMemoryBreakdown {
        let mut out = TileMemoryBreakdown::default();
        for entry in self.entries.values() {
            if entry.thumbnail {
                out.thumbnail_cpu_bytes += entry.lease.cpu();
            } else {
                out.page_cpu_bytes += entry.lease.cpu();
            }
        }
        for entry in self.disk_thumbnails.values() {
            out.thumbnail_cpu_bytes += entry.lease.cpu();
        }
        out
    }

    fn larger_committed_thumbnail_key(&self, demand: &TileKey) -> Option<&TileKey> {
        let engine = self.entries.iter().filter_map(|(existing, entry)| {
            ((entry.thumbnail || existing.rect == [0, 0, existing.raster.0, existing.raster.1])
                && matches!(
                    entry.state,
                    State::UploadPending(_) | State::Visible(_) | State::Retained(_)
                )
                && existing.same_picture(demand)
                && thumbnail_fits(existing.raster.0, demand.raster.0))
            .then_some(((existing.raster.0, true, entry.painted), existing))
        });
        let disk = self.disk_thumbnails.iter().filter_map(|(existing, entry)| {
            (existing.same_picture(demand) && thumbnail_fits(existing.raster.0, demand.raster.0))
                .then_some(((existing.raster.0, false, entry.painted), existing))
        });
        engine
            .chain(disk)
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, existing)| existing)
    }

    /// Whether `demand` is already satisfied by an exact or larger committed
    /// thumbnail bucket for the same `(document, revision, appearance, page, rotation)`
    /// (`isCommittedDemandSatisfied`, SB-T4).
    pub fn has_exact_or_larger_thumbnail(&self, demand: &TileKey) -> bool {
        self.image(demand).is_some()
            || self.disk_thumbnails.contains_key(demand)
            || self.larger_committed_thumbnail_key(demand).is_some()
    }

    /// Best thumbnail image to paint for `demand` without blanking (SB-T7):
    /// exact match first, then a larger committed bucket of the same revision
    /// and appearance, then the newest retained thumbnail stand-in for the same
    /// `(document, page)` across Save, page-op reopens, and annotation edits.
    pub fn thumbnail_image<'a>(&'a self, demand: &'a TileKey) -> Option<(&'a TileKey, &'a I)> {
        if let Some((key, entry)) = self.entries.get_key_value(demand)
            && let State::UploadPending(image) | State::Visible(image) | State::Retained(image) =
                &entry.state
        {
            return Some((key, image));
        }
        if let Some((key, entry)) = self.disk_thumbnails.get_key_value(demand) {
            return Some((key, &entry.image));
        }
        if let Some(holder) = self.larger_committed_thumbnail_key(demand) {
            if let Some((key, entry)) = self.entries.get_key_value(holder)
                && let State::UploadPending(image) | State::Visible(image) | State::Retained(image) =
                    &entry.state
            {
                return Some((key, image));
            }
            if let Some((key, entry)) = self.disk_thumbnails.get_key_value(holder) {
                return Some((key, &entry.image));
            }
        }
        let engine = self.entries.iter().filter_map(|(key, entry)| {
            if !entry.thumbnail
                || key.document != demand.document
                || key.page != demand.page
                || key.rotation != demand.rotation
            {
                return None;
            }
            let image = match &entry.state {
                State::UploadPending(image) | State::Visible(image) | State::Retained(image) => {
                    image
                }
                _ => return None,
            };
            let rank = (
                key.revision == demand.revision,
                key.appearance == demand.appearance,
                true,
                key.raster.0,
                entry.painted,
            );
            Some((rank, (key, image)))
        });
        let disk = self.disk_thumbnails.iter().filter_map(|(key, entry)| {
            if key.document != demand.document
                || key.page != demand.page
                || key.rotation != demand.rotation
            {
                return None;
            }
            let rank = (
                key.revision == demand.revision,
                key.appearance == demand.appearance,
                false,
                key.raster.0,
                entry.painted,
            );
            Some((rank, (key, &entry.image)))
        });
        engine
            .chain(disk)
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, pair)| pair)
    }

    /// Best already-committed exact whole-page non-thumbnail raster for
    /// `(document, revision, appearance, page, rotation)` regardless of raster bucket width, so
    /// Scan Cleanup can show Original immediately on open without borrowing thumbnails or stale
    /// appearances.
    pub fn whole_page_stand_in<'a>(&'a self, probe: &'a TileKey) -> Option<(&'a TileKey, &'a I)> {
        self.entries
            .iter()
            .filter_map(|(key, entry)| {
                if entry.thumbnail
                    || key.document != probe.document
                    || key.revision != probe.revision
                    || key.appearance != probe.appearance
                    || key.page != probe.page
                    || key.rotation != probe.rotation
                    || key.rect != [0, 0, key.raster.0, key.raster.1]
                {
                    return None;
                }
                let image = match &entry.state {
                    State::UploadPending(image)
                    | State::Visible(image)
                    | State::Retained(image) => image,
                    _ => return None,
                };
                Some(((key.raster.0, entry.painted), (key, image)))
            })
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, pair)| pair)
    }

    /// Whether every key in `keys` (non-empty) has an image ready to paint
    /// (D33 complete reveal).
    pub fn all_ready<'a>(&self, keys: impl IntoIterator<Item = &'a TileKey>) -> bool {
        let mut count = 0usize;
        for key in keys {
            count += 1;
            if self.image(key).is_none() {
                return false;
            }
        }
        count > 0
    }

    pub fn first_unmet<'a>(&self, visible: &'a [TileKey]) -> Option<&'a TileKey> {
        visible
            .iter()
            .find(|key| self.image(key).is_none() && !self.refused(key))
    }

    pub fn visible_work_done(&self) -> bool {
        self.plan[..self.viewport_plan_len]
            .iter()
            .all(|key| self.image(key).is_some())
    }

    /// Whether the whole view can be painted sharp, whatever the page list still lacks.
    pub fn viewport_ready(&self) -> bool {
        self.all_ready(&self.plan[..self.viewport_plan_len])
    }

    /// Whether `key` is currently tracked as a sidebar/rail thumbnail entry.
    pub fn is_thumbnail(&self, key: &TileKey) -> bool {
        self.entries.get(key).map_or_else(
            || self.disk_thumbnails.contains_key(key),
            |entry| entry.thumbnail,
        )
    }

    /// Whether this exact page raster (`probe`) was already painted sharp on
    /// screen in the current or immediately preceding frame (D44). Unpainted
    /// read-ahead tiles (`painted == 0`) and retained tiles from earlier visits
    /// (`painted + 1 < frame`) do not qualify, preventing patchwork reveals.
    pub fn has_painted_same_raster(&self, probe: &TileKey) -> bool {
        self.entries.iter().any(|(key, entry)| {
            !entry.thumbnail
                && !entry.base
                && key.same_raster(probe)
                && matches!(entry.state, State::Visible(_))
                && entry.painted > 0
                && entry.painted.saturating_add(1) >= self.frame
        })
    }

    /// Whether tile row `row_y` of `probe`'s exact raster in `page_keys` can be
    /// shown now: every visible tile on that row is ready, and either every
    /// visible tile of the raster is ready or this exact raster is already
    /// painted sharp on screen (D33 / D44).
    pub fn row_can_be_shown<'a>(
        &self,
        probe: &TileKey,
        page_keys: impl IntoIterator<Item = &'a TileKey>,
        row_y: u32,
    ) -> bool {
        let mut total = 0usize;
        let mut all_ready = true;
        let mut row_tiles = 0usize;
        for key in page_keys {
            total += 1;
            let ready = self.image(key).is_some();
            if !ready {
                all_ready = false;
            }
            if key.rect[1] == row_y {
                row_tiles += 1;
                if !ready {
                    return false;
                }
            }
        }
        total > 0 && row_tiles > 0 && (all_ready || self.has_painted_same_raster(probe))
    }

    /// Whether `key` is a visible tile in the current viewport plan whose row
    /// can now be shown by [`Self::reveal_page`]. Shared with the upload wake
    /// path so completing a revealable row wakes paint once without waking for
    /// individual tiles or a first partly-drawn page.
    pub fn row_can_be_shown_in_plan(&self, key: &TileKey) -> bool {
        let visible = &self.plan[..self.viewport_plan_len];
        if !visible.contains(key) {
            return false;
        }
        self.row_can_be_shown(
            key,
            visible.iter().filter(|planned| planned.same_raster(key)),
            key.rect[1],
        )
    }

    fn summarize_page_keys(&self, probe: Option<&TileKey>, page_keys: &[TileKey]) -> PageReadiness {
        let mut all_ready = !page_keys.is_empty();
        let mut inline_rows = [(0u32, false); INLINE_READINESS_ROWS];
        let mut inline_len = 0usize;
        let mut overflow_rows: Vec<(u32, bool)> = Vec::new();
        let mut has_painted_same_raster = false;
        let frame = self.frame;
        for key in page_keys {
            let entry = self.entries.get(key);
            let is_ready = entry.is_some_and(|entry| {
                matches!(
                    entry.state,
                    State::UploadPending(_) | State::Visible(_) | State::Retained(_)
                )
            });
            if !is_ready {
                all_ready = false;
            } else if !has_painted_same_raster
                && let (Some(probe), Some(entry)) = (probe, entry)
                && !entry.thumbnail
                && !entry.base
                && matches!(entry.state, State::Visible(_))
                && entry.painted > 0
                && entry.painted.saturating_add(1) >= frame
                && key.same_raster(probe)
            {
                has_painted_same_raster = true;
            }
            let y = key.rect[1];
            if let Some((_, all)) = inline_rows[..inline_len]
                .iter_mut()
                .chain(overflow_rows.iter_mut())
                .find(|(row, _)| *row == y)
            {
                *all &= is_ready;
            } else if inline_len < INLINE_READINESS_ROWS {
                inline_rows[inline_len] = (y, is_ready);
                inline_len += 1;
            } else {
                overflow_rows.push((y, is_ready));
            }
        }
        let ready_rows = inline_rows[..inline_len]
            .iter()
            .chain(overflow_rows.iter())
            .filter(|(_, ready)| *ready)
            .count();
        PageReadiness {
            all_ready,
            ready_rows,
            has_painted_same_raster,
            has_recent_page_paint: has_painted_same_raster,
            has_stand_in_candidate: false,
            inline_rows,
            inline_len,
            overflow_rows,
        }
    }

    /// Computes one readiness summary per visible page for the current frame.
    ///
    /// Pass 1 inspects each visible page's `page_keys` once to record per-row
    /// readiness, `all_ready`, `ready_rows`, and whether any visible exact tile
    /// is already painted sharp on screen. Pass 2 runs at most one scan over
    /// `self.entries` for the entire frame (and only when at least one visible
    /// page is incomplete and not yet known to be painted sharp) to collect
    /// recent-paint, same-raster-paint, and stand-in-candidate flags for all
    /// such pages at once.
    pub fn summarize_frame(
        &self,
        pages: &[Option<(&TileKey, &[TileKey])>],
    ) -> Vec<Option<PageReadiness>> {
        let mut summaries: Vec<Option<PageReadiness>> = Vec::with_capacity(pages.len());
        let mut incomplete: Vec<usize> = Vec::new();
        let mut min_page = u32::MAX;
        let mut max_page = 0u32;
        for (idx, item) in pages.iter().enumerate() {
            let Some((probe, page_keys)) = item else {
                summaries.push(None);
                continue;
            };
            let summary = self.summarize_page_keys(Some(probe), page_keys);
            if !summary.all_ready && !summary.has_painted_same_raster {
                incomplete.push(idx);
                min_page = min_page.min(probe.page);
                max_page = max_page.max(probe.page);
            }
            summaries.push(Some(summary));
        }
        if !incomplete.is_empty() {
            let frame = self.frame;
            for (key, entry) in &self.entries {
                if entry.thumbnail || key.page < min_page || key.page > max_page {
                    continue;
                }
                let is_visible = matches!(entry.state, State::Visible(_));
                let is_ready_state = is_visible
                    || matches!(entry.state, State::Retained(_) | State::UploadPending(_));
                if !is_ready_state {
                    continue;
                }
                let is_recent =
                    !entry.base && entry.painted > 0 && entry.painted.saturating_add(1) >= frame;
                for &idx in &incomplete {
                    let Some((probe, _)) = pages[idx] else {
                        continue;
                    };
                    if key.document != probe.document || key.page != probe.page {
                        continue;
                    }
                    let summary = summaries[idx].as_mut().expect("incomplete summary");
                    let same_raster = key.same_raster(probe);
                    if is_recent {
                        summary.has_recent_page_paint = true;
                        if is_visible && same_raster {
                            summary.has_painted_same_raster = true;
                        }
                    }
                    if !same_raster || entry.base {
                        summary.has_stand_in_candidate = true;
                    }
                }
            }
        }
        summaries
    }

    /// Returns `(all_ready, ready_rows)` for `page_keys` in one pass: whether
    /// `page_keys` is non-empty with every tile ready, and how many distinct
    /// tile rows have every visible tile ready.
    #[cfg(test)]
    pub fn page_ready_summary(&self, page_keys: &[TileKey]) -> (bool, usize) {
        let summary = self.summarize_page_keys(None, page_keys);
        (summary.all_ready, summary.ready_rows)
    }

    /// Which images to paint for one visible page raster `probe` covering
    /// `page_keys`, using a [`PageReadiness`] already computed for this frame.
    pub fn reveal_page_with_summary<'a>(
        &'a self,
        probe: &'a TileKey,
        page_keys: &'a [TileKey],
        summary: &PageReadiness,
    ) -> PageReveal<'a, I> {
        if summary.all_ready {
            let sharp = page_keys
                .iter()
                .filter_map(|key| self.image(key).map(|image| (key, image)))
                .collect();
            return PageReveal::Complete(sharp);
        }
        // D44: once sharp tiles of this exact page raster are already painted
        // on screen, scrolling newly exposed tile rows into the viewport keeps
        // the already-visible sharp tiles instead of flashing the page back to
        // a softer preview or blank paper shell, and reveals each newly exposed
        // row as soon as every visible tile in that row is ready (avoiding both
        // horizontal patchwork and starving finished rows behind later rows on
        // low-memory hosts without read-ahead).
        if summary.has_recent_page_paint && summary.has_painted_same_raster {
            let frame = self.frame;
            let ready_sharp: Vec<_> = page_keys
                .iter()
                .filter_map(|key| {
                    let entry = self.entries.get(key)?;
                    let image = match &entry.state {
                        State::UploadPending(image)
                        | State::Visible(image)
                        | State::Retained(image) => image,
                        _ => return None,
                    };
                    let recently_visible = !entry.thumbnail
                        && matches!(entry.state, State::Visible(_))
                        && entry.painted > 0
                        && entry.painted.saturating_add(1) >= frame;
                    (recently_visible || summary.row_ready(key.rect[1])).then_some((key, image))
                })
                .collect();
            if !ready_sharp.is_empty() {
                return PageReveal::Complete(ready_sharp);
            }
        }
        if !summary.has_stand_in_candidate {
            return PageReveal::Shell;
        }
        let best = summary
            .has_recent_page_paint
            .then(|| self.best_stand_in_group(probe))
            .flatten();
        let Some(best) = best else {
            let Some(group) = self.whole_page_base_group(probe) else {
                return PageReveal::Shell;
            };
            let images = self.group_tiles(probe.document, probe.page, group);
            // Prefer one full picture over a stack of same-raster old patches.
            if let Some(&whole) = images
                .iter()
                .find(|(key, _)| key.rect == [0, 0, key.raster.0, key.raster.1])
            {
                return PageReveal::StandIns(vec![whole]);
            }
            return PageReveal::StandIns(images);
        };
        let refs: Vec<&TileKey> = page_keys.iter().collect();
        let mut stand_ins = Vec::new();
        if !self.group_covers_keys(probe, best, &refs)
            && let Some(base) = self.whole_page_base_group(probe)
            && base != best
        {
            let same_raster = base
                == (
                    probe.revision.as_ref(),
                    probe.appearance,
                    probe.rotation,
                    probe.scale,
                    probe.raster,
                );
            stand_ins.extend(
                self.group_tiles(probe.document, probe.page, base)
                    .into_iter()
                    .filter(|(key, _)| !same_raster || self.is_base(key)),
            );
        }
        stand_ins.extend(self.group_tiles(probe.document, probe.page, best));
        if stand_ins.is_empty() {
            PageReveal::Shell
        } else {
            PageReveal::StandIns(stand_ins)
        }
    }

    /// Which images to paint for one visible page raster `probe` covering
    /// `page_keys` (D33 complete reveal): never a sidebar thumbnail (D31/R09).
    pub fn reveal_page<'a>(
        &'a self,
        probe: &'a TileKey,
        page_keys: &'a [TileKey],
    ) -> PageReveal<'a, I> {
        let summaries = self.summarize_frame(&[Some((probe, page_keys))]);
        let summary = summaries[0].as_ref().expect("single page summary");
        self.reveal_page_with_summary(probe, page_keys, summary)
    }

    fn group_rects(&self, document: u64, page: u32, group: StandInGroup<'_>) -> Vec<[u32; 4]> {
        let (rev, app, rot, scale, raster) = group;
        self.entries
            .iter()
            .filter_map(|(key, entry)| {
                (!entry.thumbnail
                    && matches!(
                        entry.state,
                        State::Retained(_) | State::Visible(_) | State::UploadPending(_)
                    )
                    && key.document == document
                    && key.page == page
                    && key.revision.as_ref() == rev
                    && key.appearance == app
                    && key.rotation == rot
                    && key.scale == scale
                    && key.raster == raster)
                    .then_some(key.rect)
            })
            .collect()
    }

    fn group_tiles<'a>(
        &'a self,
        document: u64,
        page: u32,
        group: StandInGroup<'_>,
    ) -> Vec<(&'a TileKey, &'a I)> {
        let (rev, app, rot, scale, raster) = group;
        let mut images: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(key, entry)| {
                if entry.thumbnail {
                    return None;
                }
                let (State::Retained(image) | State::Visible(image) | State::UploadPending(image)) =
                    &entry.state
                else {
                    return None;
                };
                (key.document == document
                    && key.page == page
                    && key.revision.as_ref() == rev
                    && key.appearance == app
                    && key.rotation == rot
                    && key.scale == scale
                    && key.raster == raster)
                    .then_some((key, image))
            })
            .collect();
        images.sort_by_key(|(key, _)| !self.is_base(key));
        images
    }

    fn group_covers_whole_page(&self, document: u64, page: u32, group: StandInGroup<'_>) -> bool {
        let (rw, rh) = group.4;
        if rw == 0 || rh == 0 {
            return false;
        }
        let rects = self.group_rects(document, page, group);
        rects_cover_box(&rects, [0, 0, u64::from(rw), u64::from(rh)])
    }

    fn group_covers_keys(
        &self,
        probe: &TileKey,
        group: StandInGroup<'_>,
        page_keys: &[&TileKey],
    ) -> bool {
        if page_keys.is_empty() {
            return true;
        }
        let delta_rot = (360 + probe.rotation - group.2) % 360;
        let rects = self.group_rects(probe.document, probe.page, group);
        if rects.is_empty() {
            return false;
        }
        let mut rotated_raster = (0u32, 0u32);
        let rotated_rects: Vec<[u32; 4]> = rects
            .into_iter()
            .map(|rect| {
                let (r, raster) = rotate_rect(rect, group.4, delta_rot);
                rotated_raster = raster;
                r
            })
            .collect();
        let (rw, rh) = rotated_raster;
        if rw == 0 || rh == 0 {
            return false;
        }
        if rects_cover_box(&rotated_rects, [0, 0, u64::from(rw), u64::from(rh)]) {
            return true;
        }
        let mut vx0 = u32::MAX;
        let mut vy0 = u32::MAX;
        let mut vx1 = 0u32;
        let mut vy1 = 0u32;
        for key in page_keys {
            vx0 = vx0.min(key.rect[0]);
            vy0 = vy0.min(key.rect[1]);
            vx1 = vx1.max(key.rect[0].saturating_add(key.rect[2]));
            vy1 = vy1.max(key.rect[1].saturating_add(key.rect[3]));
        }
        if vx0 >= vx1 || vy0 >= vy1 {
            return true;
        }
        let pw = u64::from(probe.raster.0.max(1));
        let ph = u64::from(probe.raster.1.max(1));
        let rw64 = u64::from(rw);
        let rh64 = u64::from(rh);
        let nx0 = (u64::from(vx0) * rw64) / pw;
        let ny0 = (u64::from(vy0) * rh64) / ph;
        let nx1 = (u64::from(vx1) * rw64)
            .div_ceil(pw)
            .min(rw64)
            .max((nx0 + 1).min(rw64));
        let ny1 = (u64::from(vy1) * rh64)
            .div_ceil(ph)
            .min(rh64)
            .max((ny0 + 1).min(rh64));
        rects_cover_box(&rotated_rects, [nx0, ny0, nx1, ny1])
    }

    /// Best complete whole-page prior raster group for `page`, preferring
    /// matching revision, rotation and appearance, and falling back to an older
    /// whole-page base when a partial zoomed-in stand-in spans an edit, turn or
    /// appearance switch so the page never shows a partial patch on white paper.
    fn whole_page_base_group<'a>(&'a self, page: &TileKey) -> Option<StandInGroup<'a>> {
        type BaseRank = (bool, bool, bool, u64, u64);
        let mut candidates: Vec<(StandInGroup<'a>, BaseRank)> = Vec::new();
        for (key, entry) in &self.entries {
            if entry.thumbnail
                || !matches!(
                    entry.state,
                    State::Retained(_) | State::Visible(_) | State::UploadPending(_)
                )
                || key.document != page.document
                || key.page != page.page
                || (key.same_raster(page) && !entry.base)
            {
                continue;
            }
            let group: StandInGroup<'a> = (
                key.revision.as_ref(),
                key.appearance,
                key.rotation,
                key.scale,
                key.raster,
            );
            let area = u64::from(key.raster.0).saturating_mul(u64::from(key.raster.1));
            let rank: BaseRank = (
                key.revision == page.revision,
                key.rotation == page.rotation,
                key.appearance == page.appearance,
                area,
                entry.painted,
            );
            if let Some(existing) = candidates.iter_mut().find(|(g, _)| *g == group) {
                existing.1.4 = existing.1.4.max(entry.painted);
            } else {
                candidates.push((group, rank));
            }
        }
        candidates
            .into_iter()
            .filter(|(group, _)| self.group_covers_whole_page(page.document, page.page, *group))
            .max_by_key(|(_, rank)| *rank)
            .map(|(group, _)| group)
    }

    /// Selects the single winning prior raster group for `page` (highest paint
    /// frame, then matching revision/rotation/appearance, then largest raster
    /// area). Shared by [`Self::stand_ins`] and [`Self::shed_to_target`] so
    /// eviction protects only the group actually displayed (R05.1).
    fn best_stand_in_group<'a>(&'a self, page: &TileKey) -> Option<StandInGroup<'a>> {
        type Rank = (u64, bool, bool, bool, u64);
        let mut best_group: Option<(StandInGroup<'a>, Rank)> = None;
        for (key, entry) in &self.entries {
            if entry.thumbnail
                || entry.base
                || !matches!(
                    entry.state,
                    State::Retained(_) | State::Visible(_) | State::UploadPending(_)
                )
                || key.document != page.document
                || key.page != page.page
                || key.same_raster(page)
            {
                continue;
            }
            let group: StandInGroup<'a> = (
                key.revision.as_ref(),
                key.appearance,
                key.rotation,
                key.scale,
                key.raster,
            );
            let area = u64::from(key.raster.0).saturating_mul(u64::from(key.raster.1));
            let rank = (
                entry.painted,
                key.revision == page.revision,
                key.rotation == page.rotation,
                key.appearance == page.appearance,
                area,
            );
            if best_group
                .as_ref()
                .is_none_or(|(_, best_rank)| rank > *best_rank)
            {
                best_group = Some((group, rank));
            }
        }
        best_group.map(|(group, _)| group)
    }

    /// Painted tiles of the same `(document, page)` from a prior scale,
    /// rotation, appearance, or adopted revision (V-R07, V-R08, ED-14, D33).
    /// Returns only the single best prior raster group so multiple generations
    /// never stack on top of each other. Excludes sidebar thumbnails (D31/R09).
    #[cfg(test)]
    pub fn stand_ins<'a>(
        &'a self,
        page: &'a TileKey,
    ) -> impl Iterator<Item = (&'a TileKey, &'a I)> {
        let chosen = self.best_stand_in_group(page);
        let tiles = match chosen {
            Some(group) => self.group_tiles(page.document, page.page, group),
            None => Vec::new(),
        };
        tiles.into_iter()
    }

    /// Snapshots painted non-thumbnail tiles covering pages currently in `plan`
    /// plus immediate neighbours (read-ahead / retained pages within ±2 pages)
    /// so a split or moved tab—even when narrowing exposes the next page—paints
    /// real content on Frame 1 without waiting for a round-trip to the engine.
    pub fn snapshot_visible_tiles(&self) -> Vec<(TileKey, &I)> {
        let mut nearby_pages = std::collections::HashSet::new();
        for key in &self.plan[..self.viewport_plan_len] {
            let start = key.page.saturating_sub(2).max(1);
            let end = key.page.saturating_add(2);
            for p in start..=end {
                nearby_pages.insert(p);
            }
        }
        let mut out = Vec::new();
        let mut covered_pages = std::collections::HashSet::new();
        for key in &self.plan[..self.viewport_plan_len] {
            if let Some(entry) = self.entries.get(key)
                && !entry.thumbnail
                && let State::Visible(image) | State::UploadPending(image) | State::Retained(image) =
                    &entry.state
            {
                out.push((key.clone(), image));
                covered_pages.insert(key.page);
            }
        }
        for (key, entry) in &self.entries {
            if entry.thumbnail
                || entry.base
                || !nearby_pages.contains(&key.page)
                || covered_pages.contains(&key.page)
            {
                continue;
            }
            if let State::Visible(image) | State::UploadPending(image) | State::Retained(image) =
                &entry.state
            {
                out.push((key.clone(), image));
            }
        }
        out
    }

    /// Seeds cloned painted tiles from an existing pane into this fresh cache
    /// so Frame 1 of a split or moved tab paints immediately (either as exact
    /// tiles when the scale matches, or as scaled stand-ins while sharp tiles
    /// decode). Each tile gets its own CPU lease and charges GPU on first paint.
    pub fn seed_stand_ins(
        &mut self,
        stand_ins: Vec<(TileKey, I)>,
        new_document: u64,
        ledger: &mut Ledger,
    ) -> usize {
        self.frame = self.frame.max(1);
        let frame = self.frame;
        let mut seeded = 0;
        for (mut key, image) in stand_ins {
            key.document = new_document;
            if self.entries.contains_key(&key) {
                continue;
            }
            let Some(lease) = ledger.reserve(key.bytes()) else {
                continue;
            };
            let _ = self.retire_disk_thumbnail(&key, ledger);
            self.entries.insert(
                key,
                Entry {
                    state: State::UploadPending(image),
                    lease,
                    wanted: false,
                    ahead: false,
                    thumbnail: false,
                    base: false,
                    painted: frame,
                },
            );
            seeded += 1;
        }
        seeded
    }

    /// Adopts painted viewport tiles from a closed/reopened `previous` cache
    /// into this new document cache as `Retained` stand-ins (V-R07, ED-14, D33).
    ///
    /// D33 identity rule: when `moved` is `Some(map)`, a page's tiles are
    /// carried ONLY when `PageMap::map` proves page identity (`Some(new_idx)`).
    /// Deleted pages (where `map` returns `None`, even though `locate` would
    /// return a neighbor) and newly inserted pages get no stand-in.
    ///
    /// Unadopted painted tiles stay in the returned `previous` cache's draining
    /// queue so the caller can drop their GPU images safely after the next frame.
    pub fn adopt_stand_ins(
        &mut self,
        mut previous: Self,
        new_document: u64,
        moved: Option<&crate::history::pages::PageMap>,
        new_page_count: usize,
        ledger: &mut Ledger,
    ) -> Self {
        previous.lost_in_flight(ledger);
        self.frame = self.frame.max(previous.frame).max(1);
        let keys: Vec<TileKey> = previous.entries.keys().cloned().collect();
        for key in keys {
            let can_adopt = previous.entries.get(&key).is_some_and(|entry| {
                matches!(
                    entry.state,
                    State::Visible(_) | State::Retained(_) | State::UploadPending(_)
                )
            });
            let mapped_page = if !can_adopt || key.page == 0 {
                None
            } else if let Some(map) = moved {
                map.map(key.page - 1)
                    .map(|idx| idx + 1)
                    .filter(|&p| (p as usize) <= new_page_count)
            } else if (key.page as usize) <= new_page_count {
                Some(key.page)
            } else {
                None
            };
            let Some(new_page) = mapped_page else {
                let _ = previous.retire(&key, ledger);
                continue;
            };
            let Some(entry) = previous.entries.remove(&key) else {
                continue;
            };
            let image = match entry.state {
                State::Visible(image) | State::Retained(image) | State::UploadPending(image) => {
                    image
                }
                _ => {
                    ledger.release(entry.lease);
                    continue;
                }
            };
            let mut adopted_key = key;
            adopted_key.document = new_document;
            adopted_key.page = new_page;
            let _ = self.retire_disk_thumbnail(&adopted_key, ledger);
            if let Some(replaced) = self.entries.insert(
                adopted_key,
                Entry {
                    state: State::Retained(image),
                    lease: entry.lease,
                    wanted: false,
                    ahead: false,
                    thumbnail: entry.thumbnail,
                    base: entry.base,
                    painted: entry.painted,
                },
            ) {
                match replaced.state {
                    State::UploadPending(img) | State::Visible(img) | State::Retained(img)
                        if replaced.lease.gpu() > 0 =>
                    {
                        previous
                            .draining
                            .push((Some(img), replaced.lease, previous.frame));
                    }
                    _ => ledger.release(replaced.lease),
                }
            }
        }
        let disk_keys: Vec<TileKey> = previous.disk_thumbnails.keys().cloned().collect();
        for key in disk_keys {
            let mapped_page = if key.page == 0 {
                None
            } else if let Some(map) = moved {
                map.map(key.page - 1)
                    .map(|idx| idx + 1)
                    .filter(|&p| (p as usize) <= new_page_count)
            } else if (key.page as usize) <= new_page_count {
                Some(key.page)
            } else {
                None
            };
            let Some(new_page) = mapped_page else {
                let _ = previous.retire_disk_thumbnail(&key, ledger);
                continue;
            };
            let Some(entry) = previous.disk_thumbnails.remove(&key) else {
                continue;
            };
            let mut adopted_key = key;
            adopted_key.document = new_document;
            adopted_key.page = new_page;
            if self.image(&adopted_key).is_some() {
                if entry.lease.gpu() > 0 {
                    previous
                        .draining
                        .push((Some(entry.image), entry.lease, previous.frame));
                } else {
                    ledger.release(entry.lease);
                }
                continue;
            }
            if let Some(replaced) = self.disk_thumbnails.insert(
                adopted_key,
                DiskThumbnail {
                    image: entry.image,
                    lease: entry.lease,
                    wanted: false,
                    visible: false,
                    painted: entry.painted,
                },
            ) {
                if replaced.lease.gpu() > 0 {
                    previous
                        .draining
                        .push((Some(replaced.image), replaced.lease, previous.frame));
                } else {
                    ledger.release(replaced.lease);
                }
            }
        }
        previous.plan.clear();
        previous.viewport_plan_len = 0;
        previous.rail_plan.clear();
        previous.ahead.clear();
        previous.base_plan.clear();
        previous.base_failures.clear();
        previous
    }

    /// Records that `key` was painted in the current frame. The first paint
    /// charges its GPU copy even if the tile transitioned through `Retained`
    /// (for example after leaving the plan before first paint or via stand-in
    /// adoption) while its GPU charge was still zero. True for that first paint.
    pub fn painted(&mut self, key: &TileKey, ledger: &mut Ledger) -> bool {
        let frame = self.frame;
        if let Some(entry) = self.entries.get_mut(key)
            && matches!(
                entry.state,
                State::UploadPending(_) | State::Visible(_) | State::Retained(_)
            )
        {
            entry.painted = frame;
            let first = entry.lease.gpu() == 0;
            if first {
                ledger.charge_gpu(&mut entry.lease, key.bytes());
            }
            entry.state = match std::mem::replace(&mut entry.state, State::Reserved) {
                State::UploadPending(image) => {
                    if entry.wanted {
                        State::Visible(image)
                    } else {
                        State::Retained(image)
                    }
                }
                State::Retained(image) if entry.wanted => State::Visible(image),
                state => state,
            };
            return first;
        }
        if let Some(entry) = self.disk_thumbnails.get_mut(key) {
            entry.painted = frame;
            let first = entry.lease.gpu() == 0;
            if first {
                ledger.charge_gpu(&mut entry.lease, key.bytes());
            }
            entry.visible = entry.wanted;
            return first;
        }
        false
    }

    /// Ends a painted frame. Tiles retired before the previous frame are no
    /// longer referenced by the renderer: their images drop and their
    /// leases go back. Returns the images to drop from the window.
    pub fn frame_painted(&mut self, ledger: &mut Ledger) -> Vec<I> {
        self.frame += 1;
        let frame = self.frame;
        let mut dropped = Vec::new();
        let mut released = false;
        let mut index = 0;
        while index < self.draining.len() {
            if self.draining[index].2 + 1 < frame {
                let (image, lease, _) = self.draining.swap_remove(index);
                ledger.release(lease);
                released = true;
                dropped.extend(image);
            } else {
                index += 1;
            }
        }
        if released && (self.ahead_deferred || self.held_deferred) {
            self.replan = true;
        }
        dropped
    }

    /// Retires retained stand-in tiles once the view is at rest: any retained
    /// tile from an older revision or scale, plus any retained tile on a page
    /// whose active raster has a different rotation or appearance. Stand-ins
    /// stay alive while any decode is pending, and same-revision/same-scale
    /// retained tiles for adjacent pages remain cached for scrolling.
    pub fn retire_other_scales(&mut self, ledger: &mut Ledger) -> usize {
        if self.plan.is_empty() || !self.at_rest() {
            return 0;
        }
        let active_viewport: Vec<&TileKey> = self.plan[..self.viewport_plan_len]
            .iter()
            .chain(&self.ahead)
            .collect();
        if active_viewport.is_empty() {
            return 0;
        }
        let mut kept_bases: Vec<(u64, u32, StandInGroup<'_>)> = Vec::new();
        let mut seen_visible: Vec<&TileKey> = Vec::new();
        for active in &self.plan[..self.viewport_plan_len] {
            if seen_visible.iter().any(|probe| probe.same_raster(active)) {
                continue;
            }
            seen_visible.push(active);
            let active_group: StandInGroup<'_> = (
                active.revision.as_ref(),
                active.appearance,
                active.rotation,
                active.scale,
                active.raster,
            );
            if !self.group_covers_whole_page(active.document, active.page, active_group)
                && let Some(base) = self.whole_page_base_group(active)
            {
                kept_bases.push((active.document, active.page, base));
            }
        }
        let stale: Vec<TileKey> = self
            .entries
            .iter()
            .filter(|(key, entry)| {
                if self.held.contains(*key)
                    || entry.wanted
                    || entry.thumbnail
                    || !matches!(entry.state, State::Retained(_))
                {
                    return false;
                }
                let group: StandInGroup<'_> = (
                    key.revision.as_ref(),
                    key.appearance,
                    key.rotation,
                    key.scale,
                    key.raster,
                );
                if kept_bases.iter().any(|&(doc, page, base)| {
                    key.document == doc && key.page == page && base == group
                }) {
                    return false;
                }
                // A dedicated full-page underlay can share the newly complete
                // sharp raster's scale but have a different rectangle. It is
                // no longer needed when the current sharp tiles cover that page.
                if entry.base {
                    let sharp: Vec<_> = self.plan[..self.viewport_plan_len]
                        .iter()
                        .filter(|active| active.same_raster(key))
                        .map(|active| active.rect)
                        .collect();
                    if rects_cover_box(
                        &sharp,
                        [0, 0, u64::from(key.raster.0), u64::from(key.raster.1)],
                    ) {
                        return true;
                    }
                }
                let active_matches_page = active_viewport
                    .iter()
                    .any(|active| active.page == key.page && !active.same_raster(key));
                if active_matches_page {
                    return true;
                }
                !active_viewport.iter().any(|active| {
                    key.revision == active.revision
                        && key.scale == active.scale
                        && key.rotation == active.rotation
                })
            })
            .map(|(key, _)| key.clone())
            .collect();
        let count = stale.len();
        for key in stale {
            self.retire(&key, ledger);
            self.counts.evicted += 1;
        }
        count
    }

    /// Retires every tile, for closing the document. Requests in flight are
    /// released too, after the caller withdraws this view from the reader.
    pub fn close(&mut self, ledger: &mut Ledger) {
        self.held.clear();
        self.lost_in_flight(ledger);
        let keys: Vec<TileKey> = self.entries.keys().cloned().collect();
        for key in keys {
            self.retire(&key, ledger);
        }
        let disk_keys: Vec<TileKey> = self.disk_thumbnails.keys().cloned().collect();
        for key in disk_keys {
            self.retire_disk_thumbnail(&key, ledger);
        }
        self.plan.clear();
        self.viewport_plan_len = 0;
        self.rail_plan.clear();
        self.rail_failures.clear();
        self.refusals.clear();
        self.damaged.clear();
        self.replan = false;
        self.ahead_deferred = false;
        self.blocked = None;
        self.held_deferred = false;
        self.ahead.clear();
        self.base_plan.clear();
        self.base_failures.clear();
    }

    /// Every wanted tile is painted and nothing is in flight or waiting.
    /// A wanted tile the ledger could not reserve yet is not at rest.
    pub fn at_rest(&self) -> bool {
        if self.held_deferred {
            return false;
        }
        self.in_flight.iter().all(|slot| {
            slot.abandoned_lease.is_none()
                && self
                    .entries
                    .get(&slot.key)
                    .is_some_and(|entry| entry.ahead && entry.wanted)
        }) && self.rail_in_flight.iter().all(|(key, _, _)| {
            self.entries
                .get(key)
                .is_some_and(|entry| entry.ahead && entry.wanted)
        }) && self.plan[..self.viewport_plan_len].iter().all(|key| {
            self.entries
                .get(key)
                .is_some_and(|entry| matches!(entry.state, State::Visible(_)))
        }) && self.plan[self.viewport_plan_len..].iter().all(|key| {
            self.entries
                .get(key)
                .is_some_and(|entry| matches!(entry.state, State::Visible(_)))
                || self.has_exact_or_larger_thumbnail(key)
                || self.thumbnail_failed(key)
        })
    }

    /// Requests in flight for visible viewport tiles the view currently wants.
    pub fn visible_in_flight_len(&self) -> usize {
        self.in_flight
            .iter()
            .filter(|slot| {
                slot.abandoned_lease.is_none()
                    && self
                        .entries
                        .get(&slot.key)
                        .is_some_and(|entry| entry.wanted && !entry.ahead)
            })
            .count()
    }

    /// Requests in flight for tiles the view needs now, read-ahead and rail overscan aside.
    pub fn wanted_in_flight(&self) -> usize {
        self.visible_in_flight_len()
            + self
                .rail_in_flight
                .iter()
                .filter(|(key, _, _)| {
                    self.entries
                        .get(key)
                        .is_some_and(|entry| entry.wanted && !entry.ahead)
                })
                .count()
    }

    pub fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    pub fn has_in_flight_outside(&self, keep: &[TileKey]) -> bool {
        self.in_flight
            .iter()
            .any(|s| s.abandoned_lease.is_none() && !keep.contains(&s.key))
    }

    #[cfg(test)]
    pub fn in_flight_entries(&self) -> Vec<(TileKey, u64)> {
        self.in_flight
            .iter()
            .map(|slot| (slot.key.clone(), slot.generation))
            .collect()
    }

    pub fn rail_in_flight_len(&self) -> usize {
        self.rail_in_flight.len()
    }

    /// How many entries are in each state, wanted or not, for diagnostics.
    pub fn state_counts(&self) -> String {
        let mut counts = std::collections::BTreeMap::new();
        for entry in self.entries.values() {
            let name = match entry.state {
                State::Reserved => "reserved",
                State::Decoding => "decoding",
                State::CpuReady => "cpu-ready",
                State::UploadPending(_) => "upload-pending",
                State::Visible(_) => "visible",
                State::Retained(_) => "retained",
            };
            *counts
                .entry(format!(
                    "{name}{}",
                    if entry.wanted { "+wanted" } else { "" }
                ))
                .or_insert(0) += 1;
        }
        format!("{counts:?}")
    }

    /// Wanted tiles whose image was made but never painted (G08).
    pub fn undrawn(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.wanted && matches!(entry.state, State::UploadPending(_)))
            .count()
    }

    /// Retires every tile not awaiting a reply, so the next plan requests
    /// it again and makes a fresh image (G08 recovery). Requests in flight
    /// keep their slots: their replies are still owed.
    pub fn discard_settled(&mut self, ledger: &mut Ledger) -> Vec<I> {
        let keys: Vec<TileKey> = self
            .entries
            .iter()
            .filter(|(k, e)| !self.held.contains(*k) && !matches!(e.state, State::Decoding))
            .map(|(k, _)| k.clone())
            .collect();
        let mut immediate = Vec::new();
        for key in keys {
            immediate.extend(self.retire(&key, ledger));
        }
        let disk_keys: Vec<TileKey> = self.disk_thumbnails.keys().cloned().collect();
        for key in disk_keys {
            immediate.extend(self.retire_disk_thumbnail(&key, ledger));
        }
        immediate
    }

    /// The tiles currently in the visible viewport plan (excluding rail thumbnails).
    pub fn viewport_plan(&self) -> &[TileKey] {
        &self.plan[..self.viewport_plan_len]
    }

    /// Releases every tile not needed to paint the current visible viewport
    /// (`plan[..viewport_plan_len]` plus any active stand-in group when a visible
    /// page is not yet complete), dropping off-screen tiles, thumbnails, and draining leases.
    /// A page borrowed by another visible surface still owns its lease.
    pub fn release_non_visible(
        &mut self,
        ledger: &mut Ledger,
        borrowed: impl Fn(&I) -> bool,
    ) -> Vec<I> {
        let vp = &self.plan[..self.viewport_plan_len];
        let mut keep: std::collections::HashSet<TileKey> =
            vp.iter().chain(&self.held).cloned().collect();
        let mut unready_pages = std::collections::HashSet::new();
        let mut seen: Vec<&TileKey> = Vec::new();
        for probe in vp {
            if seen.iter().any(|s| s.same_raster(probe)) {
                continue;
            }
            seen.push(probe);
            let page_keys: Vec<&TileKey> = vp.iter().filter(|k| k.same_raster(probe)).collect();
            if self.all_ready(page_keys.iter().copied()) {
                continue;
            }
            unready_pages.insert(probe.page);
            let best = self.best_stand_in_group(probe);
            let need_base = best.is_none_or(|g| !self.group_covers_keys(probe, g, &page_keys));
            let base = need_base
                .then(|| self.whole_page_base_group(probe))
                .flatten();
            for group in [best, base].into_iter().flatten() {
                keep.extend(
                    self.group_tiles(probe.document, probe.page, group)
                        .into_iter()
                        .map(|(k, _)| k.clone()),
                );
            }
        }
        let retire: Vec<_> = self
            .entries
            .iter()
            .filter(|(k, e)| {
                !keep.contains(*k)
                    && match &e.state {
                        State::Decoding => false,
                        State::UploadPending(image)
                        | State::Retained(image)
                        | State::Visible(image) => !borrowed(image),
                        _ => true,
                    }
            })
            .map(|(k, _)| k.clone())
            .collect();
        let mut dropped = Vec::new();
        for key in retire {
            dropped.extend(self.retire(&key, ledger));
            self.counts.evicted += 1;
        }
        for key in self.disk_thumbnails.keys().cloned().collect::<Vec<_>>() {
            dropped.extend(self.retire_disk_thumbnail(&key, ledger));
            self.counts.evicted += 1;
        }
        self.plan.truncate(self.viewport_plan_len);
        self.rail_plan.clear();
        self.ahead.clear();
        self.base_plan.retain(|k| unready_pages.contains(&k.page));
        self.base_failures.clear();
        for (key, entry) in &mut self.entries {
            entry.wanted = self.plan.contains(key) || self.base_plan.contains(key);
        }
        dropped.extend(
            self.draining
                .extract_if(.., |(img, _, _)| !img.as_ref().is_some_and(&borrowed))
                .filter_map(|(img, lease, _)| {
                    ledger.release(lease);
                    img
                }),
        );
        dropped
    }

    /// A view that is not on screen gives back every settled tile and its
    /// lease at once: the renderer holds none of its images. Requests in
    /// flight keep their slots. Returns the images to let go.
    pub fn release_hidden(&mut self, ledger: &mut Ledger) -> Vec<I> {
        self.held.clear();
        let mut dropped = self.discard_settled(ledger);
        self.plan.clear();
        self.viewport_plan_len = 0;
        self.rail_plan.clear();
        self.ahead.clear();
        self.base_plan.clear();
        self.base_failures.clear();
        // An owed reply retires on arrival instead of being kept.
        for entry in self.entries.values_mut() {
            entry.wanted = false;
        }
        dropped.extend(self.draining.drain(..).filter_map(|(image, lease, _)| {
            ledger.release(lease);
            image
        }));
        dropped
    }

    /// Wanted keys that could not be reserved.
    pub fn missing(&self) -> usize {
        self.plan[..self.viewport_plan_len]
            .iter()
            .filter(|key| !self.entries.contains_key(*key))
            .count()
            + self.plan[self.viewport_plan_len..]
                .iter()
                .filter(|key| {
                    !self.entries.contains_key(*key)
                        && !self.has_exact_or_larger_thumbnail(key)
                        && !self.thumbnail_failed(key)
                })
                .count()
    }

    pub fn len(&self) -> usize {
        self.entries.len() + self.disk_thumbnails.len()
    }

    pub fn draining(&self) -> usize {
        self.draining.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Policy;

    const PADDED_512_BYTES: u64 = 514 * 514 * 4;

    fn key(document: u64, page: u32, scale: f64, x: u32) -> TileKey {
        TileKey {
            document,
            revision: "r1".into(),
            appearance: 0,
            page,
            rotation: 0,
            scale: scale.to_bits(),
            raster: (1536, 2048),
            rect: [x, 0, 512, 512],
        }
    }

    #[test]
    fn a_failed_image_preparation_retires_the_cpu_ready_lease() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let tile = key(1, 1, 1.0, 0);
        tiles.plan(vec![tile.clone()], &mut ledger);
        assert_eq!(tiles.next_request(1, &ledger), Some(tile.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(tile.clone())
        );
        tiles.discard_ready(&tile, &mut ledger);
        assert!(ledger.is_empty());
        assert_eq!(tiles.missing(), 1);
        tiles.plan(vec![tile.clone()], &mut ledger);
        assert_eq!(tiles.next_request(2, &ledger), Some(tile));
    }

    #[test]
    fn tile_reservation_counts_the_repeated_edge_border() {
        let tile = key(1, 1, 1.0, 0);
        assert_eq!(tile.bytes(), 514 * 514 * 4);
    }

    #[test]
    fn newly_entering_neighbour_never_reveals_old_partial_scale() {
        for painted_before in [false, true] {
            let mut ledger = ledger();
            let mut tiles = Tiles::<u32>::default();
            let old = key(1, 2, 4.0, 0);
            let page1 = key(1, 1, 4.0, 0);
            if painted_before {
                tiles.plan(vec![old.clone()], &mut ledger);
                settle(&mut tiles, &mut ledger, 1);
            } else {
                tiles.plan_ahead(vec![page1.clone()], vec![old.clone()], &mut ledger);
                while let Some(k) = tiles.next_request(1, &ledger) {
                    assert_eq!(
                        tiles.delivered(1, true, &mut ledger),
                        Delivery::Ready(k.clone())
                    );
                    tiles.uploaded(&k, 10, &mut ledger);
                }
            }
            tiles.plan(vec![page1.clone()], &mut ledger);
            settle(&mut tiles, &mut ledger, 2);
            paint(&mut tiles, &mut ledger);
            assert!(tiles.image(&old).is_some());
            let target = vec![key(1, 2, 1.0, 0), key(1, 2, 1.0, 512)];
            assert_eq!(
                tiles.reveal_page(&target[0], &target),
                PageReveal::Shell,
                "entering during zoom grace"
            );
            tiles.plan(target.clone(), &mut ledger);
            assert_eq!(
                tiles.reveal_page(&target[0], &target),
                PageReveal::Shell,
                "entering after plan"
            );
            let first = tiles.next_visible_request(3, &ledger).unwrap();
            assert_eq!(
                tiles.delivered(3, true, &mut ledger),
                Delivery::Ready(first.clone())
            );
            tiles.uploaded(&first, 30, &mut ledger);
            assert_eq!(tiles.reveal_page(&target[0], &target), PageReveal::Shell);
            settle(&mut tiles, &mut ledger, 4);
            assert!(
                matches!(tiles.reveal_page(&target[0],&target),PageReveal::Complete(ref images) if images.len()==2)
            );
        }
    }
    #[test]
    fn entering_neighbour_uses_one_complete_old_picture_not_patchwork() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let partial = key(1, 2, 4.0, 0);
        let whole = TileKey {
            raster: (400, 600),
            rect: [0, 0, 400, 600],
            scale: 0.5_f64.to_bits(),
            ..partial.clone()
        };
        tiles.plan(vec![whole.clone()], &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        tiles.plan(vec![partial.clone()], &mut ledger);
        settle(&mut tiles, &mut ledger, 2);
        let target = vec![key(1, 2, 1.0, 0), key(1, 2, 1.0, 512)];
        let PageReveal::StandIns(active) = tiles.reveal_page(&target[0], &target) else {
            panic!("currently visible page still has existing composite")
        };
        assert!(active.iter().any(|(k, _)| **k == partial));
        tiles.plan(vec![key(1, 1, 1.0, 0)], &mut ledger);
        settle(&mut tiles, &mut ledger, 3);
        paint(&mut tiles, &mut ledger);
        let PageReveal::StandIns(images) = tiles.reveal_page(&target[0], &target) else {
            panic!("a complete prior raster is available")
        };
        assert_eq!(
            images.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            vec![&whole]
        );
    }
    #[test]
    fn entering_neighbour_with_only_whole_base_uses_it() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let page1 = key(1, 1, 1.0, 0);
        let base = TileKey {
            raster: (400, 600),
            rect: [0, 0, 400, 600],
            ..key(1, 2, 0.5, 0)
        };
        tiles.plan_with_bases(
            vec![page1],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(2), Some(base.clone()));
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(base.clone())
        );
        tiles.uploaded(&base, 20, &mut ledger);
        let target = vec![key(1, 2, 1.0, 0), key(1, 2, 1.0, 512)];
        let PageReveal::StandIns(images) = tiles.reveal_page(&target[0], &target) else {
            panic!("base-only entrant must use complete base")
        };
        assert_eq!(
            images.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            vec![&base]
        );
        tiles.prepare_base_paint(&target, &mut ledger);
        tiles.painted(&base, &mut ledger);
        assert!(ledger.used() <= ledger.share());
        assert!(ledger.pool().total_used() <= ledger.policy().pool_bytes());
    }
    #[test]
    fn stale_exact_scale_neighbour_stays_shell_until_complete() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let first = key(1, 2, 1.0, 0);
        tiles.plan(vec![first.clone()], &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        tiles.plan(vec![key(1, 1, 1.0, 0)], &mut ledger);
        settle(&mut tiles, &mut ledger, 2);
        paint(&mut tiles, &mut ledger);
        let target = vec![first, key(1, 2, 1.0, 512)];
        tiles.plan(target.clone(), &mut ledger);
        assert!(!tiles.has_painted_same_raster(&target[0]));
        assert_eq!(tiles.reveal_page(&target[0], &target), PageReveal::Shell);
    }

    fn ledger() -> Ledger {
        Ledger::new(Policy::CONSTRAINED)
    }

    /// Requests and delivers every wanted tile and rail thumbnail, then paints two frames.
    fn settle(tiles: &mut Tiles<u32>, ledger: &mut Ledger, generation: u64) {
        let mut seq = generation * 100;
        while let Some(key) = tiles.next_request(seq, ledger) {
            assert_eq!(
                tiles.delivered(seq, true, ledger),
                Delivery::Ready(key.clone())
            );
            tiles.uploaded(&key, 0, ledger);
            seq += 1;
        }
        while let Some(key) = tiles.next_rail_request(seq, ledger) {
            assert_eq!(
                tiles.delivered(seq, true, ledger),
                Delivery::Ready(key.clone())
            );
            tiles.uploaded(&key, 0, ledger);
            seq += 1;
        }
        paint(tiles, ledger);
    }

    fn paint(tiles: &mut Tiles<u32>, ledger: &mut Ledger) {
        let plan = tiles.plan.clone();
        for key in &plan {
            tiles.painted(key, ledger);
        }
        tiles.frame_painted(ledger);
    }

    #[test]
    fn grid_covers_the_visible_part_nearest_the_centre_first() {
        let tiles = grid(1000, 700, [100, -50, 900, 600], 512);
        assert_eq!(
            tiles,
            vec![
                [0, 0, 512, 512],
                [512, 0, 488, 512],
                [0, 512, 512, 188],
                [512, 512, 488, 188]
            ]
        );
        assert!(grid(1000, 700, [1000, 0, 1200, 100], 512).is_empty());
        let centred = grid(2048, 512, [512, 0, 1536, 512], 256);
        assert_eq!(centred.len(), 8);
        assert!(centred.iter().all(|tile| (512..1536).contains(&tile[0])));
    }

    #[test]
    fn a_request_names_the_area_its_view_still_waits_for() {
        let mut ledger = Ledger::new(Policy {
            read_ahead: true,
            read_ahead_pages: 1,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let visible = [512, 0, 1024].map(|x| key(1, 1, 1.0, x));
        let ahead = [0, 512].map(|x| key(1, 2, 1.0, x));
        tiles.plan_ahead(visible.to_vec(), ahead.to_vec(), &mut ledger);
        let mut areas = Vec::new();
        for seq in 0..5 {
            let key = tiles.next_request(seq, &ledger).unwrap();
            areas.push(tiles.unfinished_area(&key));
            tiles.delivered(seq, true, &mut ledger);
            tiles.uploaded(&key, 0, &mut ledger);
        }
        assert_eq!(
            areas,
            [
                Some([-512, 0, 1536, 512]),
                Some([0, 0, 1536, 512]),
                None,
                Some([0, 0, 1024, 512]),
                None,
            ]
        );
    }

    /// M07's P02 page-entry blank: the next page's tiles are decoded after
    /// the visible ones, so the page is painted the frame it enters. The
    /// view rests without waiting for them, and a ledger with no room for
    /// one more view on top reads nothing ahead (the ≤2 GiB tier).
    #[test]
    fn read_ahead_tiles_follow_the_visible_ones_and_never_hold_a_rest() {
        let mut ledger = Ledger::new(Policy {
            read_ahead: true,
            read_ahead_pages: 1,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let visible = key(1, 1, 1.0, 0);
        let next = key(1, 2, 1.0, 0);
        tiles.plan_ahead(vec![visible.clone()], vec![next.clone()], &mut ledger);
        assert_eq!(tiles.next_request(1, &ledger), Some(visible.clone()));
        assert_eq!(tiles.next_request(1, &ledger), None, "one in flight");
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(visible.clone())
        );
        tiles.uploaded(&visible, 1, &mut ledger);
        assert_eq!(tiles.next_request(1, &ledger), Some(next.clone()));
        tiles.painted(&visible, &mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(
            tiles.at_rest(),
            "a read-ahead request in flight holds no rest"
        );
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(next.clone())
        );
        tiles.uploaded(&next, 2, &mut ledger);
        assert_eq!(
            ledger.gpu(),
            PADDED_512_BYTES,
            "an unpainted tile has no GPU copy"
        );
        // Page 2 enters: its tile is already there and nothing is requested.
        tiles.plan_ahead(vec![next.clone()], Vec::new(), &mut ledger);
        assert_eq!(tiles.image(&next), Some(&2));
        assert_eq!(tiles.next_request(2, &ledger), None);
        tiles.painted(&next, &mut ledger);
        assert!(tiles.at_rest());
        assert_eq!(tiles.counts.requests, 2);

        // Room for exactly the view and one more: nothing is read ahead.
        let mut tight = Ledger::new(Policy {
            cpu_bytes: 2 * PADDED_512_BYTES,
            gpu_bytes: 2 * PADDED_512_BYTES,
            in_flight: 1,
            read_ahead: true,
            read_ahead_pages: 1,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        tiles.plan_ahead(vec![visible.clone()], vec![next.clone()], &mut tight);
        assert_eq!(tiles.next_request(1, &tight), Some(visible));
        assert_eq!(tiles.len(), 1);
    }

    #[test]
    fn a_retired_tile_releases_its_lease_after_a_frame_without_it() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        tiles.plan(vec![key(1, 1, 1.0, 0)], &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        assert!(tiles.at_rest());
        assert_eq!(
            (ledger.cpu(), ledger.gpu()),
            (PADDED_512_BYTES, PADDED_512_BYTES)
        );
        tiles.plan(Vec::new(), &mut ledger);
        // Retained under reserve: still charged.
        assert_eq!(ledger.cpu(), PADDED_512_BYTES);
        tiles.close(&mut ledger);
        assert_eq!(tiles.frame_painted(&mut ledger), Vec::<u32>::new());
        assert_eq!(tiles.frame_painted(&mut ledger), vec![0]);
        assert!(ledger.is_empty());
    }

    /// V-R06: off-screen retained tiles are shed first when the combined CPU+GPU
    /// budget is tight, and visible tiles are ALWAYS admitted over share (never
    /// refused on 4K full-screen windows or split panes), while speculative
    /// read-ahead remains bounded by share.
    #[test]
    fn visible_tiles_shed_offscreen_and_are_always_admitted_over_share() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 3 * PADDED_512_BYTES,
            gpu_bytes: 3 * PADDED_512_BYTES,
            in_flight: 1,
            read_ahead: true,
            read_ahead_pages: 1,
            ..Policy::CONSTRAINED
        });
        // Combined share holds six padded tile copies. Page 1 holds three painted tiles.
        let mut tiles = Tiles::<u32>::default();
        tiles.plan(
            (0..3).map(|x| key(1, 1, 1.0, x * 512)).collect(),
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(ledger.used(), 6 * PADDED_512_BYTES);

        // Navigate to Page 2 with 4 visible tiles (eight padded copies > six-copy share)
        // plus 1 speculative read-ahead tile on Page 3.
        let page2: Vec<TileKey> = (0..4).map(|x| key(1, 2, 2.0, x * 512)).collect();
        let page3_ahead = vec![key(1, 3, 2.0, 0)];
        tiles.plan_ahead(page2.clone(), page3_ahead, &mut ledger);
        // Page 1's 3 off-screen retained tiles are shed first, every visible tile
        // on Page 2 is admitted (0 missing, 0 refused), and speculative Page 3 is skipped.
        assert_eq!(tiles.counts.evicted, 3);
        assert_eq!(tiles.missing(), 0);
        assert_eq!(tiles.counts.refused, 0);
        assert_eq!(tiles.len(), 4);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        settle(&mut tiles, &mut ledger, 2);
        assert!(tiles.at_rest());
        assert_eq!(
            (ledger.cpu(), ledger.gpu()),
            (4 * PADDED_512_BYTES, 4 * PADDED_512_BYTES)
        );
    }

    /// Section 3.6 row 1: open A, request tile 3, close A, open B at the
    /// same path, A's tile arrives. B's pixels only, A's lease released,
    /// nothing of A shown.
    #[test]
    fn race_row_1_a_late_tile_of_a_closed_document_never_reaches_its_successor() {
        let mut ledger = ledger();
        let mut a = Tiles::<u32>::default();
        let a3 = key(1, 3, 1.0, 0);
        a.plan(vec![a3.clone()], &mut ledger);
        assert_eq!(a.next_request(1, &ledger), Some(a3.clone()));
        a.close(&mut ledger);
        drop(a);
        assert!(
            ledger.is_empty(),
            "closing A gives its in-flight lease back"
        );
        // B is the same path and revision text, but a new open document.
        let mut b = Tiles::<u32>::default();
        let b3 = key(2, 3, 1.0, 0);
        assert_ne!(a3, b3);
        b.plan(vec![b3.clone()], &mut ledger);
        // A's tile cannot be taken for B's request: B has sent nothing.
        assert_eq!(b.delivered(1, true, &mut ledger), Delivery::Unexpected);
        assert!(b.image(&b3).is_none());
        assert_eq!(b.next_request(1, &ledger), Some(b3.clone()));
        assert_eq!(
            b.delivered(1, true, &mut ledger),
            Delivery::Ready(b3.clone())
        );
        b.uploaded(&b3, 7, &mut ledger);
        assert_eq!(b.image(&b3), Some(&7));
        assert_eq!(b.stand_ins(&b3).count(), 0);
        assert_eq!(ledger.cpu(), b3.bytes());
    }

    /// Section 3.6 row 2, the residency half: zoom 100 → 210 → 100 before
    /// the middle draw completes. The tiles of 100% are reused, never
    /// reserved twice, and the late 210% tile is retired with its lease.
    #[test]
    fn race_row_2_a_reversed_zoom_reuses_tiles_and_retires_the_late_one() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let at_100: Vec<TileKey> = (0..2).map(|x| key(1, 1, 2.0, x * 512)).collect();
        tiles.plan(at_100.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        let held = ledger.cpu();
        let at_210: Vec<TileKey> = (0..4).map(|x| key(1, 1, 4.2, x * 512)).collect();
        tiles.plan(at_210.clone(), &mut ledger);
        assert_eq!(tiles.next_request(2, &ledger), Some(at_210[0].clone()));
        tiles.plan(at_100.clone(), &mut ledger);
        assert_eq!(
            ledger.cpu(),
            held + at_210[0].bytes(),
            "only the request in flight is extra"
        );
        assert_eq!(tiles.next_request(3, &ledger), None, "one in flight");
        assert_eq!(tiles.delivered(2, true, &mut ledger), Delivery::Stale);
        assert_eq!(ledger.cpu(), held);
        assert_eq!(
            tiles.next_request(3, &ledger),
            None,
            "nothing to fetch again"
        );
        paint(&mut tiles, &mut ledger);
        assert!(tiles.at_rest());
        assert_eq!(tiles.counts.requests, 3);
        assert_eq!(tiles.len(), 2);
    }

    #[test]
    fn newer_reply_does_not_retire_older_unwanted_slot_until_its_own_reply() {
        let mut ledger = Ledger::new(Policy {
            in_flight: 2,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let old = key(1, 1, 1.0, 0);
        tiles.plan(vec![old.clone()], &mut ledger);
        tiles.next_request(1, &ledger);
        let new = key(1, 2, 1.0, 0);
        tiles.plan(vec![new.clone()], &mut ledger);
        tiles.next_request(2, &ledger);
        // Generation 2 answers first (e.g. shared reader order opposite local order).
        // Generation 1 stays charged until its own reply or cancellation arrives.
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(new.clone())
        );
        assert_eq!(tiles.counts.stale, 0);
        assert_eq!(tiles.in_flight_len(), 1);
        assert_eq!(tiles.pending(1), Some(&old));
        assert_eq!(ledger.cpu(), old.bytes() + new.bytes());
        assert_eq!(tiles.cancelled(1, &mut ledger), Delivery::Stale);
        assert_eq!(tiles.in_flight_len(), 0);
        assert_eq!(ledger.cpu(), new.bytes());
    }

    #[test]
    fn viewport_reply_does_not_retire_older_still_answering_rail_thumbnail() {
        let mut ledger = Ledger::new(Policy {
            in_flight: 2,
            thumbnail_in_flight: 2,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let thumb = key(1, 1, 0.25, 0);
        let visible = key(1, 2, 1.0, 0);
        tiles.plan_with_rail(vec![], vec![thumb.clone()], vec![], vec![], &mut ledger);
        assert_eq!(tiles.next_rail_request(1, &ledger), Some(thumb.clone()));
        // Navigation moves the view and drops the old rail thumbnail from the plan.
        tiles.plan_with_rail(vec![visible.clone()], vec![], vec![], vec![], &mut ledger);
        assert_eq!(tiles.next_request(2, &ledger), Some(visible.clone()));
        // The newer visible tile answers first; the older thumbnail's slot stays
        // tracked until its own reply arrives.
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(visible.clone())
        );
        assert_eq!(tiles.pending(1), Some(&thumb));
        assert_eq!(tiles.delivered(1, true, &mut ledger), Delivery::Stale);
    }

    #[test]
    fn a_failed_request_and_a_lost_process_give_their_leases_back() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        tiles.plan(vec![key(1, 1, 1.0, 0), key(1, 1, 1.0, 512)], &mut ledger);
        tiles.next_request(1, &ledger);
        assert_eq!(tiles.delivered(1, false, &mut ledger), Delivery::Stale);
        tiles.next_request(1, &ledger);
        tiles.lost_in_flight(&mut ledger);
        tiles.close(&mut ledger);
        assert!(ledger.is_empty());
    }

    /// G08: images made but never drawn are counted, and discarding the
    /// settled tiles makes the next plan ask for every one of them again,
    /// while a request still owed keeps its slot.
    #[test]
    fn undrawn_tiles_are_counted_and_renewed_without_losing_an_owed_reply() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 8 << 20,
            gpu_bytes: 8 << 20,
            in_flight: 1,
            read_ahead: false,
            read_ahead_pages: 0,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let wanted: Vec<TileKey> = (0..3).map(|x| key(1, 1, 1.0, x * 512)).collect();
        tiles.plan(wanted.clone(), &mut ledger);
        // Two tiles arrive and get images, but no frame paints them.
        for _ in 0..2 {
            let key = tiles.next_request(1, &ledger).unwrap();
            assert_eq!(
                tiles.delivered(1, true, &mut ledger),
                Delivery::Ready(key.clone())
            );
            tiles.uploaded(&key, 0, &mut ledger);
        }
        let owed = tiles.next_request(2, &ledger).unwrap();
        assert_eq!((tiles.undrawn(), tiles.in_flight_len()), (2, 1));
        assert!(!tiles.at_rest());
        tiles.discard_settled(&mut ledger);
        assert_eq!(
            (tiles.undrawn(), tiles.missing(), tiles.in_flight_len()),
            (0, 2, 1)
        );
        // The owed reply still lands, and the next plan asks for the rest again.
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(owed.clone())
        );
        tiles.uploaded(&owed, 0, &mut ledger);
        tiles.plan(wanted, &mut ledger);
        settle(&mut tiles, &mut ledger, 3);
        assert!(tiles.at_rest());
    }

    /// A hidden view gives back what it holds at once, without a frame,
    /// except a request whose reply is still owed.
    #[test]
    fn a_hidden_view_returns_its_leases_without_painting() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 8 << 20,
            gpu_bytes: 8 << 20,
            in_flight: 1,
            read_ahead: false,
            read_ahead_pages: 0,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let wanted: Vec<TileKey> = (0..3).map(|x| key(1, 1, 1.0, x * 512)).collect();
        tiles.plan(wanted, &mut ledger);
        for _ in 0..2 {
            let key = tiles.next_request(1, &ledger).unwrap();
            tiles.delivered(1, true, &mut ledger);
            tiles.uploaded(&key, 7, &mut ledger);
        }
        let owed = tiles.next_request(2, &ledger).unwrap();
        assert_eq!(ledger.cpu(), 3 * PADDED_512_BYTES);
        assert_eq!(tiles.release_hidden(&mut ledger), vec![7, 7]);
        assert_eq!(
            (ledger.cpu(), tiles.len(), tiles.draining()),
            (PADDED_512_BYTES, 1, 0)
        );
        assert_eq!(tiles.delivered(2, true, &mut ledger), Delivery::Stale);
        assert!(ledger.is_empty(), "{owed:?}");
    }

    /// M25: zoom 2.1x -> fitWidth -> at-rest reclaims dead 2.1x tiles while
    /// keeping stand-ins alive during decode, preserving same-scale retained
    /// tiles, and zooming back to 2.1x keeps fitWidth stand-ins (zero blank
    /// frames) while 2.1x tiles redecode cleanly.
    #[test]
    fn zoom_2p1_to_fit_width_reclaims_old_scale_at_rest_and_rezoom_stays_nonblank() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 64 << 20,
            gpu_bytes: 64 << 20,
            in_flight: 1,
            read_ahead: true,
            read_ahead_pages: 1,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();

        // 1. Zoom to 2.1x (8 tiles = 8 MiB CPU + 8 MiB GPU).
        let at_2p1: Vec<TileKey> = (0..8).map(|x| key(1, 1, 2.1, x * 512)).collect();
        tiles.plan(at_2p1.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        assert!(tiles.at_rest());
        assert_eq!(
            (ledger.cpu(), ledger.gpu()),
            (8 * PADDED_512_BYTES, 8 * PADDED_512_BYTES)
        );

        // 2. Switch to fitWidth (3 tiles = 3 MiB) + keep 1 same-scale neighbor tile.
        let fit_neighbor = key(1, 2, 1.0, 0);
        tiles.plan(vec![fit_neighbor.clone()], &mut ledger);
        settle(&mut tiles, &mut ledger, 2);
        let at_fit: Vec<TileKey> = (0..3).map(|x| key(1, 1, 1.0, x * 512)).collect();
        tiles.plan(at_fit.clone(), &mut ledger);

        // While fitWidth is decoding (!at_rest), 2.1x tiles must NOT retire and
        // must remain available as stand-ins (no blank frames).
        assert!(!tiles.at_rest());
        assert_eq!(tiles.retire_other_scales(&mut ledger), 0);
        assert_eq!(tiles.stand_ins(&at_fit[0]).count(), 8);

        // 3. Finish fitWidth decode/paint -> at_rest -> retire_other_scales reclaims 2.1x.
        settle(&mut tiles, &mut ledger, 3);
        assert!(tiles.at_rest());
        // Before retirement, all 8 dead 2.1x tiles + 3 fitWidth + 1 neighbor = 12 tiles.
        assert_eq!(
            (ledger.cpu(), ledger.gpu()),
            (12 * PADDED_512_BYTES, 12 * PADDED_512_BYTES)
        );
        assert_eq!(tiles.retire_other_scales(&mut ledger), 8);
        assert_eq!(tiles.draining(), 8);
        // Drain across 2 painted frames; all 8 old 2.1x images drop and memory is reclaimed.
        assert!(tiles.frame_painted(&mut ledger).is_empty());
        let dropped = tiles.frame_painted(&mut ledger);
        assert_eq!(dropped.len(), 8);
        assert_eq!(tiles.draining(), 0);
        // Only the 3 fitWidth tiles + 1 same-scale retained neighbor remain (four tiles).
        assert_eq!(
            (ledger.cpu(), ledger.gpu()),
            (4 * PADDED_512_BYTES, 4 * PADDED_512_BYTES)
        );
        assert!(tiles.image(&fit_neighbor).is_some());

        // 4. Zoom back to 2.1x: fitWidth tiles act as stand-ins (zero blank frames)
        // while 2.1x tiles redecode cleanly.
        tiles.plan(at_2p1.clone(), &mut ledger);
        assert!(!tiles.at_rest());
        assert_eq!(
            tiles.stand_ins(&at_2p1[0]).count(),
            3,
            "fitWidth tiles cover page 1 while 2.1x redecodes"
        );
        assert_eq!(tiles.next_request(4, &ledger), Some(at_2p1[0].clone()));
        assert_eq!(
            tiles.delivered(4, true, &mut ledger),
            Delivery::Ready(at_2p1[0].clone())
        );
        tiles.uploaded(&at_2p1[0], 99, &mut ledger);
        settle(&mut tiles, &mut ledger, 5);
        assert!(tiles.at_rest());
        // Settling at 2.1x now retires the 4 old 1.0x tiles (3 page-1 + 1 neighbor).
        assert_eq!(tiles.retire_other_scales(&mut ledger), 4);
        assert!(tiles.frame_painted(&mut ledger).is_empty());
        assert_eq!(tiles.frame_painted(&mut ledger).len(), 4);
        assert_eq!(
            (ledger.cpu(), ledger.gpu()),
            (8 * PADDED_512_BYTES, 8 * PADDED_512_BYTES)
        );
    }

    /// Regression test for zoom-grace blanks after retiring older scales:
    /// once 1.0x tiles have been retired after settling at 1.5x, zooming to
    /// 1.75x paints a probe at 1.75x BEFORE `plan()` runs (during zoom grace).
    /// The 1.5x tiles are still `State::Visible`, so `stand_ins` must return
    /// them rather than leaving the page blank until `plan()` fires.
    #[test]
    fn stand_ins_cover_zoom_grace_before_plan_after_retire_other_scales() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 32 << 20,
            gpu_bytes: 32 << 20,
            in_flight: 1,
            read_ahead: false,
            read_ahead_pages: 0,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();

        // Settle at 1.0x, then zoom to 1.5x and settle + retire 1.0x.
        let at_1p0: Vec<TileKey> = (0..2).map(|x| key(1, 1, 1.0, x * 512)).collect();
        tiles.plan(at_1p0, &mut ledger);
        settle(&mut tiles, &mut ledger, 1);

        let at_1p5: Vec<TileKey> = (0..3).map(|x| key(1, 1, 1.5, x * 512)).collect();
        tiles.plan(at_1p5.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 2);
        assert_eq!(tiles.retire_other_scales(&mut ledger), 2);
        assert!(tiles.frame_painted(&mut ledger).is_empty());
        assert_eq!(tiles.frame_painted(&mut ledger).len(), 2);

        // Zoom to 1.75x under zoom grace: layout updates probe to 1.75x while
        // `plan()` has NOT yet run, so 1.5x tiles are still `State::Visible`.
        let probe_1p75 = key(1, 1, 1.75, 0);
        assert_eq!(
            tiles.stand_ins(&probe_1p75).count(),
            3,
            "still-visible 1.5x tiles must stand in during zoom grace before plan()"
        );

        // Once zoom grace expires and plan() runs, 1.5x tiles transition to
        // `State::Retained` and continue standing in until 1.75x arrives.
        let at_1p75: Vec<TileKey> = (0..4).map(|x| key(1, 1, 1.75, x * 512)).collect();
        tiles.plan(at_1p75, &mut ledger);
        assert_eq!(tiles.stand_ins(&probe_1p75).count(), 3);
    }

    /// B1 / D33 (cold shell): a page with no painted base stays on its paper
    /// shell while tiles arrive one by one, then reveals all visible tiles
    /// together once the last tile is ready.
    #[test]
    fn complete_reveal_holds_cold_shell_until_all_visible_tiles_are_ready() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let page1: Vec<TileKey> = (0..4).map(|x| key(1, 1, 1.0, x * 512)).collect();
        let probe = TileKey {
            rect: [0, 0, 0, 0],
            ..page1[0].clone()
        };
        tiles.plan(page1.clone(), &mut ledger);
        assert!(!tiles.row_can_be_shown_in_plan(&page1[0]));
        assert_eq!(tiles.reveal_page(&probe, &page1), PageReveal::Shell);

        for (index, tile) in page1.iter().enumerate() {
            let next = tiles.next_request(1, &ledger).unwrap();
            assert_eq!(next, *tile);
            assert_eq!(tiles.delivered(1, true, &mut ledger), Delivery::Ready(next));
            tiles.uploaded(tile, index as u32 + 10, &mut ledger);
            if index + 1 < page1.len() {
                assert!(
                    !tiles.row_can_be_shown_in_plan(tile),
                    "partial tile set ({}/{}) must not be complete",
                    index + 1,
                    page1.len()
                );
                assert_eq!(
                    tiles.reveal_page(&probe, &page1),
                    PageReveal::Shell,
                    "cold page must keep bare paper shell until all tiles arrive"
                );
            }
        }
        assert!(tiles.row_can_be_shown_in_plan(&page1[3]));
        let PageReveal::Complete(revealed) = tiles.reveal_page(&probe, &page1) else {
            panic!("complete page must reveal all sharp tiles together");
        };
        assert_eq!(revealed.len(), 4);
        assert_eq!(
            revealed
                .iter()
                .map(|(_, image)| **image)
                .collect::<Vec<_>>(),
            vec![10, 11, 12, 13]
        );
    }

    /// B1 / D33 (painted base): during a zoom from 1.0x to 2.0x, the page
    /// keeps painting ONLY its 1.0x stand-ins while 2.0x tiles arrive one by
    /// one (never a sharp island on a softer base), then switches atomically
    /// to the complete 2.0x set.
    #[test]
    fn complete_reveal_keeps_painted_base_until_new_scale_is_complete() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let at_1x: Vec<TileKey> = (0..2).map(|x| key(1, 1, 1.0, x * 512)).collect();
        tiles.plan(at_1x.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);

        let at_2x: Vec<TileKey> = (0..4).map(|x| key(1, 1, 2.0, x * 512)).collect();
        let probe_2x = TileKey {
            rect: [0, 0, 0, 0],
            ..at_2x[0].clone()
        };
        // During zoom grace (before plan() runs), still-visible 1.0x tiles stand in.
        let PageReveal::StandIns(grace) = tiles.reveal_page(&probe_2x, &at_2x) else {
            panic!("zoom grace must paint old-scale stand-ins");
        };
        assert_eq!(grace.len(), 2);

        // After plan() runs, partial 2.0x arrivals must keep painting only 1.0x stand-ins.
        tiles.plan(at_2x.clone(), &mut ledger);
        for (index, tile) in at_2x.iter().enumerate() {
            let next = tiles.next_request(2, &ledger).unwrap();
            assert_eq!(next, *tile);
            assert_eq!(tiles.delivered(2, true, &mut ledger), Delivery::Ready(next));
            tiles.uploaded(tile, 200 + index as u32, &mut ledger);
            if index + 1 < at_2x.len() {
                let PageReveal::StandIns(base) = tiles.reveal_page(&probe_2x, &at_2x) else {
                    panic!("partial new-scale set must never paint a sharp island over stand-ins");
                };
                assert_eq!(base.len(), 2);
                assert!(base.iter().all(|(k, _)| k.scale == 1.0_f64.to_bits()));
            }
        }
        // Final 2.0x tile arrived: reveal the complete 2.0x set without stand-ins.
        let PageReveal::Complete(sharp) = tiles.reveal_page(&probe_2x, &at_2x) else {
            panic!("complete new scale must replace stand-ins atomically");
        };
        assert_eq!(sharp.len(), 4);
        assert!(sharp.iter().all(|(k, _)| k.scale == 2.0_f64.to_bits()));
    }

    #[test]
    fn leading_edge_grid_orders_top_first_when_scrolling_down_and_bottom_first_up() {
        let down = leading_edge_grid(1024, 1536, [0, 0, 1024, 1536], 512, 1);
        assert_eq!(down[0][1], 0);
        assert_eq!(down.last().unwrap()[1], 1024);
        let up = leading_edge_grid(1024, 1536, [0, 0, 1024, 1536], 512, -1);
        assert_eq!(up[0][1], 1024);
        assert_eq!(up.last().unwrap()[1], 0);
    }

    /// B1: unpainted read-ahead tiles release their CPU leases immediately on
    /// eviction, and speculative headroom never evicts active stand-ins of the
    /// current zoom target.
    #[test]
    fn zoom_sheds_unpainted_read_ahead_immediately_and_keeps_active_stand_ins() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 8 * PADDED_512_BYTES,
            gpu_bytes: 8 * PADDED_512_BYTES,
            in_flight: 1,
            read_ahead: true,
            read_ahead_pages: 4,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        // Page 1 at 1.0x (2 tiles, painted) + 4 tiles unpainted read-ahead (pages 2..3).
        let page1_1x = vec![key(1, 1, 1.0, 0), key(1, 1, 1.0, 512)];
        let ahead_1x = vec![
            key(1, 2, 1.0, 0),
            key(1, 2, 1.0, 512),
            key(1, 3, 1.0, 0),
            key(1, 3, 1.0, 512),
        ];
        tiles.plan_ahead(page1_1x.clone(), ahead_1x.clone(), &mut ledger);
        // Settle visible page 1 and decode (but do not paint) all 4 read-ahead tiles.
        while let Some(k) = tiles.next_request(1, &ledger) {
            assert_eq!(
                tiles.delivered(1, true, &mut ledger),
                Delivery::Ready(k.clone())
            );
            tiles.uploaded(&k, 1, &mut ledger);
        }
        paint(&mut tiles, &mut ledger);
        assert_eq!(ledger.cpu(), 6 * PADDED_512_BYTES);
        assert_eq!(ledger.gpu(), 2 * PADDED_512_BYTES);

        // Zoom Page 1 to 2.1x (5 tiles): unpainted read-ahead must release
        // immediately so all 5 new tiles reserve with 0 missing and Page 1's
        // 1.0x stand-ins stay alive for zero-blank zoom.
        let page1_2x: Vec<TileKey> = (0..5).map(|x| key(1, 1, 2.1, x * 512)).collect();
        let probe_2x = TileKey {
            rect: [0, 0, 0, 0],
            ..page1_2x[0].clone()
        };
        tiles.plan_ahead(page1_2x.clone(), Vec::new(), &mut ledger);
        assert_eq!(tiles.missing(), 0, "unpainted read-ahead frees immediately");
        assert_eq!(tiles.draining(), 0, "no painted stand-ins evicted");
        let PageReveal::StandIns(stand_ins) = tiles.reveal_page(&probe_2x, &page1_2x) else {
            panic!("active 1.0x stand-ins must survive zoom shed");
        };
        assert_eq!(stand_ins.len(), 2);
    }

    /// B2 / ED-14: an annotation edit changes `appearance` on one page. The old
    /// appearance stands in until the new raster is complete (no blank refill),
    /// then retires at rest without discarding an adjacent unedited page's cache.
    #[test]
    fn annotation_edit_keeps_prior_appearance_stand_in_until_complete() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let page1_v1 = vec![key(1, 1, 1.0, 0), key(1, 1, 1.0, 512)];
        let page2_v1 = vec![key(1, 2, 1.0, 0)];
        tiles.plan([page1_v1.clone(), page2_v1.clone()].concat(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);

        // Annotation edit changes appearance on page 1 only.
        let page1_v2: Vec<TileKey> = page1_v1
            .iter()
            .map(|k| TileKey {
                appearance: 42,
                ..k.clone()
            })
            .collect();
        let probe = TileKey {
            rect: [0, 0, 0, 0],
            ..page1_v2[0].clone()
        };
        tiles.plan(page1_v2.clone(), &mut ledger);
        let PageReveal::StandIns(stand_ins) = tiles.reveal_page(&probe, &page1_v2) else {
            panic!("prior appearance must stand in immediately after edit");
        };
        assert_eq!(stand_ins.len(), 2);
        assert!(stand_ins.iter().all(|(k, _)| k.appearance == 0));

        // Partial decode of v2 keeps v1 stand-ins (D33 complete reveal).
        let first = tiles.next_request(2, &ledger).unwrap();
        tiles.delivered(2, true, &mut ledger);
        tiles.uploaded(&first, 10, &mut ledger);
        let PageReveal::StandIns(still_v1) = tiles.reveal_page(&probe, &page1_v2) else {
            panic!("partial new appearance must not reveal early");
        };
        assert_eq!(still_v1.len(), 2);

        // Settle v2 -> complete reveal, then retire old appearance on page 1 while keeping page 2.
        settle(&mut tiles, &mut ledger, 2);
        assert!(matches!(
            tiles.reveal_page(&probe, &page1_v2),
            PageReveal::Complete(_)
        ));
        assert_eq!(tiles.retire_other_scales(&mut ledger), 2);
        assert!(
            tiles.image(&page2_v1[0]).is_some(),
            "adjacent page cache stays warm"
        );
    }

    /// B2 / V-R08: view rotation keeps rotated stand-ins until the newly
    /// rotated raster is complete, and `rotate_rect` maps coordinates for
    /// 0°/90°/180°/270° clockwise turns.
    #[test]
    fn rotation_keeps_rotated_stand_ins_and_maps_tile_rects() {
        assert_eq!(
            rotate_rect([0, 0, 50, 40], (100, 200), 90),
            ([160, 0, 40, 50], (200, 100))
        );
        assert_eq!(
            rotate_rect([0, 0, 50, 40], (100, 200), 180),
            ([50, 160, 50, 40], (100, 200))
        );
        assert_eq!(
            rotate_rect([0, 0, 50, 40], (100, 200), 270),
            ([0, 50, 40, 50], (200, 100))
        );

        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let at_0 = vec![key(1, 1, 1.0, 0), key(1, 1, 1.0, 512)];
        tiles.plan(at_0.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);

        let at_90: Vec<TileKey> = at_0
            .iter()
            .map(|k| TileKey {
                rotation: 90,
                raster: (2048, 1536),
                ..k.clone()
            })
            .collect();
        let probe_90 = TileKey {
            rect: [0, 0, 0, 0],
            ..at_90[0].clone()
        };
        tiles.plan(at_90.clone(), &mut ledger);
        let PageReveal::StandIns(stand_ins) = tiles.reveal_page(&probe_90, &at_90) else {
            panic!("0° tiles must stand in during 90° rotation");
        };
        assert_eq!(stand_ins.len(), 2);
        assert!(stand_ins.iter().all(|(k, _)| k.rotation == 0));

        settle(&mut tiles, &mut ledger, 2);
        assert_eq!(tiles.retire_other_scales(&mut ledger), 2);
    }

    /// B2 / V-R07 + D33: adopting tiles across reopen carries ONLY pages whose
    /// identity is proven by `PageMap::map`. Deleted pages (where `locate` would
    /// fall back to a neighbor) and inserted pages get NO stand-in, and rail
    /// thumbnails never stand in for viewport pages.
    #[test]
    fn adopt_stand_ins_follows_page_map_identity_and_excludes_deleted_inserted_and_thumbnails() {
        use crate::history::pages::PageMap;
        let mut ledger = ledger();
        let mut old = Tiles::<u32>::default();
        // Pages 1, 2, 3 painted in viewport; page 1 also has a sidebar thumbnail.
        let p1 = key(1, 1, 1.0, 0);
        let p2 = key(1, 2, 1.0, 0);
        let p3 = key(1, 3, 1.0, 0);
        let thumb1 = TileKey {
            scale: 0.2_f64.to_bits(),
            raster: (180, 240),
            rect: [0, 0, 180, 240],
            ..p1.clone()
        };
        old.plan_with_rail(
            vec![p1.clone(), p2.clone(), p3.clone()],
            vec![thumb1.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        settle(&mut old, &mut ledger, 1);

        // Delete page 2 (zero-based index 1): old page 1 -> new page 1, old page 3 -> new page 2.
        let deleted = PageMap::delete(3, &[1]).unwrap();
        let mut after_delete = Tiles::<u32>::default();
        let mut draining = after_delete.adopt_stand_ins(old, 2, Some(&deleted), 2, &mut ledger);
        // Only deleted old page 2 was retired into draining; surviving thumb1 was adopted for SB-T7.
        assert_eq!(draining.draining(), 1);
        draining.frame_painted(&mut ledger);
        draining.frame_painted(&mut ledger);
        assert_eq!(draining.draining(), 0);

        let new_p1 = TileKey {
            document: 2,
            revision: "r2".into(),
            ..p1.clone()
        };
        let new_p2 = TileKey {
            document: 2,
            revision: "r2".into(),
            page: 2,
            ..p1.clone()
        };
        // New page 1 has old page 1's viewport stand-in (NEVER the thumbnail, D31/R09);
        // new page 2 has old page 3's viewport stand-in.
        let s1: Vec<_> = after_delete.stand_ins(&new_p1).collect();
        assert_eq!(s1.len(), 1);
        assert_eq!(s1[0].0.scale, 1.0_f64.to_bits());
        let s2: Vec<_> = after_delete.stand_ins(&new_p2).collect();
        assert_eq!(s2.len(), 1);
        assert_eq!(s2[0].0.page, 2);
        // SB-T7: rail thumbnail for surviving page 1 stays non-blank across reopen!
        let new_thumb1 = TileKey {
            document: 2,
            revision: "r2".into(),
            ..thumb1.clone()
        };
        assert!(
            after_delete.thumbnail_image(&new_thumb1).is_some(),
            "surviving page 1 keeps its thumbnail stand-in across reopen (SB-T7)"
        );

        // Insert a new page after page 1 (zero-based after=1): new page 2 is Inserted -> NO stand-in!
        let inserted = PageMap::insert(2, 1, 1).unwrap();
        let mut after_insert = Tiles::<u32>::default();
        let _ = after_insert.adopt_stand_ins(after_delete, 3, Some(&inserted), 3, &mut ledger);
        let probe_inserted = TileKey {
            document: 3,
            revision: "r3".into(),
            page: 2,
            ..p1.clone()
        };
        let probe_shifted = TileKey {
            document: 3,
            revision: "r3".into(),
            page: 3,
            ..p1.clone()
        };
        assert_eq!(
            after_insert.stand_ins(&probe_inserted).count(),
            0,
            "inserted page must get no stand-in"
        );
        assert_eq!(
            after_insert.stand_ins(&probe_shifted).count(),
            1,
            "shifted page 3 keeps its proven stand-in"
        );

        // Closing returns the ledger to zero (zero lease leaks across adoptions).
        after_insert.close(&mut ledger);
        after_insert.frame_painted(&mut ledger);
        after_insert.frame_painted(&mut ledger);
        assert!(ledger.is_empty());

        // Decoded UploadPending read-ahead tiles also survive adoption when proven by PageMap::map.
        let mut with_ahead = Tiles::<u32>::default();
        let ahead_p3 = key(10, 3, 1.0, 0);
        with_ahead.plan_with_rail(
            vec![key(10, 1, 1.0, 0)],
            Vec::new(),
            Vec::new(),
            vec![ahead_p3.clone()],
            &mut ledger,
        );
        // Deliver both visible page 1 and ahead page 3 without painting ahead page 3.
        let mut generation = 100;
        while let Some(request_key) = with_ahead.next_request(generation, &ledger) {
            assert!(matches!(
                with_ahead.delivered(generation, true, &mut ledger),
                Delivery::Ready(_)
            ));
            with_ahead.uploaded(&request_key, 99, &mut ledger);
            generation += 1;
        }
        let del_p1 = PageMap::delete(3, &[0]).unwrap();
        let mut adopted = Tiles::<u32>::default();
        let mut drain = adopted.adopt_stand_ins(with_ahead, 11, Some(&del_p1), 2, &mut ledger);
        drain.frame_painted(&mut ledger);
        drain.frame_painted(&mut ledger);
        let probe_new_p2 = TileKey {
            document: 11,
            revision: "r2".into(),
            page: 2,
            ..ahead_p3
        };
        assert_eq!(
            adopted.stand_ins(&probe_new_p2).count(),
            1,
            "decoded UploadPending read-ahead tile on page 3 remaps to new page 2"
        );
        adopted.close(&mut ledger);
        adopted.frame_painted(&mut ledger);
        adopted.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    /// Regression: sidebar thumbnails in `plan` must not cause `retire_other_scales`
    /// to evict off-screen same-scale viewport tiles for pages whose thumbnails are visible.
    #[test]
    fn retire_other_scales_ignores_sidebar_thumbnails_for_offscreen_viewport_pages() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let vp_p1 = key(1, 1, 1.0, 0);
        let vp_p3 = key(1, 3, 1.0, 0);
        let thumb_p3 = TileKey {
            scale: 0.25_f64.to_bits(),
            raster: (180, 240),
            rect: [0, 0, 180, 240],
            ..vp_p3.clone()
        };
        // Paint viewport page 3 along with its sidebar thumbnail.
        tiles.plan_with_rail(
            vec![vp_p3.clone()],
            vec![thumb_p3.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);

        // Navigate to page 1 while page 3's sidebar thumbnail stays visible.
        tiles.plan_with_rail(
            vec![vp_p1.clone()],
            vec![thumb_p3.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 2);

        // At rest: page 3's same-scale off-screen viewport tile must NOT be evicted by its thumbnail.
        assert_eq!(tiles.retire_other_scales(&mut ledger), 0);
        assert!(
            tiles.image(&vp_p3).is_some(),
            "off-screen viewport page 3 must remain cached when its sidebar thumbnail is visible"
        );
        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    /// SB-T4 / SB-T5: the separate thumbnail lane runs up to 1/2/4 concurrent renders
    /// by tier, prioritizes visible thumbnails before render overscan, and yields while
    /// visible viewport tiles are still queued.
    #[test]
    fn thumbnail_lane_respects_tier_concurrency_and_prioritizes_visible_before_overscan() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 32 << 20,
            gpu_bytes: 32 << 20,
            in_flight: 2,
            thumbnail_in_flight: 4,
            ..Policy::CONSTRAINED
        });
        let thumb = |page: u32| TileKey {
            document: 1,
            revision: "r1".into(),
            appearance: 0,
            page,
            rotation: 0,
            scale: 0.25_f64.to_bits(),
            raster: (192, 256),
            rect: [0, 0, 192, 256],
        };
        let mut tiles = Tiles::<u32>::default();
        let vp1 = key(1, 1, 1.0, 0);
        let visible = vec![thumb(2), thumb(3)];
        let overscan = vec![thumb(4), thumb(5), thumb(6)];
        tiles.plan_with_rail(
            vec![vp1.clone()],
            visible.clone(),
            overscan.clone(),
            Vec::new(),
            &mut ledger,
        );
        // While visible viewport tile is still Reserved, rail yields.
        assert_eq!(tiles.next_rail_request(10, &ledger), None);
        assert_eq!(tiles.next_request(1, &ledger), Some(vp1.clone()));
        // Once viewport visible tile is in flight (no longer Reserved), rail fills up to 4 concurrent!
        assert_eq!(
            tiles.next_rail_request(10, &ledger),
            Some(visible[0].clone())
        );
        assert_eq!(
            tiles.next_rail_request(11, &ledger),
            Some(visible[1].clone())
        );
        assert_eq!(
            tiles.next_rail_request(12, &ledger),
            Some(overscan[0].clone())
        );
        assert_eq!(
            tiles.next_rail_request(13, &ledger),
            Some(overscan[1].clone())
        );
        // 5th thumbnail waits at the cap of 4.
        assert_eq!(tiles.next_rail_request(14, &ledger), None);
        assert_eq!(tiles.rail_in_flight_len(), 4);
        // Deliver viewport + visible thumbnails; overscan thumbnails in flight do NOT block rest.
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(vp1.clone())
        );
        tiles.uploaded(&vp1, 1, &mut ledger);
        tiles.painted(&vp1, &mut ledger);
        for (req_id, k) in [(10, &visible[0]), (11, &visible[1])] {
            assert_eq!(
                tiles.delivered(req_id, true, &mut ledger),
                Delivery::Ready(k.clone())
            );
            tiles.uploaded(k, req_id as u32, &mut ledger);
            tiles.painted(k, &mut ledger);
        }
        assert!(
            tiles.at_rest(),
            "render-overscan thumbnails in flight must not block rest"
        );
        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn a_turn_keeps_the_supported_scale_and_thumbnail_of_a_refused_page() {
        let mut tiles = Tiles::<u32>::default();
        let mut ledger = ledger();
        let large = key(1, 2, 5., 0);
        let small = key(1, 2, 1., 0);
        let thumb = key(1, 2, 0.2, 0);
        tiles.plan_with_rail(
            vec![small.clone(), large.clone()],
            vec![thumb.clone()],
            vec![],
            vec![],
            &mut ledger,
        );
        assert_eq!(tiles.next_visible_request(1, &ledger), Some(small.clone()));
        assert_eq!(
            tiles.next_priority_rail_request(2, std::slice::from_ref(&thumb), &ledger),
            Some(thumb.clone())
        );
        tiles.refuse(large, Error::new("too-large", "scan"));
        let keep = tiles.invalidate_for_turn(2..=3, &mut ledger);
        assert_eq!(keep.len(), 2);
        assert!(keep.contains(&small) && keep.contains(&thumb));
        tiles.close(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn refusal_matches_the_raster_not_the_rectangle_and_survives_rail_scrolling() {
        let mut tiles = Tiles::<u32>::default();
        let mut ledger = ledger();
        let thumb = key(1, 2, 0.4, 0);
        let other = key(1, 3, 0.4, 0);
        tiles.refuse(thumb.clone(), Error::new("too-large", "scan"));
        tiles.refuse(other.clone(), Error::new("too-large", "scan"));
        assert!(tiles.refused(&key(1, 2, 0.4, 512)));
        assert!(!tiles.refused(&TileKey {
            appearance: 1,
            ..thumb.clone()
        }));
        assert!(!tiles.refused(&TileKey {
            revision: "r2".into(),
            ..thumb.clone()
        }));
        assert!(!tiles.refused(&key(1, 2, 0.8, 0)));
        let rail = |tiles: &mut Tiles<u32>, ledger: &mut Ledger| {
            tiles.plan_with_rail(
                vec![],
                vec![thumb.clone(), other.clone()],
                vec![],
                vec![],
                ledger,
            );
        };
        rail(&mut tiles, &mut ledger);
        assert_eq!(tiles.next_rail_request(11, &ledger), None);
        assert!(tiles.at_rest() && ledger.is_empty());
        tiles.plan(Vec::new(), &mut ledger);
        rail(&mut tiles, &mut ledger);
        assert!(tiles.thumbnail_failed(&thumb));
        tiles.retry_failed_thumbnail(2);
        rail(&mut tiles, &mut ledger);
        assert_eq!(tiles.next_rail_request(12, &ledger), Some(thumb));
        assert!(tiles.thumbnail_failed(&other));
    }

    /// SB-T4 + §7 Second review: a larger committed thumbnail bucket satisfies a
    /// smaller demand without re-rendering, and 3 consecutive thumbnail failures
    /// stop retries until explicitly reset.
    #[test]
    fn thumbnail_larger_bucket_satisfies_smaller_demand_and_failures_stop_after_three_attempts() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 << 30)));
        let mut tiles = Tiles::<u32>::default();
        let large = TileKey {
            document: 1,
            revision: "r1".into(),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 0.4_f64.to_bits(),
            raster: (256, 320),
            rect: [0, 0, 256, 320],
        };
        let small = TileKey {
            scale: 0.3_f64.to_bits(),
            raster: (192, 240),
            rect: [0, 0, 192, 240],
            ..large.clone()
        };
        tiles.plan_with_rail(
            Vec::new(),
            vec![large.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_rail_request(1, &ledger), Some(large.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(large.clone())
        );
        tiles.uploaded(&large, 42, &mut ledger);
        tiles.painted(&large, &mut ledger);
        // Demand shrinks to 192 px bucket: 256 px bucket satisfies it with zero new requests.
        tiles.plan_with_rail(
            Vec::new(),
            vec![small.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert!(tiles.has_exact_or_larger_thumbnail(&small));
        let tiny = TileKey {
            raster: (160, 200),
            rect: [0, 0, 160, 200],
            ..small.clone()
        };
        assert!(!tiles.has_exact_or_larger_thumbnail(&tiny));
        assert_eq!(tiles.thumbnail_image(&tiny).map(|(_, img)| *img), Some(42));
        assert_eq!(tiles.next_rail_request(2, &ledger), None);
        assert_eq!(tiles.thumbnail_image(&small).map(|(_, img)| *img), Some(42));
        assert!(tiles.at_rest());

        // 3 consecutive failures on page 2 stop further requests until retry_failed_thumbnails().
        let failing = TileKey { page: 2, ..small };
        for attempt in 1..=3u64 {
            tiles.plan_with_rail(
                Vec::new(),
                vec![failing.clone()],
                Vec::new(),
                Vec::new(),
                &mut ledger,
            );
            assert_eq!(
                tiles.next_rail_request(10 + attempt, &ledger),
                Some(failing.clone())
            );
            assert_eq!(
                tiles.delivered(10 + attempt, false, &mut ledger),
                Delivery::Stale
            );
        }
        assert!(tiles.thumbnail_failed(&failing));
        tiles.plan_with_rail(
            Vec::new(),
            vec![failing.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_rail_request(20, &ledger), None);
        assert!(tiles.at_rest());
        tiles.retry_failed_thumbnail(2);
        assert!(!tiles.thumbnail_failed(&failing));

        // R07.6: two failed pages -> Retry on page 4 resets ONLY page 4, and scrolling
        // both pages out of the active rail window prunes their failure caps.
        let fail_p4 = TileKey {
            page: 4,
            ..failing.clone()
        };
        let fail_p5 = TileKey {
            page: 5,
            ..failing.clone()
        };
        let ok_p6 = TileKey { page: 6, ..failing };
        for attempt in 0..3u64 {
            tiles.plan_with_rail(
                Vec::new(),
                vec![fail_p4.clone(), fail_p5.clone()],
                Vec::new(),
                Vec::new(),
                &mut ledger,
            );
            assert_eq!(
                tiles.next_rail_request(30 + attempt * 2, &ledger),
                Some(fail_p4.clone())
            );
            assert_eq!(
                tiles.next_rail_request(31 + attempt * 2, &ledger),
                Some(fail_p5.clone())
            );
            assert_eq!(
                tiles.delivered(30 + attempt * 2, false, &mut ledger),
                Delivery::Stale
            );
            assert_eq!(
                tiles.delivered(31 + attempt * 2, false, &mut ledger),
                Delivery::Stale
            );
        }
        assert!(tiles.thumbnail_failed(&fail_p4));
        assert!(tiles.thumbnail_failed(&fail_p5));
        // Retry page 4 only: page 4 clears, page 5 stays capped.
        tiles.retry_failed_thumbnail(4);
        assert!(!tiles.thumbnail_failed(&fail_p4));
        assert!(tiles.thumbnail_failed(&fail_p5));
        // Scrolling away to page 6 prunes offscreen failure cap on page 5.
        tiles.plan_with_rail(Vec::new(), vec![ok_p6], Vec::new(), Vec::new(), &mut ledger);
        assert!(!tiles.thumbnail_failed(&fail_p5));
        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn a_cached_thumbnail_never_stands_in_for_a_page() {
        let mut ledger = Ledger::new(Policy::CONSTRAINED);
        let mut tiles = Tiles::default();
        let thumb = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 42,
            rotation: 0,
            scale: 512,
            raster: (512, 662),
            rect: [0, 0, 512, 662],
        };
        // Cache a thumbnail for page 42 (retained after scrolling past it in the rail).
        tiles.plan_with_rail(
            Vec::new(),
            vec![thumb.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_rail_request(1, &ledger), Some(thumb.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(thumb.clone())
        );
        tiles.uploaded(&thumb, 77u32, &mut ledger);
        tiles.painted(&thumb, &mut ledger);

        // Full-res 2.4x viewport tiles for page 42 are planned but not yet delivered.
        let sharp_keys: Vec<TileKey> = grid(1468, 1900, [0, 0, 1468, 1900], 512)
            .into_iter()
            .map(|rect| TileKey {
                document: 1,
                revision: Arc::from("r1"),
                appearance: 0,
                page: 42,
                rotation: 0,
                scale: 2400,
                raster: (1468, 1900),
                rect,
            })
            .collect();
        let probe = TileKey {
            rect: [0, 0, 0, 0],
            ..sharp_keys[0].clone()
        };
        tiles.plan_with_rail(
            sharp_keys.clone(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.reveal_page(&probe, &sharp_keys), PageReveal::Shell);

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn scrolling_new_row_into_already_sharp_page_never_reverts_to_preview() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        // Page 12 at 256% Retina (3046x4310) with a cached 1024x1449 preview.
        let preview = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 12,
            rotation: 0,
            scale: 1024,
            raster: (1024, 1449),
            rect: [0, 0, 1024, 1449],
        };
        assert!(tiles.insert_cached_thumbnail(preview.clone(), 7u32, &mut ledger));

        let row0 = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 12,
            rotation: 0,
            scale: 3046,
            raster: (3046, 4310),
            rect: [0, 0, 512, 512],
        };
        let row1 = TileKey {
            rect: [0, 512, 512, 512],
            ..row0.clone()
        };
        let probe = TileKey {
            rect: [0, 0, 0, 0],
            ..row0.clone()
        };

        tiles.plan_with_rail(
            vec![row0.clone()],
            vec![preview.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(
            tiles.reveal_page(&probe, std::slice::from_ref(&row0)),
            PageReveal::Shell
        );

        // Row 0 finishes and paints sharp.
        assert_eq!(tiles.next_visible_request(1, &ledger), Some(row0.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(row0.clone())
        );
        tiles.uploaded(&row0, 100u32, &mut ledger);
        tiles.painted(&row0, &mut ledger);
        assert_eq!(
            tiles.reveal_page(&probe, std::slice::from_ref(&row0)),
            PageReveal::Complete(vec![(&row0, &100u32)])
        );

        // Scroll down so row 1 enters while still decoding: page 12 MUST keep
        // sharp row 0 and never regress back to the 1024 px preview (D44).
        let both = vec![row0.clone(), row1.clone()];
        tiles.plan_with_rail(
            both.clone(),
            vec![preview.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(
            tiles.reveal_page(&probe, &both),
            PageReveal::Complete(vec![(&row0, &100u32)]),
            "already-sharp page must never downgrade back to blurry preview when a new row scrolls in"
        );
        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn visible_and_ahead_requests_split_so_text_layer_dispatches_before_read_ahead() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        let visible = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 1000,
            raster: (512, 512),
            rect: [0, 0, 512, 512],
        };
        let ahead = TileKey {
            page: 2,
            ..visible.clone()
        };
        tiles.plan_ahead(vec![visible.clone()], vec![ahead.clone()], &mut ledger);
        // Priority 1: next_visible_request dispatches visible tile only, never ahead tile.
        assert_eq!(
            tiles.next_visible_request(1, &ledger),
            Some(visible.clone())
        );
        assert_eq!(tiles.next_visible_request(2, &ledger), None);
        assert_eq!(tiles.in_flight_len(), 1);
        assert_eq!(tiles.wanted_in_flight(), 1);

        // Once visible tile completes, wanted_in_flight() == 0 && missing() == 0 so
        // send_requests dispatches page text BEFORE calling next_ahead_request().
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(visible.clone())
        );
        tiles.uploaded(&visible, 10u32, &mut ledger);
        tiles.painted(&visible, &mut ledger);
        assert_eq!(tiles.wanted_in_flight(), 0);
        assert_eq!(tiles.missing(), 0);
        assert_eq!(tiles.next_visible_request(3, &ledger), None);
        // After text settles, next_ahead_request dispatches offscreen page 2.
        assert_eq!(tiles.next_ahead_request(4, &ledger), Some(ahead));
        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn memory_breakdown_splits_page_and_thumbnail_bytes() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        let page = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 1000,
            raster: (512, 512),
            rect: [0, 0, 512, 512],
        };
        let thumb = TileKey {
            raster: (128, 160),
            rect: [0, 0, 128, 160],
            ..page.clone()
        };
        tiles.plan_with_rail(
            vec![page.clone()],
            Vec::new(),
            vec![thumb.clone()],
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_visible_request(1, &ledger), Some(page.clone()));
        assert_eq!(tiles.next_rail_request(2, &ledger), Some(thumb.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(page.clone())
        );
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(thumb.clone())
        );
        tiles.uploaded(&page, 1u32, &mut ledger);
        tiles.uploaded(&thumb, 2u32, &mut ledger);
        tiles.painted(&page, &mut ledger);
        tiles.painted(&thumb, &mut ledger);

        let breakdown = tiles.memory_breakdown();
        assert_eq!(breakdown.page_cpu_bytes, page.bytes());
        assert_eq!(breakdown.thumbnail_cpu_bytes, thumb.bytes());
        assert_eq!(
            breakdown.page_cpu_bytes + breakdown.thumbnail_cpu_bytes,
            ledger.cpu()
        );

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn unpainted_read_ahead_retained_tile_never_bypasses_complete_reveal() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        let page1 = key(1, 1, 1.0, 0);
        let page2_keys: Vec<TileKey> = grid(1024, 1024, [0, 0, 1024, 1024], 512)
            .into_iter()
            .map(|rect| TileKey {
                document: 1,
                revision: Arc::from("r1"),
                appearance: 0,
                page: 2,
                rotation: 0,
                scale: 1024,
                raster: (1024, 1024),
                rect,
            })
            .collect();
        let probe2 = TileKey {
            rect: [0, 0, 0, 0],
            ..page2_keys[0].clone()
        };

        // Read ahead only tile 0 of page 2 while viewing page 1; tile 0 decodes
        // offscreen (UploadPending, painted == 0), then turns Retained on replan.
        tiles.plan_ahead(
            vec![page1.clone()],
            vec![page2_keys[0].clone()],
            &mut ledger,
        );
        assert_eq!(tiles.next_request(1, &ledger), Some(page1.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(page1.clone())
        );
        tiles.uploaded(&page1, 1, &mut ledger);
        tiles.painted(&page1, &mut ledger);
        tiles.frame_painted(&mut ledger);

        assert_eq!(tiles.next_request(2, &ledger), Some(page2_keys[0].clone()));
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(page2_keys[0].clone())
        );
        tiles.uploaded(&page2_keys[0], 20, &mut ledger);
        // Replan without page 2 turns the unpainted UploadPending tile into Retained.
        tiles.plan(vec![page1.clone()], &mut ledger);
        tiles.frame_painted(&mut ledger);

        // User turns to page 2: 1 tile is Retained (never painted), 3 are still decoding.
        tiles.plan(page2_keys.clone(), &mut ledger);
        assert!(
            !tiles.has_painted_same_raster(&probe2),
            "unpainted read-ahead Retained tile must not count as already painted"
        );
        assert_eq!(
            tiles.reveal_page(&probe2, &page2_keys),
            PageReveal::Shell,
            "page turn with only 1 unpainted read-ahead tile ready must never paint a patchwork"
        );

        // Deliver the remaining 3 tiles one by one: 0 partial visible tile frames!
        let mut partial_frames = 0usize;
        let mut generation = 3u64;
        while let Some(req) = tiles.next_visible_request(generation, &ledger) {
            assert_eq!(
                tiles.delivered(generation, true, &mut ledger),
                Delivery::Ready(req.clone())
            );
            tiles.uploaded(&req, 20 + generation as u32, &mut ledger);
            generation += 1;
            if let PageReveal::Complete(shown) = tiles.reveal_page(&probe2, &page2_keys)
                && shown.len() < page2_keys.len()
            {
                partial_frames += 1;
            }
        }
        assert_eq!(partial_frames, 0, "must have 0 partial visible tile frames");
        assert!(matches!(
            tiles.reveal_page(&probe2, &page2_keys),
            PageReveal::Complete(ref shown) if shown.len() == page2_keys.len()
        ));

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn partially_evicted_older_page_never_paints_patchwork_on_return() {
        // Pool holds six padded tile copies, tight enough to evict
        // part of page 1 when page 2 enters.
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 3 * PADDED_512_BYTES,
            gpu_bytes: 3 * PADDED_512_BYTES,
            in_flight: 4,
            read_ahead: false,
            read_ahead_pages: 0,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let make_page = |page: u32| -> Vec<TileKey> {
            (0..2)
                .map(|x| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page,
                    rotation: 0,
                    scale: 1024,
                    raster: (1024, 512),
                    rect: [x * 512, 0, 512, 512],
                })
                .collect()
        };
        let page1 = make_page(1);
        let page2 = make_page(2);
        let probe1 = TileKey {
            rect: [0, 0, 0, 0],
            ..page1[0].clone()
        };

        // Paint page 1 completely on frame 1 (2 MiB CPU + 2 MiB GPU = 4 MiB).
        tiles.plan(page1.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        tiles.frame_painted(&mut ledger);

        // Turn to page 2 (4 MiB combined): sheds 1 of page 1's 2 retained tiles.
        tiles.plan(page2.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 2);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);

        // Return to page 1: 1 tile survived as Retained from an older visit, 1 must decode.
        tiles.plan(page1.clone(), &mut ledger);
        assert!(
            !tiles.all_ready(&page1),
            "at least one tile of page 1 should have been evicted"
        );
        assert!(
            !tiles.has_painted_same_raster(&probe1),
            "offscreen Retained tile from an earlier visit must not trigger patchwork reveal"
        );
        assert_eq!(
            tiles.reveal_page(&probe1, &page1),
            PageReveal::Shell,
            "returning to a partially evicted page must wait for all visible tiles"
        );

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn incoming_row_on_already_sharp_page_reveals_whole_row_without_patchwork() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        let make = |x: u32, y: u32| TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 1024,
            raster: (1024, 1024),
            rect: [x, y, 512, 512],
        };
        let row0 = vec![make(0, 0), make(512, 0)];
        let row1 = [make(0, 512), make(512, 512)];
        let probe = TileKey {
            rect: [0, 0, 0, 0],
            ..row0[0].clone()
        };

        // Paint row 0 completely on screen (settle paints + advances frame once).
        tiles.plan(row0.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);

        // Scroll down so row 1 enters. Tile 0 of row 1 finishes first.
        let both = vec![
            row0[0].clone(),
            row0[1].clone(),
            row1[0].clone(),
            row1[1].clone(),
        ];
        tiles.plan(both.clone(), &mut ledger);
        assert_eq!(
            tiles.next_visible_request(2, &ledger),
            Some(row1[0].clone())
        );
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(row1[0].clone())
        );
        tiles.uploaded(&row1[0], 50, &mut ledger);

        // While row1[1] is still decoding, keep row0 sharp and hold row1[0] offscreen
        // so row 1 does not pop in one tile at a time.
        let PageReveal::Complete(shown) = tiles.reveal_page(&probe, &both) else {
            panic!("expected already-painted row0 to stay visible");
        };
        assert_eq!(
            shown.len(),
            2,
            "incoming row tile must wait until all visible tiles are ready"
        );
        assert!(shown.iter().all(|(k, _)| k.rect[1] == 0));

        // Once row1[1] finishes, all 4 tiles reveal together in one frame.
        assert_eq!(
            tiles.next_visible_request(3, &ledger),
            Some(row1[1].clone())
        );
        assert_eq!(
            tiles.delivered(3, true, &mut ledger),
            Delivery::Ready(row1[1].clone())
        );
        tiles.uploaded(&row1[1], 51, &mut ledger);
        let PageReveal::Complete(all_shown) = tiles.reveal_page(&probe, &both) else {
            panic!("expected full 4-tile reveal");
        };
        assert_eq!(all_shown.len(), 4);

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn ahead_admission_is_whole_page_atomic_and_ignores_rail_overscan_bytes() {
        // Large tier pool (~960 MiB share). One 2x Retina page = 16 MiB CPU (15 full
        // 512x512 tiles + 4 small 256x512 edge tiles = 17 MiB CPU).
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        tiles.set_read_ahead(ReadAhead::Paged(None));
        let page_tiles = |page: u32| -> Vec<TileKey> {
            grid(1792, 2560, [0, 0, 1792, 2560], 512)
                .into_iter()
                .map(|rect| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page,
                    rotation: 0,
                    scale: 1792,
                    raster: (1792, 2560),
                    rect,
                })
                .collect()
        };
        let page10 = page_tiles(10);
        let page11 = page_tiles(11);
        let page9 = page_tiles(9);
        let page12 = page_tiles(12);
        // 16 rail_overscan thumbnails (4 MiB) must NOT steal budget from viewport ahead.
        let rail_overscan: Vec<TileKey> = (1..=16)
            .map(|p| TileKey {
                document: 1,
                revision: Arc::from("r1"),
                appearance: 0,
                page: p,
                rotation: 0,
                scale: 256,
                raster: (256, 256),
                rect: [0, 0, 256, 256],
            })
            .collect();

        let mut ahead = Vec::new();
        ahead.extend(page11.iter().cloned());
        ahead.extend(page9.iter().cloned());
        ahead.extend(page12.iter().cloned());

        tiles.plan_with_rail(
            page10.clone(),
            Vec::new(),
            rail_overscan,
            ahead,
            &mut ledger,
        );
        // Both complete neighbours (page 11 and page 9) MUST be admitted whole (100%
        // of their tiles), while page 12 (which would exceed 2x headroom cap) must be
        // skipped atomically (0 tiles admitted, never Swiss-cheesed with small edge tiles).
        let admitted_p11 = page11
            .iter()
            .filter(|k| tiles.entries.contains_key(*k))
            .count();
        let admitted_p9 = page9
            .iter()
            .filter(|k| tiles.entries.contains_key(*k))
            .count();
        let admitted_p12 = page12
            .iter()
            .filter(|k| tiles.entries.contains_key(*k))
            .count();
        assert_eq!(admitted_p11, page11.len(), "N+1 must be admitted whole");
        assert_eq!(admitted_p9, page9.len(), "N-1 must be admitted whole");
        assert_eq!(
            admitted_p12, 0,
            "N+2 beyond cap must have 0 tiles admitted (never partial Swiss-cheese)"
        );
        assert!(ledger.used() <= ledger.share());

        // Under tight memory pressure (Small 4 GiB pool split across 2 windows = 96 MiB
        // share), whole-page admission admits at most what fits inside ledger.share()
        // without partial pages and without delaying visible tiles.
        let pool = crate::ledger::Pool::new(Policy::for_memory(Some(4 * 1024 * 1024 * 1024)));
        let mut tight = pool.join();
        let _other_window = pool.join();
        assert_eq!(tight.share(), 96 << 20);
        let mut tight_tiles = Tiles::<u32>::default();
        tight_tiles.set_read_ahead(ReadAhead::Paged(None));
        let mut tight_ahead = Vec::new();
        tight_ahead.extend(page11.iter().cloned());
        tight_ahead.extend(page9.iter().cloned());
        tight_tiles.plan_ahead(page10.clone(), tight_ahead, &mut tight);
        let tight_p11 = page11
            .iter()
            .filter(|k| tight_tiles.entries.contains_key(*k))
            .count();
        let tight_p9 = page9
            .iter()
            .filter(|k| tight_tiles.entries.contains_key(*k))
            .count();
        assert!(
            tight_p11 == 0 || tight_p11 == page11.len(),
            "N+1 under pressure must be all-or-nothing, got {tight_p11}/{}",
            page11.len()
        );
        assert!(
            tight_p9 == 0 || tight_p9 == page9.len(),
            "N-1 under pressure must be all-or-nothing, got {tight_p9}/{}",
            page9.len()
        );
        assert_eq!(tight_tiles.missing(), 0, "visible page never delayed");
        assert!(tight.used() <= tight.share());

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
        tight_tiles.close(&mut tight);
        tight_tiles.frame_painted(&mut tight);
        tight_tiles.frame_painted(&mut tight);
        assert!(tight.is_empty());
    }

    #[test]
    fn paged_next_page_ignores_underlay_drops_behind_and_never_skips_order() {
        // 307% zoom on 1400x1035 @ 2x Retina -> 24 full 512x512 tiles (~24.19 MiB CPU)
        // plus one 2048-cap whole-page underlay (~11.27 MiB CPU).
        let page_tiles = |page: u32| -> Vec<TileKey> {
            grid(3072, 2048, [0, 0, 3072, 2048], 512)
                .into_iter()
                .map(|rect| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page,
                    rotation: 0,
                    scale: 307,
                    raster: (3072, 4362),
                    rect,
                })
                .collect()
        };
        let base_key = |page: u32| TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page,
            rotation: 0,
            scale: 2048,
            raster: (1442, 2048),
            rect: [0, 0, 1442, 2048],
        };
        let p3 = page_tiles(3);
        let p4 = page_tiles(4);
        let p5 = page_tiles(5);
        assert_eq!(p4.len(), 24);

        // 1. Large tier: with page 3 already cached AND page 4's underlay present,
        // page 5 (24 tiles) MUST still be admitted whole (underlay never counts into cap).
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        tiles.set_read_ahead(ReadAhead::Paged(None));
        tiles.plan_with_bases(
            p3.clone(),
            vec![],
            vec![],
            p4.clone(),
            vec![base_key(3)],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        let mut ahead = p5.clone();
        ahead.extend(p3.iter().cloned());
        tiles.plan_with_bases(
            p4.clone(),
            vec![],
            vec![],
            ahead,
            vec![base_key(4)],
            &mut ledger,
        );
        assert_eq!(
            p5.iter().filter(|k| tiles.entries.contains_key(*k)).count(),
            p5.len(),
            "coming page 5 must be admitted whole even with page 3 and page 4 underlay present"
        );
        assert_eq!(
            p3.iter().filter(|k| tiles.entries.contains_key(*k)).count(),
            p3.len(),
            "large tier still retains behind page 3 alongside page 5"
        );
        assert!(tiles.entries.contains_key(&base_key(4)));
        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());

        // 2. Small (4 GiB) tier: no rise beyond 1 next view; behind page gives way
        // and drains before next page is admitted.
        let mut small = Ledger::new(Policy::for_memory(Some(4 * 1024 * 1024 * 1024)));
        let mut small_tiles = Tiles::<u32>::default();
        small_tiles.set_read_ahead(ReadAhead::Paged(None));
        small_tiles.plan_with_bases(
            p3.clone(),
            vec![],
            vec![],
            p4.clone(),
            vec![base_key(3)],
            &mut small,
        );
        settle(&mut small_tiles, &mut small, 100);
        let mut both = p5.clone();
        both.extend(p3.iter().cloned());
        small_tiles.plan_with_bases(
            p4.clone(),
            vec![],
            vec![],
            both,
            vec![base_key(4)],
            &mut small,
        );
        assert_eq!(
            p5.iter()
                .filter(|k| small_tiles.entries.contains_key(*k))
                .count(),
            p5.len(),
            "4 GiB tier must admit coming page 5 whole"
        );
        assert!(
            p3.iter()
                .all(|k| !small_tiles.entries.get(k).is_some_and(|e| e.ahead)),
            "4 GiB tier must not keep behind page 3 as read-ahead beyond one next view"
        );
        assert!(small.used() <= small.share());
        small_tiles.close(&mut small);
        small_tiles.frame_painted(&mut small);
        small_tiles.frame_painted(&mut small);
        assert!(small.is_empty());

        // 3. No page out of order: when the coming page (24 tiles) does not fit in
        // ledger.share(), a smaller later/passed group MUST NOT be admitted in its place.
        let pool = crate::ledger::Pool::new(Policy::for_memory(Some(4 * 1024 * 1024 * 1024)));
        let mut tight = pool.join();
        let _other = pool.join();
        assert_eq!(tight.share(), 96 << 20);
        let mut order_tiles = Tiles::<u32>::default();
        order_tiles.set_read_ahead(ReadAhead::Paged(None));
        let small_passed: Vec<TileKey> = grid(1024, 1024, [0, 0, 1024, 1024], 512)
            .into_iter()
            .map(|rect| TileKey {
                document: 1,
                revision: Arc::from("r1"),
                appearance: 0,
                page: 2,
                rotation: 0,
                scale: 307,
                raster: (1024, 1024),
                rect,
            })
            .collect();
        let mut ordered_ahead = p5.clone();
        ordered_ahead.extend(small_passed.iter().cloned());
        // Fill visible p4 (48.38 MiB combined): p5 needs another 48.38 MiB -> 96.76 > 96 MiB,
        // while small_passed only needs ~8 MiB. small_passed must NOT jump ahead of p5.
        order_tiles.plan_ahead(p4.clone(), ordered_ahead, &mut tight);
        assert_eq!(
            p5.iter()
                .filter(|k| order_tiles.entries.contains_key(*k))
                .count(),
            0
        );
        assert_eq!(
            small_passed
                .iter()
                .filter(|k| order_tiles.entries.contains_key(*k))
                .count(),
            0,
            "later/smaller passed page must never be admitted when the coming page does not fit"
        );
        order_tiles.close(&mut tight);
        order_tiles.frame_painted(&mut tight);
        order_tiles.frame_painted(&mut tight);
        assert!(tight.is_empty());
    }

    #[test]
    fn paged_4k_window_scales_ahead_cap_above_64_mib_and_respects_4g_tier() {
        // 4K window (3840x2160 physical px) -> 40 tiles (~40.32 MiB CPU / 80.64 MiB combined).
        let page_4k = |page: u32| -> Vec<TileKey> {
            grid(4096, 2560, [0, 0, 3840, 2160], 512)
                .into_iter()
                .map(|rect| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page,
                    rotation: 0,
                    scale: 307,
                    raster: (4096, 5816),
                    rect,
                })
                .collect()
        };
        let p4 = page_4k(4);
        let p5 = page_4k(5);
        let p3 = page_4k(3);
        assert_eq!(p4.len(), 40);

        // Large tier: both next (40.32 MiB) and behind (40.32 MiB) = 80.64 MiB CPU (> old 64 MiB cap).
        let mut large = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        tiles.set_read_ahead(ReadAhead::Paged(None));
        let mut ahead = p5.clone();
        ahead.extend(p3.iter().cloned());
        tiles.plan_ahead(p4.clone(), ahead, &mut large);
        assert_eq!(
            p5.iter().filter(|k| tiles.entries.contains_key(*k)).count(),
            p5.len(),
            "4K next page must be admitted whole on large tier"
        );
        assert_eq!(
            p3.iter().filter(|k| tiles.entries.contains_key(*k)).count(),
            p3.len(),
            "4K behind page must also fit when cap scales with view size"
        );
        assert!(large.used() <= large.share());
        tiles.close(&mut large);
        tiles.frame_painted(&mut large);
        tiles.frame_painted(&mut large);
        assert!(large.is_empty());

        // Small (4 GiB, 192 MiB share): page 3 painted (80.64 MiB) + page 4 (80.64 MiB) leaves
        // no room for page 5 until page 3 drains; page 3 is retired, 2 frames drain it and set
        // needs_plan(), then page 5 is admitted whole inside 192 MiB.
        let mut small = Ledger::new(Policy::for_memory(Some(4 * 1024 * 1024 * 1024)));
        let mut small_tiles = Tiles::<u32>::default();
        small_tiles.set_read_ahead(ReadAhead::Paged(None));
        small_tiles.plan_ahead(p3.clone(), p4.clone(), &mut small);
        settle(&mut small_tiles, &mut small, 1);
        let mut ahead_both = p5.clone();
        ahead_both.extend(p3.iter().cloned());
        small_tiles.plan_ahead(p4.clone(), ahead_both.clone(), &mut small);
        // Page 3 was painted, so it moves to draining; once drained, replan admits page 5 whole.
        small_tiles.frame_painted(&mut small);
        small_tiles.frame_painted(&mut small);
        assert!(
            small_tiles.needs_plan() || p5.iter().all(|k| small_tiles.entries.contains_key(k)),
            "draining page 3 must trigger replan so 4K page 5 admits immediately"
        );
        small_tiles.plan_ahead(p4.clone(), ahead_both, &mut small);
        assert_eq!(
            p5.iter()
                .filter(|k| small_tiles.entries.contains_key(*k))
                .count(),
            p5.len(),
            "4K next page must be admitted whole on 4 GiB tier after page behind drains"
        );
        assert_eq!(
            p3.iter()
                .filter(|k| small_tiles.entries.contains_key(*k))
                .count(),
            0,
            "4 GiB tier must drop page behind to stay at one next view"
        );
        assert!(small.used() <= small.share());
        small_tiles.close(&mut small);
        small_tiles.frame_painted(&mut small);
        small_tiles.frame_painted(&mut small);
        assert!(small.is_empty());
    }

    #[test]
    fn paged_cover_to_spread_and_spread_to_single_last_page_reserve_coming_row_atomically() {
        // 20 full 512x512 tiles per page = 20 MiB CPU / 40 MiB combined.
        let page_tiles = |page: u32| -> Vec<TileKey> {
            grid(2048, 2560, [0, 0, 2048, 2560], 512)
                .into_iter()
                .map(|rect| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page,
                    rotation: 0,
                    scale: 2048,
                    raster: (2048, 2560),
                    rect,
                })
                .collect()
        };
        let p1 = page_tiles(1);
        let p2 = page_tiles(2);
        let p3 = page_tiles(3);
        let p4 = page_tiles(4);
        assert_eq!(p1.len(), 20);

        // 1a. Single cover page -> coming 2-page spread on 4 GiB tier (192 MiB share,
        // ahead_views == 1): viewport_cpu is only 20 MiB (ahead_cap_cpu = 25 MiB),
        // yet the whole coming spread (p2 + p3 = 40 MiB CPU / 80 MiB combined) must
        // be admitted together as one primary group inside 192 MiB.
        let mut small = Ledger::new(Policy::for_memory(Some(4 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        let mut spread_ahead = p2.clone();
        spread_ahead.extend(p3.iter().cloned());
        tiles.set_read_ahead(ReadAhead::Paged(Some(spread_ahead.len())));
        tiles.plan_ahead(p1.clone(), spread_ahead.clone(), &mut small);
        assert_eq!(
            p2.iter().filter(|k| tiles.entries.contains_key(*k)).count(),
            p2.len(),
            "left page of coming spread after single cover must be admitted whole"
        );
        assert_eq!(
            p3.iter().filter(|k| tiles.entries.contains_key(*k)).count(),
            p3.len(),
            "right page of coming spread after single cover must be admitted whole"
        );
        assert!(small.used() <= small.share());
        tiles.close(&mut small);
        tiles.frame_painted(&mut small);
        tiles.frame_painted(&mut small);
        assert!(small.is_empty());

        // 1b. Cover -> coming 2-page spread when only half the spread fits in share
        // (2 windows sharing 4 GiB pool -> 96 MiB share; cover=40 MiB, p2=40 MiB fits,
        // p2+p3=80 MiB exceeds 96 MiB): must reserve atomically as one group (0 tiles,
        // never half a spread).
        let pool = crate::ledger::Pool::new(Policy::for_memory(Some(4 * 1024 * 1024 * 1024)));
        let mut tight = pool.join();
        let _other = pool.join();
        assert_eq!(tight.share(), 96 << 20);
        let mut tight_tiles = Tiles::<u32>::default();
        tight_tiles.set_read_ahead(ReadAhead::Paged(Some(spread_ahead.len())));
        tight_tiles.plan_ahead(p1.clone(), spread_ahead, &mut tight);
        assert_eq!(
            p2.iter()
                .filter(|k| tight_tiles.entries.contains_key(*k))
                .count(),
            0,
            "must not admit left half of a coming spread when the full spread does not fit"
        );
        assert_eq!(
            p3.iter()
                .filter(|k| tight_tiles.entries.contains_key(*k))
                .count(),
            0
        );
        tight_tiles.close(&mut tight);
        tight_tiles.frame_painted(&mut tight);
        tight_tiles.frame_painted(&mut tight);
        assert!(tight.is_empty());

        // 2. Two-page spread (p2, p3) -> single last page (p4) with cover (p1) behind:
        // on 4 GiB tier (ahead_views == 1), only the single coming page (p4) is primary
        // and admitted; the behind page (p1) must not inherit primary status from the
        // 2-page current view.
        let mut spread_view = p2.clone();
        spread_view.extend(p3.iter().cloned());
        let mut last_then_cover = p4.clone();
        last_then_cover.extend(p1.iter().cloned());

        let mut small_spread = Ledger::new(Policy::for_memory(Some(4 * 1024 * 1024 * 1024)));
        let mut spread_tiles = Tiles::<u32>::default();
        spread_tiles.set_read_ahead(ReadAhead::Paged(Some(p4.len())));
        spread_tiles.plan_ahead(
            spread_view.clone(),
            last_then_cover.clone(),
            &mut small_spread,
        );
        assert_eq!(
            p4.iter()
                .filter(|k| spread_tiles.entries.contains_key(*k))
                .count(),
            p4.len(),
            "single last page after a spread must be admitted whole"
        );
        assert_eq!(
            p1.iter()
                .filter(|k| spread_tiles.entries.contains_key(*k))
                .count(),
            0,
            "behind cover must not be treated as primary when current view is a 2-page spread"
        );
        assert!(small_spread.used() <= small_spread.share());
        spread_tiles.close(&mut small_spread);
        spread_tiles.frame_painted(&mut small_spread);
        spread_tiles.frame_painted(&mut small_spread);
        assert!(small_spread.is_empty());

        // On Large tier (ahead_views == 2), spread -> single last page admits coming p4
        // as primary and behind p1 as the second row.
        let mut large = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut large_tiles = Tiles::<u32>::default();
        large_tiles.set_read_ahead(ReadAhead::Paged(Some(p4.len())));
        large_tiles.plan_ahead(spread_view, last_then_cover, &mut large);
        assert_eq!(
            p4.iter()
                .filter(|k| large_tiles.entries.contains_key(*k))
                .count(),
            p4.len()
        );
        assert_eq!(
            p1.iter()
                .filter(|k| large_tiles.entries.contains_key(*k))
                .count(),
            p1.len()
        );
        large_tiles.close(&mut large);
        large_tiles.frame_painted(&mut large);
        large_tiles.frame_painted(&mut large);
        assert!(large.is_empty());
    }

    #[test]
    fn incoming_row_reveals_as_soon_as_its_row_is_complete_without_waiting_for_later_rows() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        let make = |x: u32, y: u32| TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 1024,
            raster: (1024, 1536),
            rect: [x, y, 512, 512],
        };
        let row0 = [make(0, 0), make(512, 0)];
        let row1 = [make(0, 512), make(512, 512)];
        let row2 = [make(0, 1024), make(512, 1024)];
        let probe = TileKey {
            rect: [0, 0, 0, 0],
            ..row0[0].clone()
        };

        // Paint row 0 completely on screen.
        tiles.plan(row0.to_vec(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);

        // Steady scrolling exposes row 1 AND row 2 before either finishes decoding.
        let three_rows = vec![
            row0[0].clone(),
            row0[1].clone(),
            row1[0].clone(),
            row1[1].clone(),
            row2[0].clone(),
            row2[1].clone(),
        ];
        tiles.plan(three_rows.clone(), &mut ledger);

        // First tile of row 1 finishes: must stay hidden (no horizontal patchwork).
        assert_eq!(
            tiles.next_visible_request(2, &ledger),
            Some(row1[0].clone())
        );
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(row1[0].clone())
        );
        tiles.uploaded(&row1[0], 60, &mut ledger);
        assert!(
            !tiles.row_can_be_shown_in_plan(&row1[0]),
            "half-decoded row 1 must not wake paint"
        );
        let PageReveal::Complete(shown) = tiles.reveal_page(&probe, &three_rows) else {
            panic!("expected row0 to remain visible");
        };
        assert_eq!(shown.len(), 2, "half-decoded row 1 must stay hidden");

        // Second tile of row 1 finishes while row 2 has 0 ready tiles:
        // row 1 must reveal immediately (all 4 tiles of row 0 + row 1) without waiting for row 2.
        assert_eq!(
            tiles.next_visible_request(3, &ledger),
            Some(row1[1].clone())
        );
        assert_eq!(
            tiles.delivered(3, true, &mut ledger),
            Delivery::Ready(row1[1].clone())
        );
        tiles.uploaded(&row1[1], 61, &mut ledger);
        assert!(
            tiles.row_can_be_shown_in_plan(&row1[1]),
            "completing row 1 on an already-sharp page must wake paint once"
        );
        assert_eq!(tiles.page_ready_summary(&three_rows), (false, 2));
        let PageReveal::Complete(with_row1) = tiles.reveal_page(&probe, &three_rows) else {
            panic!("expected row0 + complete row1 to reveal");
        };
        assert_eq!(
            with_row1.len(),
            4,
            "complete row 1 must reveal even while row 2 is still decoding"
        );
        assert!(with_row1.iter().all(|(k, _)| k.rect[1] <= 512));

        // First tile of row 2 finishes: row 2 stays hidden until its second tile arrives.
        assert_eq!(
            tiles.next_visible_request(4, &ledger),
            Some(row2[0].clone())
        );
        assert_eq!(
            tiles.delivered(4, true, &mut ledger),
            Delivery::Ready(row2[0].clone())
        );
        tiles.uploaded(&row2[0], 62, &mut ledger);
        let PageReveal::Complete(still_two_rows) = tiles.reveal_page(&probe, &three_rows) else {
            panic!("expected row0 + row1 to remain visible");
        };
        assert_eq!(
            still_two_rows.len(),
            4,
            "half-decoded row 2 must stay hidden"
        );

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn row_can_be_shown_in_plan_ignores_first_partial_page_and_read_ahead() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        let make = |x: u32, y: u32| TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 1024,
            raster: (1024, 1536),
            rect: [x, y, 512, 512],
        };
        let row0 = [make(0, 0), make(512, 0)];
        let row1 = [make(0, 512), make(512, 512)];
        let row2 = [make(0, 1024), make(512, 1024)];
        let visible = vec![
            row0[0].clone(),
            row0[1].clone(),
            row1[0].clone(),
            row1[1].clone(),
        ];
        let ahead = vec![row2[0].clone(), row2[1].clone()];
        tiles.plan_ahead(visible.clone(), ahead.clone(), &mut ledger);

        // First appearance: completing row 0 while row 1 is still missing must not wake paint.
        assert_eq!(
            tiles.next_visible_request(1, &ledger),
            Some(row0[0].clone())
        );
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(row0[0].clone())
        );
        tiles.uploaded(&row0[0], 1, &mut ledger);
        assert!(!tiles.row_can_be_shown_in_plan(&row0[0]));
        assert_eq!(tiles.page_ready_summary(&visible), (false, 0));

        assert_eq!(
            tiles.next_visible_request(2, &ledger),
            Some(row0[1].clone())
        );
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(row0[1].clone())
        );
        tiles.uploaded(&row0[1], 2, &mut ledger);
        assert_eq!(tiles.page_ready_summary(&visible), (false, 1));
        assert!(
            !tiles.row_can_be_shown_in_plan(&row0[1]),
            "a first partly-drawn page must not wake paint before all visible rows are ready"
        );

        assert_eq!(
            tiles.next_visible_request(3, &ledger),
            Some(row1[0].clone())
        );
        assert_eq!(
            tiles.delivered(3, true, &mut ledger),
            Delivery::Ready(row1[0].clone())
        );
        tiles.uploaded(&row1[0], 3, &mut ledger);
        assert!(!tiles.row_can_be_shown_in_plan(&row1[0]));

        // Finishing the last visible tile completes the first page and wakes paint.
        assert_eq!(
            tiles.next_visible_request(4, &ledger),
            Some(row1[1].clone())
        );
        assert_eq!(
            tiles.delivered(4, true, &mut ledger),
            Delivery::Ready(row1[1].clone())
        );
        tiles.uploaded(&row1[1], 4, &mut ledger);
        assert_eq!(tiles.page_ready_summary(&visible), (true, 2));
        assert!(tiles.row_can_be_shown_in_plan(&row1[1]));

        // Paint the first two rows, then finish off-screen read-ahead row 2: never wakes paint.
        for key in &visible {
            tiles.painted(key, &mut ledger);
        }
        tiles.frame_painted(&mut ledger);
        assert_eq!(tiles.next_ahead_request(5, &ledger), Some(row2[0].clone()));
        assert_eq!(
            tiles.delivered(5, true, &mut ledger),
            Delivery::Ready(row2[0].clone())
        );
        tiles.uploaded(&row2[0], 5, &mut ledger);
        assert_eq!(tiles.next_ahead_request(6, &ledger), Some(row2[1].clone()));
        assert_eq!(
            tiles.delivered(6, true, &mut ledger),
            Delivery::Ready(row2[1].clone())
        );
        tiles.uploaded(&row2[1], 6, &mut ledger);
        assert!(
            !tiles.row_can_be_shown_in_plan(&row2[1]),
            "off-screen read-ahead row must not wake paint"
        );

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn painted_charges_gpu_for_unpainted_retained_and_adopted_tiles() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 * 1024 * 1024 * 1024)));
        let mut tiles = Tiles::<u32>::default();
        let key_a = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 512,
            raster: (512, 512),
            rect: [0, 0, 512, 512],
        };
        let key_b = TileKey {
            page: 2,
            ..key_a.clone()
        };

        // Case 1: Tile becomes UploadPending, leaves plan -> Retained with gpu == 0,
        // then returns to plan and is painted. GPU must be charged once and drained cleanly.
        tiles.plan(vec![key_a.clone()], &mut ledger);
        assert_eq!(tiles.next_visible_request(1, &ledger), Some(key_a.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(key_a.clone())
        );
        tiles.uploaded(&key_a, 10, &mut ledger);
        assert_eq!(ledger.gpu(), 0, "unpainted tile must not charge GPU yet");

        // Move plan to page 2 before painting page 1: key_a becomes Retained with gpu == 0.
        tiles.plan(vec![key_b.clone()], &mut ledger);
        assert_eq!(ledger.gpu(), 0);

        // Return to page 1 and paint key_a.
        tiles.plan(vec![key_a.clone()], &mut ledger);
        tiles.painted(&key_a, &mut ledger);
        assert_eq!(
            ledger.gpu(),
            key_a.bytes(),
            "first paint of a Retained tile with gpu == 0 must charge GPU"
        );
        // Painting again on a later frame must not double-charge GPU.
        tiles.frame_painted(&mut ledger);
        tiles.painted(&key_a, &mut ledger);
        assert_eq!(ledger.gpu(), key_a.bytes());

        // Case 2: adopt_stand_ins carries an unpainted UploadPending tile as Retained (gpu == 0);
        // painting it as a stand-in must charge its GPU bytes once.
        let mut prev = Tiles::<u32>::default();
        prev.plan(vec![key_b.clone()], &mut ledger);
        assert_eq!(prev.next_visible_request(2, &ledger), Some(key_b.clone()));
        assert_eq!(
            prev.delivered(2, true, &mut ledger),
            Delivery::Ready(key_b.clone())
        );
        prev.uploaded(&key_b, 20, &mut ledger);
        assert_eq!(ledger.gpu(), key_a.bytes());

        let mut next = Tiles::<u32>::default();
        let mut leftover = next.adopt_stand_ins(prev, 2, None, 2, &mut ledger);
        let adopted_b = TileKey {
            document: 2,
            ..key_b.clone()
        };
        next.painted(&adopted_b, &mut ledger);
        assert_eq!(
            ledger.gpu(),
            key_a.bytes() + adopted_b.bytes(),
            "first paint of an adopted unpainted Retained tile must charge GPU"
        );
        // Second paint must not double-charge.
        next.painted(&adopted_b, &mut ledger);
        assert_eq!(ledger.gpu(), key_a.bytes() + adopted_b.bytes());

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        leftover.close(&mut ledger);
        leftover.frame_painted(&mut ledger);
        leftover.frame_painted(&mut ledger);
        next.close(&mut ledger);
        next.frame_painted(&mut ledger);
        next.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn rapid_zoom_burst_sheds_superseded_stand_in_groups_and_keeps_active_group_whole() {
        // Constrained 1 GB tier (96 MiB combined share): 16 tiles per zoom = 16 MiB CPU + 16 MiB GPU = 32 MiB.
        // Without R05.1, 8 zoom steps would protect all older rasters as stand-ins and exhaust the 96 MiB share.
        // With R05.1, only the single winning stand-in group is protected; older zoom steps shed immediately.
        let mut ledger = Ledger::new(Policy::CONSTRAINED);
        let mut tiles = Tiles::<u32>::default();
        let zoom_tiles = |scale: u64| -> Vec<TileKey> {
            grid(2048, 2048, [0, 0, 2048, 2048], 512)
                .into_iter()
                .map(|rect| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page: 1,
                    rotation: 0,
                    scale,
                    raster: (2048, 2048),
                    rect,
                })
                .collect()
        };

        let mut next_gen = 1u64;
        let mut last_settled_scale = 0u64;
        for step in 1..=8u64 {
            let scale = 1000 + step * 100;
            let wanted = zoom_tiles(scale);
            let probe = TileKey {
                rect: [0, 0, 0, 0],
                ..wanted[0].clone()
            };
            tiles.plan(wanted.clone(), &mut ledger);
            // Every wanted tile must be admitted (never starved by superseded stand-ins).
            assert_eq!(
                tiles.missing(),
                0,
                "zoom step {step} must reserve all visible tiles without starvation"
            );
            if step > 1 {
                // Before the new zoom finishes, the previous zoom's stand-in group must survive whole.
                let PageReveal::StandIns(stand_ins) = tiles.reveal_page(&probe, &wanted) else {
                    panic!(
                        "zoom step {step} must keep winning stand-in group instead of flashing blank"
                    );
                };
                assert_eq!(
                    stand_ins.len(),
                    wanted.len(),
                    "zoom step {step} winning stand-in group must remain complete"
                );
                assert!(
                    stand_ins.iter().all(|(k, _)| k.scale == last_settled_scale),
                    "zoom step {step} must display the most recent painted raster ({last_settled_scale})"
                );
            }
            // Complete and paint this zoom step, then advance two frames to drain retired older rasters.
            settle(&mut tiles, &mut ledger, next_gen);
            next_gen += 100;
            tiles.frame_painted(&mut ledger);
            last_settled_scale = scale;

            // Older superseded zoom rasters must shed once budget pressure hits (never
            // accumulating all 8 zoom steps): active (32 MiB) + winning stand-in (32 MiB)
            // + <=16 MiB spare headroom <= 80 MiB, and scales >=3 steps old are 100% gone.
            if step >= 4 {
                let old_scale = 1000 + (step - 3) * 100;
                assert!(
                    !tiles.entries.keys().any(|k| k.scale == old_scale),
                    "step {step} must have fully evicted superseded scale {old_scale}"
                );
            }
            assert!(
                ledger.used() <= 80 << 20,
                "step {step} exceeded bounded zoom burst footprint: used={} MiB / share={} MiB",
                ledger.used() >> 20,
                ledger.share() >> 20
            );
            assert!(ledger.used() <= ledger.share());
        }

        // Also test quick zoom bursts where step 2 is ready/painted, then a larger step 3
        // (24 tiles = 24 MiB CPU, 48 MiB headroom) is planned without settling:
        // shortfall = 64 + 24 + 48 - 96 = 40 MiB > 32 MiB, so ALL of step 1 sheds immediately
        // while step 2 (the single winning stand-in group) survives whole.
        let s1 = zoom_tiles(2000);
        tiles.plan(s1.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, next_gen);
        next_gen += 100;
        let s2 = zoom_tiles(2100);
        tiles.plan(s2.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, next_gen);
        let s3: Vec<TileKey> = grid(2048, 3072, [0, 0, 2048, 3072], 512)
            .into_iter()
            .map(|rect| TileKey {
                document: 1,
                revision: Arc::from("r1"),
                appearance: 0,
                page: 1,
                rotation: 0,
                scale: 2200,
                raster: (2048, 3072),
                rect,
            })
            .collect();
        tiles.plan(s3.clone(), &mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        let probe_s3 = TileKey {
            rect: [0, 0, 0, 0],
            ..s3[0].clone()
        };
        let PageReveal::StandIns(shown) = tiles.reveal_page(&probe_s3, &s3) else {
            panic!("step 3 must keep step 2 stand-ins");
        };
        assert_eq!(shown.len(), s2.len());
        assert!(shown.iter().all(|(k, _)| k.scale == 2100));
        assert!(
            !tiles.entries.keys().any(|k| k.scale == 2000),
            "superseded scale 2000 must be evicted while active stand-in 2100 survives"
        );

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn disk_thumbnail_never_answers_sharp_request_while_rail_keeps_it_and_engine_reuses_exact_hits()
    {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 << 30)));
        let mut tiles = Tiles::<u32>::default();
        let small = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 1.0_f64.to_bits(),
            raster: (128, 192),
            rect: [0, 0, 128, 192],
        };
        let probe = TileKey {
            rect: [0, 0, 0, 0],
            ..small.clone()
        };

        // Case 1: disk JPEG arrives first, painted in rail, then main view wants the exact key.
        assert!(tiles.insert_cached_thumbnail(small.clone(), 10, &mut ledger));
        tiles.painted(&small, &mut ledger);
        assert_eq!((ledger.cpu(), ledger.gpu()), (small.bytes(), small.bytes()));

        tiles.plan_with_rail(
            vec![small.clone()],
            vec![small.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert!(!tiles.all_ready(std::slice::from_ref(&small)));
        assert_eq!(
            tiles.reveal_page(&probe, std::slice::from_ref(&small)),
            PageReveal::Shell
        );
        assert!(!tiles.at_rest());
        assert_eq!(tiles.thumbnail_image(&small), Some((&small, &10)));
        assert_eq!(tiles.next_rail_request(1, &ledger), None);
        assert_eq!(tiles.next_visible_request(2, &ledger), Some(small.clone()));
        assert!(!tiles.is_thumbnail(&small));
        assert_eq!(tiles.thumbnail_image(&small), Some((&small, &10)));

        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(small.clone())
        );
        tiles.uploaded(&small, 20, &mut ledger);
        assert!(tiles.all_ready(std::slice::from_ref(&small)));
        assert_eq!(
            tiles.reveal_page(&probe, std::slice::from_ref(&small)),
            PageReveal::Complete(vec![(&small, &20)])
        );
        assert_eq!(tiles.thumbnail_image(&small), Some((&small, &20)));
        // Paint both main view and rail: sharp image charges GPU once, disk image drains once.
        tiles.painted(&small, &mut ledger);
        tiles.painted(&small, &mut ledger);
        assert_eq!(tiles.frame_painted(&mut ledger), Vec::<u32>::new());
        assert_eq!(tiles.frame_painted(&mut ledger), vec![10]);
        assert_eq!((ledger.cpu(), ledger.gpu()), (small.bytes(), small.bytes()));
        assert_eq!(ledger.leases(), 1);
        assert!(tiles.at_rest());

        // Case 2: exact engine hit (rendered for rail) is reused by main view without refetch.
        let page2 = TileKey {
            page: 2,
            ..small.clone()
        };
        let probe2 = TileKey {
            rect: [0, 0, 0, 0],
            ..page2.clone()
        };
        tiles.plan_with_rail(
            Vec::new(),
            vec![page2.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_rail_request(3, &ledger), Some(page2.clone()));
        assert_eq!(
            tiles.delivered(3, true, &mut ledger),
            Delivery::Ready(page2.clone())
        );
        tiles.uploaded(&page2, 30, &mut ledger);
        assert!(!tiles.insert_cached_thumbnail(page2.clone(), 99, &mut ledger));
        tiles.plan_with_rail(
            vec![page2.clone()],
            vec![page2.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_visible_request(4, &ledger), None);
        assert_eq!(
            tiles.reveal_page(&probe2, std::slice::from_ref(&page2)),
            PageReveal::Complete(vec![(&page2, &30)])
        );

        // Case 3: exact sharp request already in flight when disk JPEG arrives.
        let page3 = TileKey {
            page: 3,
            ..small.clone()
        };
        let probe3 = TileKey {
            rect: [0, 0, 0, 0],
            ..page3.clone()
        };
        tiles.plan_with_rail(
            vec![page3.clone()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_visible_request(5, &ledger), Some(page3.clone()));
        assert!(tiles.insert_cached_thumbnail(page3.clone(), 40, &mut ledger));
        assert!(!tiles.all_ready(std::slice::from_ref(&page3)));
        assert_eq!(
            tiles.reveal_page(&probe3, std::slice::from_ref(&page3)),
            PageReveal::Shell
        );
        assert_eq!(tiles.thumbnail_image(&page3), Some((&page3, &40)));
        assert_eq!(tiles.next_visible_request(6, &ledger), None);
        assert_eq!(
            tiles.delivered(5, true, &mut ledger),
            Delivery::Ready(page3.clone())
        );
        // Unpainted disk thumbnail is retired immediately on upload without leaking a lease.
        tiles.uploaded(&page3, 50, &mut ledger);
        assert_eq!(
            tiles.reveal_page(&probe3, std::slice::from_ref(&page3)),
            PageReveal::Complete(vec![(&page3, &50)])
        );
        assert_eq!(tiles.thumbnail_image(&page3), Some((&page3, &50)));

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn disk_thumbnail_under_constrained_budget_still_lets_sharp_page_make_progress() {
        let small = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 1.0_f64.to_bits(),
            raster: (128, 192),
            rect: [0, 0, 128, 192],
        };
        let probe = TileKey {
            rect: [0, 0, 0, 0],
            ..small.clone()
        };
        // Constrained ledger with room for just one tile.
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: small.bytes(),
            gpu_bytes: small.bytes(),
            in_flight: 1,
            read_ahead: false,
            read_ahead_pages: 0,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        assert!(tiles.insert_cached_thumbnail(small.clone(), 10, &mut ledger));
        tiles.painted(&small, &mut ledger);

        // Even while the rail keeps the disk thumbnail visible, the main view admits and
        // dispatches sharp pixels on the low-memory tier and returns to 1x bytes after drain.
        tiles.plan_with_rail(
            vec![small.clone()],
            vec![small.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.thumbnail_image(&small), Some((&small, &10)));
        assert_eq!(tiles.next_visible_request(1, &ledger), Some(small.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(small.clone())
        );
        tiles.uploaded(&small, 20, &mut ledger);
        assert_eq!(
            tiles.reveal_page(&probe, std::slice::from_ref(&small)),
            PageReveal::Complete(vec![(&small, &20)])
        );
        tiles.painted(&small, &mut ledger);
        tiles.frame_painted(&mut ledger);
        assert_eq!(tiles.frame_painted(&mut ledger), vec![10]);
        assert_eq!((ledger.cpu(), ledger.gpu()), (small.bytes(), small.bytes()));
        assert!(tiles.at_rest());

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn thumbnail_image_withholds_mismatched_rotation_and_keeps_same_turn_fallbacks() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 << 30)));
        let mut tiles = Tiles::<u32>::default();
        let upright = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 0.25_f64.to_bits(),
            raster: (128, 200),
            rect: [0, 0, 128, 200],
        };
        tiles.plan_with_rail(
            Vec::new(),
            vec![upright.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_rail_request(1, &ledger), Some(upright.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(upright.clone())
        );
        tiles.uploaded(&upright, 11, &mut ledger);
        tiles.painted(&upright, &mut ledger);

        // Also seed a disk thumbnail on page 2 at 0 degrees.
        let disk_upright = TileKey {
            page: 2,
            ..upright.clone()
        };
        assert!(tiles.insert_cached_thumbnail(disk_upright.clone(), 22, &mut ledger));

        // Hold 90-degree and same-size 180-degree demands: neither engine nor disk 0-degree
        // thumbnails may be returned for another turn.
        let turned_90 = TileKey {
            rotation: 90,
            raster: (200, 128),
            rect: [0, 0, 200, 128],
            ..upright.clone()
        };
        let turned_180 = TileKey {
            rotation: 180,
            ..upright.clone()
        };
        let disk_90 = TileKey {
            page: 2,
            ..turned_90.clone()
        };
        let disk_180 = TileKey {
            page: 2,
            ..turned_180.clone()
        };
        assert_eq!(tiles.thumbnail_image(&turned_90), None);
        assert_eq!(tiles.thumbnail_image(&turned_180), None);
        assert_eq!(tiles.thumbnail_image(&disk_90), None);
        assert_eq!(tiles.thumbnail_image(&disk_180), None);

        // Same-turn resized, cross-revision, and appearance fallbacks still reuse the 0-degree entry.
        let resized_0 = TileKey {
            raster: (256, 400),
            rect: [0, 0, 256, 400],
            scale: 0.5_f64.to_bits(),
            ..upright.clone()
        };
        let next_rev_0 = TileKey {
            revision: Arc::from("r2"),
            ..upright.clone()
        };
        let next_app_0 = TileKey {
            appearance: 7,
            ..upright.clone()
        };
        assert_eq!(tiles.thumbnail_image(&resized_0), Some((&upright, &11)));
        assert_eq!(tiles.thumbnail_image(&next_rev_0), Some((&upright, &11)));
        assert_eq!(tiles.thumbnail_image(&next_app_0), Some((&upright, &11)));

        // Once the fresh 90-degree reply arrives, it displays immediately.
        tiles.plan_with_rail(
            Vec::new(),
            vec![turned_90.clone()],
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_rail_request(2, &ledger), Some(turned_90.clone()));
        assert_eq!(
            tiles.delivered(2, true, &mut ledger),
            Delivery::Ready(turned_90.clone())
        );
        tiles.uploaded(&turned_90, 90, &mut ledger);
        assert_eq!(tiles.thumbnail_image(&turned_90), Some((&turned_90, &90)));

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn whole_page_base_survives_deep_zoom_rest_and_paints_under_partial_stand_in_on_zoom_out() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 64 << 20,
            gpu_bytes: 64 << 20,
            in_flight: 1,
            read_ahead: false,
            read_ahead_pages: 0,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let make = |scale: f64, raster: (u32, u32), visible: [i64; 4]| -> Vec<TileKey> {
            grid(raster.0, raster.1, visible, 512)
                .into_iter()
                .map(|rect| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page: 1,
                    rotation: 0,
                    scale: scale.to_bits(),
                    raster,
                    rect,
                })
                .collect()
        };

        // 1. Settle a complete whole-page group at 1.0x (1024x1024).
        let at_1x = make(1.0, (1024, 1024), [0, 0, 1024, 1024]);
        tiles.plan(at_1x.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        assert!(tiles.at_rest());

        // 2. Intermediate partial scale 3.0x (3072x3072, center patch).
        let at_3x = make(3.0, (3072, 3072), [1024, 1024, 2048, 2048]);
        tiles.plan(at_3x.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 2);

        // 3. Deep zoom 8.0x (8192x8192, small center patch) and rest.
        let at_8x = make(8.0, (8192, 8192), [3584, 3584, 4608, 4608]);
        tiles.plan(at_8x.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 3);
        assert!(tiles.at_rest());

        // At rest, intermediate 3.0x retires while the 1.0x whole-page base stays.
        let retired = tiles.retire_other_scales(&mut ledger);
        assert_eq!(retired, at_3x.len());
        // These are ordinary on-screen frames of the settled 8x page while
        // the retired 3x images drain, not two frames in which the page left.
        for _ in 0..2 {
            for key in &at_8x {
                tiles.painted(key, &mut ledger);
            }
            tiles.frame_painted(&mut ledger);
        }
        assert!(at_1x.iter().all(|k| tiles.image(k).is_some()));
        assert!(at_3x.iter().all(|k| tiles.image(k).is_none()));

        // 4. Zoom out in one gesture to 1.5x (whole page 1536x1536): 8.0x patch does not cover
        // the visible page, so reveal_page paints 1.0x base UNDER the 8.0x stand-in patch.
        let at_1p5 = make(1.5, (1536, 1536), [0, 0, 1536, 1536]);
        let probe_1p5 = TileKey {
            rect: [0, 0, 0, 0],
            ..at_1p5[0].clone()
        };
        let PageReveal::StandIns(composite) = tiles.reveal_page(&probe_1p5, &at_1p5) else {
            panic!("zoom out before 1.5x arrives must paint stand-ins over base");
        };
        assert_eq!(composite.len(), at_1x.len() + at_8x.len());
        assert!(
            composite[..at_1x.len()]
                .iter()
                .all(|(k, _)| k.scale == 1.0_f64.to_bits()),
            "whole-page base must paint first (underneath)"
        );
        assert!(
            composite[at_1x.len()..]
                .iter()
                .all(|(k, _)| k.scale == 8.0_f64.to_bits()),
            "recent deep-zoom stand-in must paint on top of base"
        );

        // 5. Once 1.5x completes, Complete paints ONLY 1.5x (no base underneath),
        // and at rest 1.5x covers the whole page so both 1.0x and 8.0x retire.
        tiles.plan(at_1p5.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 4);
        let PageReveal::Complete(sharp) = tiles.reveal_page(&probe_1p5, &at_1p5) else {
            panic!("complete 1.5x must replace stand-ins atomically");
        };
        assert_eq!(sharp.len(), at_1p5.len());
        assert!(sharp.iter().all(|(k, _)| k.scale == 1.5_f64.to_bits()));
        assert_eq!(
            tiles.retire_other_scales(&mut ledger),
            at_1x.len() + at_8x.len()
        );
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert_eq!(tiles.len(), at_1p5.len());
    }

    #[test]
    fn whole_page_base_sheds_first_under_memory_pressure_and_is_not_kept_offscreen() {
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 12 << 20,
            gpu_bytes: 12 << 20,
            in_flight: 1,
            read_ahead: false,
            read_ahead_pages: 0,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let make = |page: u32, scale: f64, raster: (u32, u32), visible: [i64; 4]| -> Vec<TileKey> {
            grid(raster.0, raster.1, visible, 512)
                .into_iter()
                .map(|rect| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page,
                    rotation: 0,
                    scale: scale.to_bits(),
                    raster,
                    rect,
                })
                .collect()
        };

        // Settle whole-page base on page 1 (4 MiB CPU + 4 MiB GPU = 8 MiB).
        let p1_base = make(1, 1.0, (1024, 1024), [0, 0, 1024, 1024]);
        tiles.plan(p1_base.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 1);

        // Deep zoom on page 1 (4 MiB CPU + 4 MiB GPU = 8 MiB) -> base stays at rest (total 16 MiB <= 24 MiB).
        let p1_deep = make(1, 8.0, (8192, 8192), [3584, 3584, 4608, 4608]);
        tiles.plan(p1_deep.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 2);
        assert_eq!(tiles.retire_other_scales(&mut ledger), 0);
        assert!(p1_base.iter().all(|k| tiles.image(k).is_some()));

        // Move off page 1 to page 2 at 8.0x: page 1 left view, so its 1.0x base must retire at rest.
        let p2_deep = make(2, 8.0, (8192, 8192), [3584, 3584, 4608, 4608]);
        tiles.plan(p2_deep.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 3);
        let retired = tiles.retire_other_scales(&mut ledger);
        assert!(retired >= p1_base.len() || p1_base.iter().all(|k| tiles.image(k).is_none()));
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(
            p1_base.iter().all(|k| tiles.image(k).is_none()),
            "off-screen page must not keep a whole-page base"
        );
        // Page 2 opened directly at deep zoom: no base exists and nothing extra is requested.
        assert_eq!(tiles.next_request(4, &ledger), None);
    }

    fn cold_partial_keys() -> (TileKey, TileKey, TileKey) {
        let sharp = TileKey {
            raster: (6600, 8800),
            rect: [3072, 4096, 512, 512],
            ..key(1, 1, 11., 0)
        };
        let base = TileKey {
            raster: (768, 1024),
            rect: [0, 0, 768, 1024],
            ..key(1, 1, 1.28, 0)
        };
        let target = TileKey {
            raster: (600, 800),
            rect: [0, 0, 600, 800],
            ..key(1, 1, 1., 0)
        };
        (sharp, base, target)
    }

    #[test]
    fn cold_partial_zoom_must_have_a_full_page_underlay_when_zooming_out() {
        for policy in [Policy::CONSTRAINED, Policy::for_memory(Some(8 << 30))] {
            let mut ledger = Ledger::new(policy);
            let mut tiles = Tiles::<u32>::default();
            let (sharp, base, target) = cold_partial_keys();
            let ahead = key(1, 2, 1., 0);
            tiles.plan_with_bases(
                vec![sharp.clone()],
                vec![],
                vec![],
                vec![ahead.clone()],
                vec![base.clone()],
                &mut ledger,
            );
            assert!(
                tiles.next_base_request(1).is_none(),
                "never ahead of required sharp"
            );
            assert_eq!(tiles.next_visible_request(2, &ledger), Some(sharp.clone()));
            assert!(tiles.next_base_request(3).is_none());
            assert_eq!(
                tiles.delivered(2, true, &mut ledger),
                Delivery::Ready(sharp.clone())
            );
            tiles.uploaded(&sharp, 1, &mut ledger);
            tiles.painted(&sharp, &mut ledger);
            assert_eq!(tiles.next_base_request(4), Some(base.clone()));
            assert!(tiles.base_in_flight());
            assert!(
                tiles.next_ahead_request(5, &ledger).is_none(),
                "no speculative queue behind base"
            );
            assert_eq!(
                tiles.delivered(4, true, &mut ledger),
                Delivery::Ready(base.clone())
            );
            tiles.uploaded(&base, 2, &mut ledger);
            assert_eq!(
                tiles.undrawn(),
                0,
                "a base waiting under sharp is not a stuck upload"
            );
            assert!(tiles.at_rest());
            assert_eq!(tiles.retire_other_scales(&mut ledger), 0);
            assert!(
                tiles.image(&base).is_some(),
                "visible unpainted base survives rest"
            );
            assert_eq!(
                tiles.reveal_page(&sharp, std::slice::from_ref(&sharp)),
                PageReveal::Complete(vec![(&sharp, &1)])
            );

            // The next frame reveals the old sharp island layered over the complete base.
            tiles.plan(vec![target.clone()], &mut ledger);
            let PageReveal::StandIns(images) =
                tiles.reveal_page(&target, std::slice::from_ref(&target))
            else {
                panic!("prior sharp content should be held");
            };
            assert_eq!(
                images.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
                vec![&base, &sharp]
            );
            assert!(
                images
                    .iter()
                    .any(|(k, _)| k.rect == [0, 0, k.raster.0, k.raster.1]),
                "zoomed-out view must not be covered only by the partial old sharp tile"
            );
            let gpu = ledger.gpu();
            tiles.painted(&base, &mut ledger);
            assert_eq!(
                ledger.gpu(),
                gpu + base.bytes(),
                "first base paint charges its full GPU image"
            );
            assert_eq!(tiles.next_visible_request(6, &ledger), Some(target.clone()));
            assert_eq!(
                tiles.delivered(6, true, &mut ledger),
                Delivery::Ready(target.clone())
            );
            tiles.uploaded(&target, 3, &mut ledger);
            assert_eq!(
                tiles.reveal_page(&target, std::slice::from_ref(&target)),
                PageReveal::Complete(vec![(&target, &3)])
            );
            tiles.painted(&target, &mut ledger);
            assert!(tiles.retire_other_scales(&mut ledger) > 0);
            assert!(tiles.image(&base).is_none());
            tiles.close(&mut ledger);
            tiles.frame_painted(&mut ledger);
            tiles.frame_painted(&mut ledger);
            assert!(ledger.is_empty());
        }
    }

    #[test]
    fn optional_base_failure_and_move_never_refuse_the_real_page() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let (sharp, base, _) = cold_partial_keys();
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(201), Some(base.clone()));
        let charged = ledger.used();
        tiles.base_failed(201, false, &mut ledger);
        assert_eq!(ledger.used(), charged - base.bytes());
        assert!(!tiles.refused(&sharp));
        assert!(!tiles.has_refusal_for_page(sharp.page));
        assert!(!tiles.can_retry_group(&ledger));
        assert!(tiles.next_base_request(202).is_none());
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        assert!(
            tiles.next_base_request(203).is_none(),
            "failure cap stays for the visible base"
        );
        tiles.plan(vec![key(1, 2, 1., 0)], &mut ledger);
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        assert_eq!(
            tiles.next_base_request(204),
            Some(base.clone()),
            "returning retries"
        );
        tiles.plan(vec![key(1, 2, 1., 0)], &mut ledger);
        assert!(!tiles.still_wanted(&base));
        assert!(tiles.base_in_flight(), "owed response still owns its lease");
        tiles.base_failed(204, true, &mut ledger);
        assert!(!tiles.base_in_flight());
        assert!(tiles.image(&base).is_none());
        assert!(!tiles.has_refusal_for_page(sharp.page));
    }

    #[test]
    fn constrained_base_is_provisional_and_sheds_only_for_actual_visible_share() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let (sharp, base, _) = cold_partial_keys();
        let external = ledger.reserve_required(ledger.share() - 4 * 1024 * 1024);
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        assert!(
            tiles.entries.contains_key(&sharp),
            "required sharp admitted under pressure"
        );
        assert!(
            !tiles.entries.contains_key(&base),
            "optional base cannot overcommit"
        );
        ledger.release(external);
        assert!(tiles.can_retry_group(&ledger));
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(201), Some(base.clone()));
        assert_eq!(
            tiles.delivered(201, true, &mut ledger),
            Delivery::Ready(base.clone())
        );
        tiles.uploaded(&base, 2, &mut ledger);
        // Soft headroom cannot evict a base still wanted at this scale.
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        assert!(tiles.image(&base).is_some());
        let external = ledger.reserve_required(ledger.share() - sharp.bytes());
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        assert!(tiles.image(&sharp).is_some());
        assert!(
            tiles.image(&base).is_none(),
            "real share pressure may shed last-resort optional base"
        );
        ledger.release(external);
    }

    #[test]
    fn whole_page_base_key_uses_the_exact_turned_grid_and_bounded_scale() {
        let (mut sharp, _, _) = cold_partial_keys();
        let page = crate::layout::PageBox {
            view_box: [23.0, -19.0, 623.0, 781.0],
            user_unit: 1.25,
            rotation: 0,
        };
        for rotation in [0, 90, 180, 270] {
            sharp.rotation = rotation;
            for cap in [1024, 2048] {
                let base = bounded_page_base(&sharp, page, cap, 0).unwrap();
                assert!(base.same_picture(&sharp));
                assert_eq!(base.raster.0.max(base.raster.1), cap);
                assert_eq!(base.rect, [0, 0, base.raster.0, base.raster.1]);
                assert!(f64::from_bits(base.scale) < f64::from_bits(sharp.scale));
                assert_eq!(base.raster.0 > base.raster.1, rotation % 180 == 90);
                let different = bounded_page_base(&sharp, page, cap, 1).unwrap();
                assert_ne!(base, different);
            }
        }
    }

    #[test]
    fn first_base_paint_is_optional_when_late_allocations_consumed_its_gpu_room() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let (sharp, base, target) = cold_partial_keys();
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(201), Some(base.clone()));
        assert_eq!(
            tiles.delivered(201, true, &mut ledger),
            Delivery::Ready(base.clone())
        );
        tiles.uploaded(&base, 2, &mut ledger);
        // The zoom-grace frame uses the new visible target before a new demand plan.
        let remaining = ledger.share() - ledger.used();
        let competing = ledger.reserve_required(remaining - base.bytes() / 2);
        assert!(ledger.used() + base.bytes() > ledger.share());
        tiles.prepare_base_paint(std::slice::from_ref(&target), &mut ledger);
        assert!(
            tiles.image(&base).is_none(),
            "optional GPU paint can be declined under actual pressure"
        );
        assert!(tiles.image(&sharp).is_some());
        assert!(ledger.used() <= ledger.share());
        ledger.release(competing);
    }

    #[test]
    fn optional_base_first_paint_does_not_spend_future_drain_releases() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let (sharp, base, target) = cold_partial_keys();
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(201), Some(base.clone()));
        assert_eq!(
            tiles.delivered(201, true, &mut ledger),
            Delivery::Ready(base.clone())
        );
        tiles.uploaded(&base, 2, &mut ledger);
        // The renderer still owns an old image; its lease will drain on a later frame.
        let mut draining = ledger.reserve_required(base.bytes() / 2);
        ledger.charge_gpu(&mut draining, base.bytes() / 2);
        tiles.draining.push((Some(99), draining, tiles.frame));
        let remaining = ledger.share() - ledger.used();
        let competing = ledger.reserve_required(remaining - base.bytes() / 2);
        assert!(ledger.used() + base.bytes() > ledger.share());
        tiles.prepare_base_paint(std::slice::from_ref(&target), &mut ledger);
        assert!(
            tiles.image(&base).is_none(),
            "future drain bytes cannot fund an optional first paint this frame"
        );
        assert!(tiles.image(&sharp).is_some());
        ledger.release(competing);
    }

    #[test]
    fn replacement_base_retires_the_old_optional_raster_after_edit_and_turn() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let (sharp, base, _) = cold_partial_keys();
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(201), Some(base.clone()));
        assert_eq!(
            tiles.delivered(201, true, &mut ledger),
            Delivery::Ready(base.clone())
        );
        tiles.uploaded(&base, 2, &mut ledger);
        let new_sharp = TileKey {
            rotation: 90,
            appearance: 42,
            ..sharp
        };
        let new_base = TileKey {
            rotation: 90,
            appearance: 42,
            ..base.clone()
        };
        tiles.plan_with_bases(
            vec![new_sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![new_base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 3);
        tiles.retire_other_scales(&mut ledger);
        assert!(
            tiles.image(&base).is_some(),
            "old whole page is fallback until replacement arrives"
        );
        assert_eq!(tiles.next_base_request(401), Some(new_base.clone()));
        // Reader busy in another pane: a deferred submission owns only its reservation, no owed reply.
        let charged = ledger.used();
        tiles.defer_base(401);
        assert_eq!(tiles.in_flight_len(), 0);
        assert_eq!(ledger.used(), charged);
        assert_eq!(tiles.next_base_request(402), Some(new_base.clone()));
        assert_eq!(
            tiles.delivered(402, true, &mut ledger),
            Delivery::Ready(new_base.clone())
        );
        tiles.uploaded(&new_base, 4, &mut ledger);
        assert!(tiles.image(&new_base).is_some());
        assert!(
            tiles.image(&base).is_none(),
            "replacement drops the superseded optional base even after rest"
        );
    }

    #[test]
    fn optional_image_preparation_refusal_releases_ready_cpu_charge() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let (sharp, base, _) = cold_partial_keys();
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(201), Some(base.clone()));
        assert_eq!(
            tiles.delivered(201, true, &mut ledger),
            Delivery::Ready(base.clone())
        );
        let charged = ledger.used();
        assert!(tiles.discard_base_ready(&base, &mut ledger));
        assert_eq!(ledger.used(), charged - base.bytes());
        assert!(!tiles.has_refusal_for_page(sharp.page));
        assert!(!tiles.can_retry_group(&ledger));
    }

    #[test]
    fn landing_on_the_bases_exact_raster_still_uses_only_the_underlay_until_sharp_is_complete() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let (sharp, base, _) = cold_partial_keys();
        tiles.plan_with_bases(
            vec![sharp.clone()],
            vec![],
            vec![],
            vec![],
            vec![base.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(201), Some(base.clone()));
        assert_eq!(
            tiles.delivered(201, true, &mut ledger),
            Delivery::Ready(base.clone())
        );
        tiles.uploaded(&base, 2, &mut ledger);
        let target: Vec<_> = grid(
            base.raster.0,
            base.raster.1,
            [0, 0, i64::from(base.raster.0), i64::from(base.raster.1)],
            512,
        )
        .into_iter()
        .map(|rect| TileKey {
            rect,
            ..base.clone()
        })
        .collect();
        assert!(target.len() > 1);
        let assert_underlay = |tiles: &Tiles<u32>| {
            let PageReveal::StandIns(images) = tiles.reveal_page(&target[0], &target) else {
                panic!("incomplete target still needs stand-ins");
            };
            assert_eq!(
                images.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
                vec![&base, &sharp]
            );
        };
        // Zoom grace has no new demand yet; the base is exactly the requested raster.
        assert_underlay(&tiles);
        tiles.painted(&base, &mut ledger);
        assert_underlay(&tiles);
        tiles.plan(target.clone(), &mut ledger);
        let first = tiles.next_visible_request(202, &ledger).unwrap();
        assert_eq!(
            tiles.delivered(202, true, &mut ledger),
            Delivery::Ready(first.clone())
        );
        tiles.uploaded(&first, 3, &mut ledger);
        assert_underlay(&tiles);
        settle(&mut tiles, &mut ledger, 3);
        let PageReveal::Complete(images) = tiles.reveal_page(&target[0], &target) else {
            panic!("the completed sharp raster replaces the underlay");
        };
        assert_eq!(images.len(), target.len());
        assert!(images.iter().all(|(key, _)| target.contains(key)));
        tiles.retire_other_scales(&mut ledger);
        assert!(tiles.image(&base).is_none());
    }

    #[test]
    fn held_zoom_tiles_retain_leases_across_eviction_and_release_exactly_once() {
        let old = key(1, 1, 1.0, 0);
        let new = key(1, 1, 2.0, 0);
        let one_tile_both = old.bytes() * 2;
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: old.bytes() * 3,
            gpu_bytes: old.bytes() * 3,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        tiles.plan(vec![old.clone()], &mut ledger);
        assert_eq!(tiles.next_request(1, &ledger), Some(old.clone()));
        tiles.delivered(1, true, &mut ledger);
        tiles.uploaded(&old, 10, &mut ledger);
        assert!(tiles.painted(&old, &mut ledger));
        assert_eq!(ledger.used(), one_tile_both);

        // Pin old tile as the held zoom picture; planning a new scale and retiring
        // other scales must neither evict the held image nor drop its leases.
        tiles.set_held([old.clone()], &mut ledger);
        tiles.plan(vec![new.clone()], &mut ledger);
        tiles.retire_other_scales(&mut ledger);
        assert!(tiles.release_non_visible(&mut ledger, |_| false).is_empty());
        assert_eq!(tiles.image(&old), Some(&10));
        assert_eq!(tiles.next_request(2, &ledger), Some(new.clone()));
        tiles.delivered(2, true, &mut ledger);
        tiles.uploaded(&new, 20, &mut ledger);
        assert!(tiles.painted(&new, &mut ledger));
        assert_eq!(ledger.used(), one_tile_both * 2);

        // Unpinning for a zoom switch retires the old tile exactly once after drain.
        tiles.clear_held(true, &mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(tiles.image(&old).is_none());
        assert_eq!(tiles.image(&new), Some(&20));
        assert_eq!(ledger.used(), one_tile_both);

        // Repeated clear is a no-op and never double-releases.
        tiles.clear_held(true, &mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert_eq!(ledger.used(), one_tile_both);
    }

    #[test]
    fn can_coexist_with_held_evicts_optional_work_first_and_rejects_when_still_over_budget() {
        let old = key(1, 1, 1.0, 0);
        let ahead = key(1, 2, 1.0, 0);
        let new_small = [0, 512].map(|x| key(1, 1, 2.0, x));
        let new_big = [0, 512, 1024].map(|x| key(1, 1, 4.0, x));
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: old.bytes() * 3,
            gpu_bytes: old.bytes() * 3,
            read_ahead: true,
            read_ahead_pages: 1,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        tiles.plan_ahead(vec![old.clone()], vec![ahead.clone()], &mut ledger);
        for (seq, k, id) in [(1, &old, 1), (2, &ahead, 2)] {
            assert_eq!(tiles.next_request(seq, &ledger), Some(k.clone()));
            tiles.delivered(seq, true, &mut ledger);
            tiles.uploaded(k, id, &mut ledger);
            tiles.painted(k, &mut ledger);
        }
        tiles.set_held([old.clone()], &mut ledger);
        // Pool holds 3 tiles total (old + ahead = 2 used). Requesting 2 new tiles
        // (old + 2 new = 3 tiles) evicts painted ahead into draining first and waits
        // for actual retirement rather than exceeding the hard pool ceiling.
        assert_eq!(
            tiles.can_coexist_with_held(&new_small, &mut ledger),
            HeldCoexistence::WaitForRelease
        );
        assert!(tiles.image(&old).is_some(), "held tile stays pinned");
        assert!(tiles.image(&ahead).is_none(), "speculation evicted first");
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(tiles.needs_plan(), "real retirement wakes once");
        assert_eq!(
            tiles.can_coexist_with_held(&new_small, &mut ledger),
            HeldCoexistence::FitsNow
        );

        // Requesting 3 new tiles alongside held old (4 tiles > 3-tile pool) cannot coexist.
        assert_eq!(
            tiles.can_coexist_with_held(&new_big, &mut ledger),
            HeldCoexistence::CannotCoexist
        );
        assert!(tiles.image(&old).is_some(), "held tile survives refusal");
    }

    #[test]
    fn dot564_1_decoded_unpainted_target_with_zero_gpu_charge_respects_memory_limit() {
        let old = key(1, 1, 1.0, 0);
        let target = key(1, 1, 2.0, 0);
        let tile = old.bytes();
        // Pool holds 3.5 tile-halves: old (CPU+GPU = 2*tile) + target CPU (1*tile) = 3*tile,
        // leaving only 0.5*tile free — NOT enough for target's uncharged GPU (1*tile).
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: tile * 2,
            gpu_bytes: tile * 3 / 2,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();

        // Paint `old` (charged CPU + GPU = 2*tile).
        tiles.plan(vec![old.clone()], &mut ledger);
        assert_eq!(tiles.next_request(1, &ledger), Some(old.clone()));
        tiles.delivered(1, true, &mut ledger);
        tiles.uploaded(&old, 1, &mut ledger);
        tiles.painted(&old, &mut ledger);
        tiles.set_held([old.clone()], &mut ledger);

        // Decode `target` completely (UploadPending, then demote to Retained via plan(&[old]))
        // WITHOUT ever painting it, so its GPU charge is still 0 while `all_ready` is true.
        tiles.plan(vec![target.clone()], &mut ledger);
        assert_eq!(tiles.next_request(2, &ledger), Some(target.clone()));
        tiles.delivered(2, true, &mut ledger);
        tiles.uploaded(&target, 2, &mut ledger);
        assert!(tiles.all_ready(std::slice::from_ref(&target)));
        assert_eq!(
            tiles.can_coexist_with_held(std::slice::from_ref(&target), &mut ledger),
            HeldCoexistence::CannotCoexist,
            "UploadPending target with 0 GPU charge must not bypass pool limit via all_ready"
        );

        // Demote `target` to Retained (still 0 GPU charge) and re-check.
        tiles.plan(vec![old.clone()], &mut ledger);
        assert!(tiles.all_ready(std::slice::from_ref(&target)));
        assert_eq!(
            tiles.can_coexist_with_held(std::slice::from_ref(&target), &mut ledger),
            HeldCoexistence::CannotCoexist,
            "Retained target with 0 GPU charge must still count its missing GPU allocation"
        );

        // Now test draining allocation: pool holds 5*tile: old(2) + other(2) + target_cpu(1).
        // Evicting painted `other` moves it to `draining` (still 5*tile used), so target's
        // missing GPU (+1*tile) must wait until draining actually releases (WaitForRelease).
        let other = key(1, 2, 1.0, 0);
        let mut ledger3 = Ledger::new(Policy {
            cpu_bytes: tile * 3,
            gpu_bytes: tile * 2,
            ..Policy::CONSTRAINED
        });
        let mut tiles3 = Tiles::<u32>::default();
        tiles3.plan(vec![old.clone(), other.clone()], &mut ledger3);
        for (seq, k, id) in [(1, &old, 1), (2, &other, 2)] {
            assert_eq!(tiles3.next_request(seq, &ledger3), Some(k.clone()));
            tiles3.delivered(seq, true, &mut ledger3);
            tiles3.uploaded(k, id, &mut ledger3);
            tiles3.painted(k, &mut ledger3);
        }
        tiles3.set_held([old.clone()], &mut ledger3);
        tiles3.plan(vec![target.clone()], &mut ledger3);
        assert_eq!(tiles3.next_request(3, &ledger3), Some(target.clone()));
        tiles3.delivered(3, true, &mut ledger3);
        tiles3.uploaded(&target, 3, &mut ledger3);
        // Pool is 5*tile: old(2) + other(2) + target_cpu(1) = 5*tile; target_gpu(+1) > 5*tile.
        // Evicting painted `other` moves it to `draining` (still 5*tile used), so we must wait!
        assert_eq!(
            tiles3.can_coexist_with_held(std::slice::from_ref(&target), &mut ledger3),
            HeldCoexistence::WaitForRelease,
            "draining allocation must count until actually released"
        );
        tiles3.frame_painted(&mut ledger3);
        tiles3.frame_painted(&mut ledger3);
        assert!(tiles3.needs_plan());
        assert_eq!(
            tiles3.can_coexist_with_held(std::slice::from_ref(&target), &mut ledger3),
            HeldCoexistence::FitsNow
        );
    }

    /// The setting is the process's, so the check starts this test alone in a second process.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn freed_tile_buffers_leave_no_resident_memory_in_other_threads() {
        const ALONE: &str = "EVB_TEST_FREED_BUFFERS";
        if std::env::var_os(ALONE).is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "tiles::tests::freed_tile_buffers_leave_no_resident_memory_in_other_threads",
                    "--exact",
                    "--test-threads=1",
                ])
                .env(ALONE, "1")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}",
                String::from_utf8_lossy(&child.stdout)
            );
            return;
        }
        let resident_mib = || {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
            line.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u64>()
                .unwrap()
                / 1024
        };
        return_freed_buffers();
        // A decoded page is freed first, as in a reading session, then tiles in another thread.
        drop(std::hint::black_box(vec![1u8; 24 << 20]));
        let before = resident_mib();
        // Measured from here: an allocation of the measurement in the thread would hide the fault.
        std::thread::spawn(|| {
            let tiles: Vec<_> = (0..40).map(|_| vec![1u8; 512 * 512 * 4]).collect();
            drop(std::hint::black_box(tiles));
        })
        .join()
        .unwrap();
        trim_allocator();
        let kept = resident_mib().saturating_sub(before);
        assert!(
            kept < 10,
            "{kept} MiB stay resident after 40 tiles are freed"
        );
    }

    #[test]
    fn summarize_frame_matches_reveal_for_tall_horizontal_and_tiny_pages() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        tiles.frame_painted(&mut ledger);

        // 1. Tall page with >16 rows (covers both inline and overflow row readiness):
        //    rows 0..2 painted sharp, row 3 complete ready, row 4 half-ready, rows 5..18 missing.
        let tall_raster = (512, 18 * 256);
        let tall_keys: Vec<TileKey> = (0..18u32)
            .flat_map(|row| {
                [0u32, 256u32].into_iter().map(move |x| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page: 1,
                    rotation: 0,
                    scale: 100,
                    raster: tall_raster,
                    rect: [x, row * 256, 256, 256],
                })
            })
            .collect();
        tiles.plan(tall_keys.clone(), &mut ledger);
        let mut generation = 1u64;
        // Upload & paint rows 0 and 1.
        for key in tall_keys.iter().filter(|k| k.rect[1] < 512) {
            tiles.plan(vec![key.clone()], &mut ledger);
            let req = tiles.next_visible_request(generation, &ledger).unwrap();
            assert_eq!(
                tiles.delivered(generation, true, &mut ledger),
                Delivery::Ready(req.clone())
            );
            tiles.uploaded(&req, generation as u32, &mut ledger);
            tiles.painted(&req, &mut ledger);
            generation += 1;
        }
        // Upload both tiles of row 3 (complete) and only left tile of row 4 (incomplete).
        let extra_ready: Vec<TileKey> = tall_keys
            .iter()
            .filter(|k| k.rect[1] == 3 * 256 || (k.rect[1] == 4 * 256 && k.rect[0] == 0))
            .cloned()
            .collect();
        for key in &extra_ready {
            tiles.plan(vec![key.clone()], &mut ledger);
            let req = tiles.next_visible_request(generation, &ledger).unwrap();
            assert_eq!(
                tiles.delivered(generation, true, &mut ledger),
                Delivery::Ready(req.clone())
            );
            tiles.uploaded(&req, generation as u32, &mut ledger);
            generation += 1;
        }
        // 2. Wide page (horizontal scroll): left column painted on rows 0 and 1;
        //    right column ready on row 0, missing on row 1.
        let wide_raster = (1024, 512);
        let wide_keys: Vec<TileKey> = [0u32, 256u32]
            .into_iter()
            .flat_map(|y| {
                [0u32, 512u32].into_iter().map(move |x| TileKey {
                    document: 1,
                    revision: Arc::from("r1"),
                    appearance: 0,
                    page: 2,
                    rotation: 0,
                    scale: 100,
                    raster: wide_raster,
                    rect: [x, y, 512, 256],
                })
            })
            .collect();
        for key in wide_keys.iter().filter(|k| k.rect[0] == 0) {
            tiles.plan(vec![key.clone()], &mut ledger);
            let req = tiles.next_visible_request(generation, &ledger).unwrap();
            assert_eq!(
                tiles.delivered(generation, true, &mut ledger),
                Delivery::Ready(req.clone())
            );
            tiles.uploaded(&req, generation as u32, &mut ledger);
            tiles.painted(&req, &mut ledger);
            generation += 1;
        }
        let wide_row0_right = wide_keys
            .iter()
            .find(|k| k.rect[0] == 512 && k.rect[1] == 0)
            .unwrap()
            .clone();
        tiles.plan(vec![wide_row0_right.clone()], &mut ledger);
        let req = tiles.next_visible_request(generation, &ledger).unwrap();
        assert_eq!(
            tiles.delivered(generation, true, &mut ledger),
            Delivery::Ready(req.clone())
        );
        tiles.uploaded(&req, generation as u32, &mut ledger);
        generation += 1;

        // 3. Screenful of 24 tiny pages (pages 10..=33): 8 ready, 8 cold, 8 with prior-scale stand-ins.
        let tiny_key = |page: u32, scale: u64| TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page,
            rotation: 0,
            scale,
            raster: (128, 64),
            rect: [0, 0, 128, 64],
        };
        for page in 10..=17u32 {
            let k = tiny_key(page, 100);
            tiles.plan(vec![k.clone()], &mut ledger);
            let req = tiles.next_visible_request(generation, &ledger).unwrap();
            assert_eq!(
                tiles.delivered(generation, true, &mut ledger),
                Delivery::Ready(req.clone())
            );
            tiles.uploaded(&req, generation as u32, &mut ledger);
            generation += 1;
        }
        for page in 26..=33u32 {
            let prior = tiny_key(page, 50);
            tiles.plan(vec![prior.clone()], &mut ledger);
            let req = tiles.next_visible_request(generation, &ledger).unwrap();
            assert_eq!(
                tiles.delivered(generation, true, &mut ledger),
                Delivery::Ready(req.clone())
            );
            tiles.uploaded(&req, generation as u32, &mut ledger);
            tiles.painted(&req, &mut ledger);
            generation += 1;
        }
        tiles.frame_painted(&mut ledger);
        let tiny_pages: Vec<Vec<TileKey>> = (10..=33u32).map(|p| vec![tiny_key(p, 100)]).collect();
        let mut all_visible: Vec<TileKey> = Vec::new();
        all_visible.extend(tall_keys.iter().cloned());
        all_visible.extend(wide_keys.iter().cloned());
        for keys in &tiny_pages {
            all_visible.extend(keys.iter().cloned());
        }
        // Restore the visible plan before painting sharp tiles so they transition to State::Visible.
        tiles.plan(all_visible, &mut ledger);
        for key in tall_keys.iter().filter(|k| k.rect[1] < 512) {
            tiles.painted(key, &mut ledger);
        }
        for key in wide_keys.iter().filter(|k| k.rect[0] == 0) {
            tiles.painted(key, &mut ledger);
        }
        let mut inputs: Vec<Option<(&TileKey, &[TileKey])>> = Vec::new();
        inputs.push(Some((&tall_keys[0], tall_keys.as_slice())));
        inputs.push(Some((&wide_keys[0], wide_keys.as_slice())));
        for keys in &tiny_pages {
            inputs.push(Some((&keys[0], keys.as_slice())));
        }
        let summaries = tiles.summarize_frame(&inputs);
        assert_eq!(summaries.len(), inputs.len());

        // Tall page checks (including overflow rows > 16).
        let tall_sum = summaries[0].as_ref().unwrap();
        assert!(!tall_sum.all_ready);
        assert!(tall_sum.has_painted_same_raster);
        assert_eq!(tall_sum.ready_rows, 3);
        assert!(tall_sum.row_ready(0));
        assert!(tall_sum.row_ready(256));
        assert!(!tall_sum.row_ready(512));
        assert!(tall_sum.row_ready(3 * 256));
        assert!(!tall_sum.row_ready(4 * 256));
        assert!(!tall_sum.row_ready(17 * 256));
        assert_eq!(
            tiles.reveal_page_with_summary(&tall_keys[0], &tall_keys, tall_sum),
            tiles.reveal_page(&tall_keys[0], &tall_keys)
        );

        // Wide horizontal-scroll page checks.
        let wide_sum = summaries[1].as_ref().unwrap();
        assert!(!wide_sum.all_ready);
        assert!(wide_sum.has_painted_same_raster);
        assert_eq!(wide_sum.ready_rows, 1);
        assert!(wide_sum.row_ready(0));
        assert!(!wide_sum.row_ready(256));
        let PageReveal::Complete(wide_shown) =
            tiles.reveal_page_with_summary(&wide_keys[0], &wide_keys, wide_sum)
        else {
            panic!("horizontal scroll on sharp page must keep painted tiles and ready rows");
        };
        assert_eq!(wide_shown.len(), 3);
        assert_eq!(
            PageReveal::Complete(wide_shown),
            tiles.reveal_page(&wide_keys[0], &wide_keys)
        );

        // Screenful of 24 tiny pages checks.
        for (i, keys) in tiny_pages.iter().enumerate() {
            let sum = summaries[i + 2].as_ref().unwrap();
            let revealed = tiles.reveal_page_with_summary(&keys[0], keys, sum);
            assert_eq!(revealed, tiles.reveal_page(&keys[0], keys));
            match i {
                0..=7 => {
                    assert!(sum.all_ready);
                    assert!(matches!(revealed, PageReveal::Complete(v) if v.len() == 1));
                }
                8..=15 => {
                    assert!(!sum.all_ready);
                    assert_eq!(revealed, PageReveal::Shell);
                }
                _ => {
                    assert!(!sum.all_ready);
                    assert!(matches!(revealed, PageReveal::StandIns(v) if v.len() == 1));
                }
            }
        }
    }

    #[test]
    fn pressure_keeps_a_borrowed_offscreen_tile_charged() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 << 30)));
        let mut tiles = Tiles::<u32>::default();
        tiles.plan(vec![key(1, 2, 1.0, 0)], &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        paint(&mut tiles, &mut ledger);
        let charged = ledger.used();
        assert!(charged > 0);
        tiles.plan(Vec::new(), &mut ledger);
        assert!(tiles.release_non_visible(&mut ledger, |_| true).is_empty());
        assert_eq!(ledger.used(), charged);
        assert_eq!(tiles.release_non_visible(&mut ledger, |_| false), vec![0]);
        assert_eq!(ledger.used(), 0);
    }

    #[test]
    fn release_non_visible_keeps_only_current_viewport_and_active_stand_in() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(16 << 30)));
        let mut tiles = Tiles::<u32>::default();

        // Page 2 painted first, then move to Page 1 with read-ahead Page 3,
        // a rail thumbnail, a disk thumbnail, and a whole-page base on Page 1.
        let page2 = vec![key(1, 2, 1.0, 0), key(1, 2, 1.0, 512)];
        tiles.plan(page2.clone(), &mut ledger);
        settle(&mut tiles, &mut ledger, 20);
        paint(&mut tiles, &mut ledger);

        let page1 = vec![key(1, 1, 1.0, 0), key(1, 1, 1.0, 512)];
        let ahead3 = vec![key(1, 3, 1.0, 0)];
        let thumb_key = TileKey {
            document: 1,
            revision: "r1".into(),
            appearance: 0,
            page: 4,
            rotation: 0,
            scale: 0.25f64.to_bits(),
            raster: (150, 200),
            rect: [0, 0, 150, 200],
        };
        let disk_thumb = TileKey {
            page: 5,
            ..thumb_key.clone()
        };
        let base_key = TileKey {
            document: 1,
            revision: "r1".into(),
            appearance: 0,
            page: 1,
            rotation: 0,
            scale: 0.5f64.to_bits(),
            raster: (768, 1024),
            rect: [0, 0, 768, 1024],
        };
        tiles.plan_with_bases(
            page1.clone(),
            vec![thumb_key.clone()],
            vec![],
            ahead3.clone(),
            vec![base_key.clone()],
            &mut ledger,
        );
        settle(&mut tiles, &mut ledger, 10);
        // Settle the pending base tile so read-ahead (`ahead3`) is unblocked
        // and uploaded before testing hidden-window vs low-memory release.
        let mut base_seq = 1050;
        while let Some(key) = tiles.next_base_request(base_seq) {
            assert_eq!(
                tiles.delivered(base_seq, true, &mut ledger),
                Delivery::Ready(key.clone())
            );
            tiles.uploaded(&key, 0, &mut ledger);
            base_seq += 1;
        }
        settle(&mut tiles, &mut ledger, 11);
        assert!(tiles.insert_cached_thumbnail(disk_thumb.clone(), 50, &mut ledger));
        paint(&mut tiles, &mut ledger);
        assert!(tiles.len() > page1.len());

        // Low-memory release drops older off-screen pages, read-ahead,
        // thumbnails, and unneeded bases, keeping only visible page 1 intact.
        let dropped = tiles.release_non_visible(&mut ledger, |_| false);
        assert!(!dropped.is_empty(), "off-screen images must be returned");
        assert_eq!(tiles.len(), page1.len(), "only visible page 1 tiles remain");
        assert_eq!(tiles.draining(), 0, "immediate drain clears draining queue");
        let expected_visible_bytes: u64 = page1.iter().map(|k| k.bytes() * 2).sum();
        assert_eq!(ledger.used(), expected_visible_bytes);
        assert!(matches!(
            tiles.reveal_page(&page1[0], &page1),
            PageReveal::Complete(ref imgs) if imgs.len() == page1.len()
        ));

        // Second case: zoom changes on page 1 before sharp tiles arrive — keep
        // the active stand-in group so restoring never shows a blank shell.
        let zoomed = vec![key(1, 1, 2.0, 0), key(1, 1, 2.0, 512)];
        tiles.plan(zoomed.clone(), &mut ledger);
        let _ = tiles.release_non_visible(&mut ledger, |_| false);
        assert!(
            matches!(
                tiles.reveal_page(&zoomed[0], &zoomed),
                PageReveal::StandIns(ref imgs) if !imgs.is_empty()
            ),
            "incomplete visible page keeps its active stand-in"
        );
    }

    #[test]
    fn abandoned_in_flight_tiles_keep_leases_without_blocking_visible_requests() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(8 << 30)));
        let max_in_flight = ledger.policy().in_flight;
        assert_eq!(max_in_flight, 2);
        let mut tiles = Tiles::<u32>::default();
        let p6: Vec<_> = (0..2).map(|i| key(1, 6, 1.0, i)).collect();
        let p7: Vec<_> = (0..3).map(|i| key(1, 7, 1.0, i)).collect();
        let p8 = vec![key(1, 8, 1.0, 0)];

        tiles.plan(p6.clone(), &mut ledger);
        assert_eq!(tiles.next_visible_request(1, &ledger), Some(p6[0].clone()));
        assert_eq!(tiles.next_visible_request(2, &ledger), Some(p6[1].clone()));
        assert_eq!(tiles.visible_in_flight_len(), 2);
        let p6_bytes = ledger.cpu();

        // Turning to page 7 immediately invalidates page 6 without releasing its
        // in-flight leases until their replies arrive.
        let keep = tiles.invalidate_for_turn(7..=7, &mut ledger);
        assert!(keep.is_empty());
        assert!(tiles.needs_plan());
        assert_eq!(tiles.visible_in_flight_len(), 0);
        assert_eq!(tiles.wanted_in_flight(), 0);
        assert_eq!(tiles.in_flight_len(), 2);
        assert_eq!(ledger.cpu(), p6_bytes, "abandoned leases stay charged");

        // Planning page 7 admits visible tiles despite the 2 abandoned tiles in flight,
        // while speculative read-ahead still waits for total in_flight to drop.
        tiles.plan_with_bases(
            p7.clone(),
            Vec::new(),
            Vec::new(),
            p8.clone(),
            Vec::new(),
            &mut ledger,
        );
        assert!(!tiles.needs_plan());
        assert_eq!(tiles.next_visible_request(3, &ledger), Some(p7[0].clone()));
        assert_eq!(tiles.next_visible_request(4, &ledger), Some(p7[1].clone()));
        assert_eq!(
            tiles.next_visible_request(5, &ledger),
            None,
            "wanted visible requests remain capped at policy.in_flight"
        );
        assert_eq!(tiles.visible_in_flight_len(), 2);
        assert_eq!(tiles.in_flight_len(), 4);
        assert_eq!(
            ledger.cpu(),
            p6_bytes + p7.iter().map(TileKey::bytes).sum::<u64>() + p8[0].bytes()
        );

        // Once page 7 finishes, read-ahead still waits while page 6's abandoned tiles drain.
        for (generation, tile) in [(3, &p7[0]), (4, &p7[1])] {
            assert_eq!(
                tiles.delivered(generation, true, &mut ledger),
                Delivery::Ready(tile.clone())
            );
            tiles.uploaded(tile, generation as u32, &mut ledger);
        }
        assert_eq!(tiles.next_visible_request(6, &ledger), Some(p7[2].clone()));
        assert_eq!(
            tiles.delivered(6, true, &mut ledger),
            Delivery::Ready(p7[2].clone())
        );
        tiles.uploaded(&p7[2], 6, &mut ledger);
        assert_eq!(tiles.visible_in_flight_len(), 0);
        // Gens 1 and 2 stay charged until their own replies or cancellations arrive,
        // so read-ahead still waits for them rather than inferring completion from gen 3.
        assert_eq!(tiles.in_flight_len(), 2);
        assert_eq!(
            ledger.cpu(),
            p6_bytes + p7.iter().map(TileKey::bytes).sum::<u64>() + p8[0].bytes()
        );
        assert_eq!(tiles.next_ahead_request(7, &ledger), None);
        assert_eq!(tiles.cancelled(1, &mut ledger), Delivery::Stale);
        assert_eq!(tiles.cancelled(2, &mut ledger), Delivery::Stale);
        assert_eq!(tiles.in_flight_len(), 0);
        assert_eq!(
            ledger.cpu(),
            p7.iter().map(TileKey::bytes).sum::<u64>() + p8[0].bytes()
        );
        assert_eq!(tiles.next_ahead_request(7, &ledger), Some(p8[0].clone()));
        assert_eq!(
            tiles.delivered(7, true, &mut ledger),
            Delivery::Ready(p8[0].clone())
        );
        tiles.uploaded(&p8[0], 7, &mut ledger);

        // Verify next_ahead_request waits while an abandoned tile is still in flight.
        let p9 = [key(1, 9, 1.0, 0)];
        let p10 = [key(1, 10, 1.0, 0)];
        let p11 = vec![key(1, 11, 1.0, 0)];
        tiles.plan_with_bases(
            vec![p9[0].clone(), p10[0].clone()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(tiles.next_visible_request(8, &ledger), Some(p9[0].clone()));
        assert_eq!(tiles.next_visible_request(9, &ledger), Some(p10[0].clone()));
        // Out-of-order cancellation of a newer pending request (from `Queue::withdraw`)
        // must not retire older active abandoned requests or free their CPU leases early.
        let p12 = vec![key(1, 12, 1.0, 0)];
        let keep = tiles.invalidate_for_turn(12..=12, &mut ledger);
        assert!(keep.is_empty());
        tiles.plan_with_bases(
            p12.clone(),
            Vec::new(),
            Vec::new(),
            p11.clone(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(
            tiles.next_visible_request(10, &ledger),
            Some(p12[0].clone())
        );
        assert_eq!(tiles.in_flight_len(), 3);
        let cpu_with_three = ledger.cpu();
        let _ = tiles.invalidate_for_turn(11..=11, &mut ledger);
        assert_eq!(tiles.cancelled(10, &mut ledger), Delivery::Stale);
        assert_eq!(
            tiles.in_flight_len(),
            2,
            "older abandoned active requests stay in flight after newer pending cancel"
        );
        assert_eq!(
            ledger.cpu(),
            cpu_with_three - p12[0].bytes(),
            "older abandoned leases remain charged"
        );
        tiles.plan_with_bases(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            p11.clone(),
            Vec::new(),
            &mut ledger,
        );
        assert_eq!(
            tiles.next_ahead_request(11, &ledger),
            None,
            "read-ahead must not pile onto abandoned in-flight tiles"
        );
        assert_eq!(tiles.cancelled(8, &mut ledger), Delivery::Stale);
        assert_eq!(tiles.cancelled(9, &mut ledger), Delivery::Stale);
        assert_eq!(tiles.in_flight_len(), 0);
        assert_eq!(tiles.next_ahead_request(12, &ledger), Some(p11[0].clone()));

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn rapid_reversal_re_requests_same_tile_while_abandoned_lease_stays_charged() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(8 << 30)));
        assert_eq!(ledger.policy().in_flight, 2);
        let mut tiles = Tiles::<u32>::default();
        let a: Vec<_> = (0..2).map(|i| key(1, 5, 1.0, i * 512)).collect();
        let b = vec![key(1, 6, 1.0, 0)];

        for plan_b in [false, true] {
            tiles.plan(a.clone(), &mut ledger);
            assert_eq!(tiles.next_visible_request(1, &ledger), Some(a[0].clone()));
            assert_eq!(tiles.next_visible_request(2, &ledger), Some(a[1].clone()));
            assert_eq!(tiles.visible_in_flight_len(), 2);
            let a_bytes = a.iter().map(TileKey::bytes).sum::<u64>();
            assert_eq!(ledger.cpu(), a_bytes);

            // Turn A -> B (and optionally plan B) -> A before abandoned replies arrive.
            let _ = tiles.invalidate_for_turn(6..=6, &mut ledger);
            assert_eq!(tiles.visible_in_flight_len(), 0);
            assert_eq!(tiles.in_flight_len(), 2);
            assert_eq!(ledger.cpu(), a_bytes, "abandoned A leases stay charged");

            let mut b_bytes = 0u64;
            if plan_b {
                tiles.plan(b.clone(), &mut ledger);
                assert_eq!(tiles.next_visible_request(3, &ledger), Some(b[0].clone()));
                b_bytes = b[0].bytes();
                let _ = tiles.invalidate_for_turn(5..=5, &mut ledger);
            } else {
                let _ = tiles.invalidate_for_turn(5..=5, &mut ledger);
            }

            // Re-plan A: abandoned slots must not block fresh requests for A.
            tiles.plan(a.clone(), &mut ledger);
            assert_eq!(tiles.visible_in_flight_len(), 0);
            assert_eq!(tiles.next_visible_request(4, &ledger), Some(a[0].clone()));
            assert_eq!(tiles.next_visible_request(5, &ledger), Some(a[1].clone()));
            assert_eq!(tiles.visible_in_flight_len(), 2);
            assert_eq!(
                ledger.cpu(),
                a_bytes + b_bytes + a_bytes,
                "both abandoned and fresh CPU leases stay charged"
            );

            // Cancelling the abandoned generation must release only its own lease
            // and never retire the live generation for the same key.
            assert_eq!(tiles.cancelled(1, &mut ledger), Delivery::Stale);
            assert_eq!(tiles.visible_in_flight_len(), 2);
            assert_eq!(ledger.cpu(), a_bytes + b_bytes + a[1].bytes());

            // Fresh generations deliver and make A sharp without waiting for gen 2.
            for (generation, tile) in [(4, &a[0]), (5, &a[1])] {
                assert_eq!(
                    tiles.delivered(generation, true, &mut ledger),
                    Delivery::Ready(tile.clone())
                );
                tiles.uploaded(tile, generation as u32, &mut ledger);
            }
            assert!(matches!(
                tiles.reveal_page(&a[0], &a),
                PageReveal::Complete(ref imgs) if imgs.len() == 2
            ));
            let _ = tiles.cancelled(2, &mut ledger);
            if plan_b {
                let _ = tiles.cancelled(3, &mut ledger);
            }
            assert_eq!(tiles.in_flight_len(), 0);

            tiles.close(&mut ledger);
            tiles.frame_painted(&mut ledger);
            tiles.frame_painted(&mut ledger);
            assert!(ledger.is_empty());
        }
    }

    #[test]
    fn invalidate_for_turn_preserves_partly_painted_rows_on_same_frame_return_only() {
        let mut ledger = Ledger::new(Policy::for_memory(Some(8 << 30)));
        let mut tiles = Tiles::<u32>::default();
        let row0 = TileKey {
            document: 1,
            revision: Arc::from("r1"),
            appearance: 0,
            page: 5,
            scale: 1.0_f64.to_bits(),
            rotation: 0,
            raster: (512, 1024),
            rect: [0, 0, 512, 512],
        };
        let row1 = TileKey {
            rect: [0, 512, 512, 512],
            ..row0.clone()
        };
        let page6 = vec![key(1, 6, 1.0, 0)];

        // Paint row 0 sharp on frame 1, then expose row 1 (still decoding).
        tiles.plan(vec![row0.clone()], &mut ledger);
        assert_eq!(tiles.next_visible_request(1, &ledger), Some(row0.clone()));
        assert_eq!(
            tiles.delivered(1, true, &mut ledger),
            Delivery::Ready(row0.clone())
        );
        tiles.uploaded(&row0, 10, &mut ledger);
        tiles.painted(&row0, &mut ledger);
        tiles.frame_painted(&mut ledger);

        tiles.plan(vec![row0.clone(), row1.clone()], &mut ledger);
        assert_eq!(tiles.next_visible_request(2, &ledger), Some(row1.clone()));
        assert!(tiles.has_painted_same_raster(&row0));

        // Leave page 5 and return before page 6 is planned or painted: row 0
        // stayed on screen, so sharp row 0 must not flash back to a blank shell,
        // and row 1 can be re-requested immediately.
        let _ = tiles.invalidate_for_turn(6..=6, &mut ledger);
        let _ = tiles.invalidate_for_turn(5..=5, &mut ledger);
        tiles.plan(vec![row0.clone(), row1.clone()], &mut ledger);
        assert!(tiles.has_painted_same_raster(&row0));
        let summary = tiles.summarize_frame(&[Some((&row0, &[row0.clone(), row1.clone()]))]);
        assert!(matches!(
            tiles.reveal_page_with_summary(
                &row0,
                &[row0.clone(), row1.clone()],
                summary[0].as_ref().unwrap()
            ),
            PageReveal::Complete(ref imgs) if imgs.len() == 1 && imgs[0].0 == &row0
        ));
        assert_eq!(
            tiles.next_visible_request(3, &ledger),
            Some(row1.clone()),
            "row 1 must re-request immediately without waiting for abandoned gen 2"
        );

        // Once page 6 IS planned and painted, returning to page 5 must demote
        // row 0 to Retained and wait for D33 complete reveal instead of showing
        // partial rows.
        let _ = tiles.invalidate_for_turn(6..=6, &mut ledger);
        tiles.plan(page6.clone(), &mut ledger);
        tiles.frame_painted(&mut ledger);
        let _ = tiles.invalidate_for_turn(5..=5, &mut ledger);
        tiles.plan(vec![row0.clone(), row1.clone()], &mut ledger);
        assert!(!tiles.has_painted_same_raster(&row0));
        let summary = tiles.summarize_frame(&[Some((&row0, &[row0.clone(), row1.clone()]))]);
        assert!(matches!(
            tiles.reveal_page_with_summary(
                &row0,
                &[row0.clone(), row1.clone()],
                summary[0].as_ref().unwrap()
            ),
            PageReveal::Shell
        ));

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn a_tight_landing_falls_back_to_complete_nearest_rows_before_the_base() {
        let tile = key(1, 1, 1., 0);
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 6 * tile.bytes(),
            gpu_bytes: 6 * tile.bytes(),
            read_ahead: true,
            read_ahead_pages: 2,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let mut id = 0;
        let mut draw = |tiles: &mut Tiles<u32>, ledger: &mut Ledger, key: &TileKey| {
            assert_eq!(
                tiles.delivered(id, true, ledger),
                Delivery::Ready(key.clone())
            );
            tiles.uploaded(key, 1, ledger);
            id += 1;
        };
        let target = (0..6).map(|i| key(1, 2, 1., i * 512)).collect::<Vec<_>>();
        let mut ahead = target.clone();
        let row = |y| {
            (0..3)
                .map(|i| TileKey {
                    rect: [i * 512, y, 512, 512],
                    ..tile.clone()
                })
                .collect::<Vec<_>>()
        };
        let first = row(512);
        ahead.extend(first.clone());
        ahead.extend(row(1024));
        let base = key(1, 1, 0.5, 0);
        tiles.set_read_ahead(ReadAhead::Landing(target.len()));
        tiles.plan_with_bases(
            vec![tile.clone()],
            vec![],
            vec![],
            ahead,
            vec![base.clone()],
            &mut ledger,
        );
        assert_eq!(tiles.next_visible_request(0, &ledger), Some(tile.clone()));
        draw(&mut tiles, &mut ledger, &tile);
        for (i, k) in first.iter().enumerate() {
            assert!(tiles.next_base_request(i as u64 + 1).is_none());
            assert_eq!(
                tiles.next_ahead_request(i as u64 + 1, &ledger).as_ref(),
                Some(k)
            );
            draw(&mut tiles, &mut ledger, k);
        }
        assert_eq!(tiles.next_base_request(4), Some(base.clone()));
        draw(&mut tiles, &mut ledger, &base);
        assert!(tiles.next_ahead_request(5, &ledger).is_none());
        assert_eq!(
            ledger.used(),
            5 * tile.bytes(),
            "no partial landing or second strip"
        );
        tiles.close(&mut ledger);
        assert!(ledger.is_empty());
    }

    #[test]
    fn a_late_thumbnail_frees_the_last_tile_of_a_blocked_landing() {
        let bytes = key(1, 1, 1., 0).bytes();
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: 24 * bytes,
            gpu_bytes: 24 * bytes,
            read_ahead: true,
            read_ahead_pages: 2,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let thumb = key(1, 1, 0.25, 0);
        tiles.plan_with_rail(vec![], vec![thumb.clone()], vec![], vec![], &mut ledger);
        assert_eq!(tiles.next_rail_request(1, &ledger), Some(thumb));
        let page = |p| (0..12).map(|i| key(1, p, 1., i * 512)).collect::<Vec<_>>();
        tiles.set_read_ahead(ReadAhead::Landing(12));
        tiles.plan_ahead(page(2), page(3), &mut ledger);
        assert!(tiles.admitted_ahead().is_empty());
        assert!(!tiles.can_retry_group(&ledger));
        assert_eq!(tiles.delivered(1, true, &mut ledger), Delivery::Stale);
        assert!(tiles.can_retry_group(&ledger));
        tiles.plan_ahead(page(2), page(3), &mut ledger);
        assert_eq!(tiles.admitted_ahead(), page(3));
        assert!(!tiles.can_retry_group(&ledger));
    }

    #[test]
    fn a_cancelled_landing_base_can_be_requested_again_without_moving() {
        let mut ledger = ledger();
        let mut tiles = Tiles::<u32>::default();
        let (sharp, base, _) = cold_partial_keys();
        tiles.set_read_ahead(ReadAhead::Landing(0));
        let plan = |tiles: &mut Tiles<u32>, ledger: &mut Ledger| {
            tiles.plan_with_bases(
                vec![sharp.clone()],
                vec![],
                vec![],
                vec![],
                vec![base.clone()],
                ledger,
            );
        };
        plan(&mut tiles, &mut ledger);
        settle(&mut tiles, &mut ledger, 1);
        assert_eq!(tiles.next_base_request(201), Some(base.clone()));
        tiles.base_failed(201, true, &mut ledger);
        assert!(tiles.needs_plan());
        plan(&mut tiles, &mut ledger);
        assert_eq!(tiles.next_base_request(202), Some(base));
    }

    #[test]
    fn a_cancelled_lease_retries_only_a_landing_that_can_fit_after_release() {
        for count in [12, 13] {
            let bytes = key(1, 1, 1., 0).bytes();
            let mut ledger = Ledger::new(Policy {
                cpu_bytes: 24 * bytes,
                gpu_bytes: 24 * bytes,
                read_ahead: true,
                read_ahead_pages: 2,
                ..Policy::CONSTRAINED
            });
            let mut tiles = Tiles::<u32>::default();
            let page = |p, n: u32| (0..n).map(|i| key(1, p, 1., i * 512)).collect::<Vec<_>>();
            tiles.plan(page(1, 1), &mut ledger);
            assert!(tiles.next_visible_request(1, &ledger).is_some());
            tiles.invalidate_for_turn(2..=2, &mut ledger);
            let coming = page(3, count);
            tiles.set_read_ahead(ReadAhead::Landing(coming.len()));
            tiles.plan_ahead(page(2, 12), coming.clone(), &mut ledger);
            assert_eq!(ledger.used(), 13 * bytes);
            assert!(!tiles.needs_plan());
            assert_eq!(tiles.cancelled(1, &mut ledger), Delivery::Stale);
            assert_eq!(tiles.needs_plan(), count == 12);
            if count == 12 {
                tiles.plan_ahead(page(2, 12), coming, &mut ledger);
                assert_eq!(ledger.used(), 24 * bytes);
                assert!(!tiles.needs_plan());
            }
            tiles.close(&mut ledger);
            assert!(ledger.is_empty());
        }
    }

    #[test]
    fn abandoned_lease_release_triggers_replan_for_deferred_primary_ahead_once() {
        let tile_bytes = key(1, 1, 1.0, 0).bytes();
        // Combined pool/share = 48 tiles (COMBINED_FLOOR). Two 12-tile pages take
        // 48 tiles combined (CPU+GPU), so coming page 3 fits only once page 1's
        // abandoned decodes release their CPU leases.
        let mut ledger = Ledger::new(Policy {
            cpu_bytes: tile_bytes * 24,
            gpu_bytes: tile_bytes * 24,
            in_flight: 2,
            read_ahead: true,
            read_ahead_pages: 1,
            ..Policy::CONSTRAINED
        });
        let mut tiles = Tiles::<u32>::default();
        let page_tiles = |page: u32, count: u32| -> Vec<TileKey> {
            (0..count).map(|i| key(1, page, 1.0, i * 512)).collect()
        };
        let p1 = page_tiles(1, 12);
        let p2 = page_tiles(2, 12);
        let p3 = page_tiles(3, 12);

        tiles.plan(p1.clone(), &mut ledger);
        assert_eq!(tiles.next_visible_request(1, &ledger), Some(p1[0].clone()));
        assert_eq!(tiles.next_visible_request(2, &ledger), Some(p1[1].clone()));

        // Turn to page 2 while 2 tiles of page 1 are abandoned: page 2 reserves,
        // but coming page 3 (24 combined + 24 for page 2 + 2 abandoned = 50 > 48)
        // is deferred.
        let _ = tiles.invalidate_for_turn(2..=2, &mut ledger);
        tiles.set_read_ahead(ReadAhead::Paged(Some(p3.len())));
        tiles.plan_with_bases(
            p2.clone(),
            Vec::new(),
            Vec::new(),
            p3.clone(),
            Vec::new(),
            &mut ledger,
        );
        assert!(!tiles.needs_plan());
        assert!(
            p3.iter().all(|k| !tiles.entries.contains_key(k)),
            "coming row was deferred while abandoned leases consumed share"
        );

        // Retiring the first abandoned lease keeps waiting; retiring the last one
        // requests one replan so the coming row is reconsidered.
        assert_eq!(tiles.cancelled(1, &mut ledger), Delivery::Stale);
        assert!(!tiles.needs_plan());
        assert_eq!(tiles.cancelled(2, &mut ledger), Delivery::Stale);
        assert!(
            tiles.needs_plan(),
            "releasing the last abandoned lease must request replan for deferred ahead"
        );
        tiles.plan_with_bases(
            p2.clone(),
            Vec::new(),
            Vec::new(),
            p3.clone(),
            Vec::new(),
            &mut ledger,
        );
        assert!(!tiles.needs_plan());
        assert!(
            p3.iter().all(|k| tiles.entries.contains_key(k)),
            "replan admitted the coming row whole once the abandoned leases freed"
        );

        // A coming row that can never fit even with no abandoned/draining leases
        // must not trigger needs_plan() repeatedly.
        let huge_ahead = page_tiles(4, 20);
        tiles.set_read_ahead(ReadAhead::Paged(Some(huge_ahead.len())));
        tiles.plan_with_bases(
            p2,
            Vec::new(),
            Vec::new(),
            huge_ahead,
            Vec::new(),
            &mut ledger,
        );
        assert!(!tiles.needs_plan());

        tiles.close(&mut ledger);
        tiles.frame_painted(&mut ledger);
        tiles.frame_painted(&mut ledger);
        assert!(ledger.is_empty());
    }
}
