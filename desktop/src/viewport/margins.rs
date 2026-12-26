//! Reading-only margin hiding (#3611): detects wide white/off-white page
//! margins from low-resolution engine probes and groups pages by intrinsic size
//! kind and odd/even parity so pages of a kind share one stable crop without
//! modifying the file.
use crate::{
    layout::{PageBox, page_transform},
    pilot_edit::geometry::pdf_point,
    tiles,
};
use std::collections::HashSet;

/// Longest side (in pixels) of low-resolution probes rendered to detect margins.
pub(super) const MAX_PROBE_SIDE: u32 = 400;

/// Minimum total horizontal or vertical margin fraction saved before cropping.
const MIN_TOTAL_TRIM: f64 = 0.04;

/// Minimum retained fraction of width or height after cropping.
const MIN_CROP_SPAN: f64 = 0.15;

/// Comfortable breathing room (in PDF points) kept around detected ink.
const BREATHING_PADDING_PT: f64 = 12.0;

/// Maximum per-side breathing padding as a fraction of page extent on tiny pages.
const MAX_PADDING_FRACTION: f64 = 0.035;

/// Extra normalized padding around live annotations so pins/handles stay clear.
const ANNOTATION_PADDING: f64 = 0.015;

/// Smallest per-side horizontal shift between odd and even pages considered a
/// genuine mirrored/alternating gutter rather than symmetric jitter.
const MIRROR_SHIFT_THRESHOLD: f64 = 0.025;

/// Pages in a `SizeKind` at or below this count are all sampled up front; larger
/// kinds sample a stratified subset spanning odd and even interior pages.
const FULL_SAMPLE_THRESHOLD: usize = 16;

/// Stratified initial sample count per `SizeKind` for longer documents.
const STRATIFIED_SAMPLE_COUNT: usize = 8;

/// Normalized content rectangle `[left, top, right, bottom]` inside `[0, 1]²`
/// in the page's intrinsic upright reading frame (matching `pilot_edit::geometry`
/// marker space: `(0, 0)` top-left, `(1, 1)` bottom-right).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MarginCrop {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl MarginCrop {
    pub(crate) fn width(self) -> f64 {
        (self.right - self.left).max(0.0)
    }

    pub(crate) fn height(self) -> f64 {
        (self.bottom - self.top).max(0.0)
    }

    pub(crate) fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub(crate) fn padded(self, pad_x: f64, pad_y: f64) -> Self {
        Self {
            left: (self.left - pad_x).clamp(0.0, 1.0),
            top: (self.top - pad_y).clamp(0.0, 1.0),
            right: (self.right + pad_x).clamp(0.0, 1.0),
            bottom: (self.bottom + pad_y).clamp(0.0, 1.0),
        }
    }

    pub(crate) fn is_worth_cropping(self) -> bool {
        (1.0 - self.width()) >= MIN_TOTAL_TRIM || (1.0 - self.height()) >= MIN_TOTAL_TRIM
    }

    pub(crate) fn enforce_min_size(self) -> Self {
        let (left, right) = expand_span_centered(self.left, self.right, MIN_CROP_SPAN);
        let (top, bottom) = expand_span_centered(self.top, self.bottom, MIN_CROP_SPAN);
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(crate) fn expand_horizontal_to_width(self, target_width: f64) -> Self {
        let (left, right) = expand_span_centered(self.left, self.right, target_width);
        Self {
            left,
            right,
            ..self
        }
    }

    /// Projects this intrinsic reading-space crop back into PDF user-space
    /// `PageBox::view_box`, respecting intrinsic `/Rotate` and non-zero origins.
    pub(crate) fn to_page_box(self, full: PageBox) -> PageBox {
        let p0 = pdf_point(full, [self.left, self.top]);
        let p1 = pdf_point(full, [self.right, self.bottom]);
        let [fx0, fy0, fx1, fy1] = full.view_box;
        let x0 = p0[0].min(p1[0]).clamp(fx0, fx1);
        let y0 = p0[1].min(p1[1]).clamp(fy0, fy1);
        let x1 = p0[0].max(p1[0]).clamp(fx0, fx1);
        let y1 = p0[1].max(p1[1]).clamp(fy0, fy1);
        if x1 <= x0 || y1 <= y0 {
            return full;
        }
        PageBox {
            view_box: [x0, y0, x1, y1],
            ..full
        }
    }
}

fn expand_span_centered(start: f64, end: f64, target: f64) -> (f64, f64) {
    let start = start.clamp(0.0, 1.0);
    let end = end.clamp(start, 1.0);
    let current = end - start;
    let target = target.clamp(current, 1.0);
    if target <= current + 1e-12 {
        return (start, end);
    }
    let mid = (start + end) * 0.5;
    let half = target * 0.5;
    let mut left = mid - half;
    let mut right = mid + half;
    if left < 0.0 {
        right = (right - left).min(1.0);
        left = 0.0;
    }
    if right > 1.0 {
        left = (left - (right - 1.0)).max(0.0);
        right = 1.0;
    }
    (left, right)
}

/// Stable non-zero tile-key digest for a cropped `display` box, or `0` when
/// `display` matches the full uncropped `full` page box.
pub(crate) fn crop_digest(full: PageBox, display: PageBox) -> u64 {
    if full.view_box == display.view_box {
        return 0;
    }
    let mut bytes = [0u8; 32];
    for (index, coord) in display.view_box.into_iter().enumerate() {
        bytes[index * 8..(index + 1) * 8].copy_from_slice(&coord.to_bits().to_le_bytes());
    }
    let hash = tiles::digest(&bytes);
    if hash == 0 { 1 } else { hash }
}

/// Maps normalized `(x_frac, y_frac)` on `old_box` to the corresponding point on
/// `new_box` at `view_rotation`, holding the same document coordinate in place
/// across margin crop toggles and settles.
pub(crate) fn remap_anchor_fractions(
    old_box: PageBox,
    new_box: PageBox,
    view_rotation: u16,
    old_x: f64,
    old_y: f64,
) -> (f64, f64) {
    if old_box.view_box == new_box.view_box {
        return (old_x, old_y);
    }
    let rot = (old_box.rotation + view_rotation) % 360;
    let ([a0, b0, c0, d0, e0, f0], w0, h0) =
        page_transform(old_box.view_box, old_box.user_unit, 1.0, rot);
    let det = a0 * d0 - b0 * c0;
    if det.abs() < 1e-12 || w0 <= 0.0 || h0 <= 0.0 {
        return (old_x, old_y);
    }
    let rx = old_x.clamp(0.0, 1.0) * w0 - e0;
    let ry = old_y.clamp(0.0, 1.0) * h0 - f0;
    let pdf_x = (d0 * rx - c0 * ry) / det;
    let pdf_y = (a0 * ry - b0 * rx) / det;

    let ([a1, b1, c1, d1, e1, f1], w1, h1) =
        page_transform(new_box.view_box, new_box.user_unit, 1.0, rot);
    if w1 <= 0.0 || h1 <= 0.0 {
        return (old_x, old_y);
    }
    let new_x = ((a1 * pdf_x + c1 * pdf_y + e1) / w1).clamp(0.0, 1.0);
    let new_y = ((b1 * pdf_x + d1 * pdf_y + f1) / h1).clamp(0.0, 1.0);
    (new_x, new_y)
}

/// Maps a vertical fraction `0..1` along the full uncropped page (`full`) to the
/// corresponding fraction along `display` in `view_rotation` (for `reveal_at`).
pub(crate) fn map_full_y_to_cropped(
    full: PageBox,
    display: PageBox,
    view_rotation: u16,
    full_y_fraction: f64,
) -> f64 {
    remap_anchor_fractions(full, display, view_rotation, 0.5, full_y_fraction).1
}

/// Dimensions and intrinsic transform for rendering a margin probe of one page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ProbeSpec {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub rotation: u16,
}

/// Computes an aspect-preserving upright probe raster (`<= MAX_PROBE_SIDE` px).
pub(crate) fn probe_raster(page_box: PageBox) -> Option<ProbeSpec> {
    let (natural_w, natural_h) = page_box.turned_size(0);
    if !natural_w.is_finite() || !natural_h.is_finite() || natural_w <= 0.0 || natural_h <= 0.0 {
        return None;
    }
    let long = natural_w.max(natural_h);
    let scale = f64::from(MAX_PROBE_SIDE) / long;
    let width = (natural_w * scale)
        .round()
        .clamp(1.0, f64::from(MAX_PROBE_SIDE)) as u32;
    let height = (natural_h * scale)
        .round()
        .clamp(1.0, f64::from(MAX_PROBE_SIDE)) as u32;
    Some(ProbeSpec {
        width,
        height,
        scale,
        rotation: page_box.rotation % 360,
    })
}

/// Margin detection outcome for a single probed page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PageProbe {
    Trimmed(MarginCrop),
    FullBleed,
    Blank,
    Failed,
}

/// Run in the view pump. Missing rows, unavailable images and errors
/// cannot establish that the edges are empty.
pub(super) fn measure(
    page: PageBox,
    reply: &Result<crate::engine::Reply, crate::engine::Error>,
) -> PageProbe {
    use crate::engine::Reply;
    match reply {
        Ok(Reply::Tile(tile)) => detect_page_margins(tile.width, tile.height, &tile.pixels, page),
        Ok(Reply::DjvuTile(tile)) if tile.present => {
            detect_page_margins(tile.rect[2], tile.rect[3], &tile.pixels, page)
        }
        _ => PageProbe::Failed,
    }
}

/// Detects wide white/off-white margins from an upright BGRA probe raster
/// (BGRA byte order as produced by `Viewer::pump`).
pub(crate) fn detect_page_margins(
    width: u32,
    height: u32,
    bgra: &[u8],
    page_box: PageBox,
) -> PageProbe {
    let w = width as usize;
    let h = height as usize;
    if w < 4 || h < 4 || bgra.len() < w.saturating_mul(h).saturating_mul(4) {
        return PageProbe::FullBleed;
    }

    // 1. Sample 2px perimeter ring to estimate paper background color via median.
    let mut hist_b = [0u32; 256];
    let mut hist_g = [0u32; 256];
    let mut hist_r = [0u32; 256];
    let mut border_count = 0u32;
    let mut record_border = |x: usize, y: usize| {
        let offset = (y * w + x) * 4;
        hist_b[bgra[offset] as usize] += 1;
        hist_g[bgra[offset + 1] as usize] += 1;
        hist_r[bgra[offset + 2] as usize] += 1;
        border_count += 1;
    };
    let ring = 2usize.min(w / 2).min(h / 2);
    for y in 0..ring {
        for x in 0..w {
            record_border(x, y);
            record_border(x, h - 1 - y);
        }
    }
    for y in ring..h.saturating_sub(ring) {
        for x in 0..ring {
            record_border(x, y);
            record_border(w - 1 - x, y);
        }
    }
    if border_count == 0 {
        return PageProbe::FullBleed;
    }

    let bg_b = histogram_percentile(&hist_b, border_count, 50);
    let bg_g = histogram_percentile(&hist_g, border_count, 50);
    let bg_r = histogram_percentile(&hist_r, border_count, 50);

    // Non-white/colored/dark pages stay uncropped (`FullBleed`).
    let luma = (77u32 * u32::from(bg_r) + 150u32 * u32::from(bg_g) + 29u32 * u32::from(bg_b)) >> 8;
    let chroma = bg_r.max(bg_g).max(bg_b) - bg_r.min(bg_g).min(bg_b);
    if luma < 205 || chroma > 45 {
        return PageProbe::FullBleed;
    }

    // 2. Estimate perimeter background noise using median absolute deviation (MAD).
    let mut hist_dev = [0u32; 256];
    let pixel_diff = |x: usize, y: usize| -> u8 {
        let offset = (y * w + x) * 4;
        bgra[offset]
            .abs_diff(bg_b)
            .max(bgra[offset + 1].abs_diff(bg_g))
            .max(bgra[offset + 2].abs_diff(bg_r))
    };
    for y in 0..ring {
        for x in 0..w {
            hist_dev[pixel_diff(x, y) as usize] += 1;
            hist_dev[pixel_diff(x, h - 1 - y) as usize] += 1;
        }
    }
    for y in ring..h.saturating_sub(ring) {
        for x in 0..ring {
            hist_dev[pixel_diff(x, y) as usize] += 1;
            hist_dev[pixel_diff(w - 1 - x, y) as usize] += 1;
        }
    }
    let mad = histogram_percentile(&hist_dev, border_count, 50);
    let threshold = (1u16 + 2 * u16::from(mad)).min(12) as u8;
    let noisy = mad > 0;

    // 3. Build ink mask and find content bounding box.
    // On clean digital pages (`mad == 0`), any ink pixel counts so 1px hairlines
    // and faint page numbers survive. On noisy scans (`mad > 0`), require at
    // least one ink neighbor in a 3x3 window to discard isolated 1px dust specks.
    let mut mask = vec![0u8; w * h];
    let mut raw_ink_count = 0usize;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            if pixel_diff(x, y) >= threshold {
                mask[row + x] = 1;
                raw_ink_count += 1;
            }
        }
    }
    if raw_ink_count == 0 {
        return PageProbe::Blank;
    }

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found_ink = false;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            if mask[row + x] == 0 {
                continue;
            }
            if noisy && !has_ink_neighbor(&mask, w, h, x, y) {
                continue;
            }
            found_ink = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if !found_ink {
        return PageProbe::Blank;
    }

    // 4. Convert to normalized coordinates with comfortable point-based breathing padding.
    let raw = MarginCrop {
        left: min_x as f64 / w as f64,
        top: min_y as f64 / h as f64,
        right: (max_x + 1) as f64 / w as f64,
        bottom: (max_y + 1) as f64 / h as f64,
    };
    let (natural_w, natural_h) = page_box.turned_size(0);
    let pad_x = if natural_w > 0.0 {
        ((BREATHING_PADDING_PT / natural_w) + 1.0 / w as f64).min(MAX_PADDING_FRACTION)
    } else {
        1.0 / w as f64
    };
    let pad_y = if natural_h > 0.0 {
        ((BREATHING_PADDING_PT / natural_h) + 1.0 / h as f64).min(MAX_PADDING_FRACTION)
    } else {
        1.0 / h as f64
    };
    let crop = raw.padded(pad_x, pad_y).enforce_min_size();
    if crop.is_worth_cropping() {
        PageProbe::Trimmed(crop)
    } else {
        PageProbe::FullBleed
    }
}

fn histogram_percentile(hist: &[u32; 256], total: u32, pct: u32) -> u8 {
    let target = (u64::from(total) * u64::from(pct)) / 100;
    let mut acc = 0u64;
    for (value, &count) in hist.iter().enumerate() {
        acc += u64::from(count);
        if acc > target {
            return value as u8;
        }
    }
    255
}

fn has_ink_neighbor(mask: &[u8], w: usize, h: usize, x: usize, y: usize) -> bool {
    let y0 = y.saturating_sub(1);
    let y1 = (y + 1).min(h - 1);
    let x0 = x.saturating_sub(1);
    let x1 = (x + 1).min(w - 1);
    for ny in y0..=y1 {
        let row = ny * w;
        for nx in x0..=x1 {
            if (nx != x || ny != y) && mask[row + nx] != 0 {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Debug)]
struct KindState {
    rep_size: (f64, f64),
    pages: Vec<u32>,
    sample_targets: Vec<u32>,
    settled: bool,
    odd_crop: Option<MarginCrop>,
    even_crop: Option<MarginCrop>,
}

impl KindState {
    fn crop_for_page(&self, page: usize) -> Option<MarginCrop> {
        if !self.settled {
            return None;
        }
        if page % 2 == 1 {
            self.odd_crop.or(self.even_crop)
        } else {
            self.even_crop.or(self.odd_crop)
        }
    }
}

/// Per-document reading-margin detector and page-kind grouper.
#[derive(Clone, Debug, Default)]
pub(crate) struct Margins {
    page_count: usize,
    page_kinds: Vec<usize>,
    kinds: Vec<KindState>,
    probes: Vec<Option<PageProbe>>,
    visible: Vec<usize>,
    pub(super) dirty: HashSet<usize>,
}

impl Margins {
    pub(crate) fn new(pages: &[PageBox]) -> Self {
        let mut page_kinds = Vec::with_capacity(pages.len());
        let mut kinds: Vec<KindState> = Vec::new();
        for (index, page_box) in pages.iter().enumerate() {
            let size = page_box.turned_size(0);
            let kind_index = kinds
                .iter()
                .position(|kind| same_size_kind(kind.rep_size, size))
                .unwrap_or_else(|| {
                    let next = kinds.len();
                    kinds.push(KindState {
                        rep_size: size,
                        pages: Vec::new(),
                        sample_targets: Vec::new(),
                        settled: false,
                        odd_crop: None,
                        even_crop: None,
                    });
                    next
                });
            kinds[kind_index].pages.push(index as u32 + 1);
            page_kinds.push(kind_index);
        }
        for kind in &mut kinds {
            kind.sample_targets = select_sample_targets(&kind.pages);
            if kind.sample_targets.is_empty() {
                kind.settled = true;
            }
        }
        Self {
            page_count: pages.len(),
            page_kinds,
            kinds,
            probes: vec![None; pages.len()],
            visible: Vec::new(),
            dirty: HashSet::new(),
        }
    }

    pub(crate) fn matches_pages(&self, pages: &[PageBox]) -> bool {
        if self.page_count != pages.len() {
            return false;
        }
        for (index, page_box) in pages.iter().enumerate() {
            let Some(&kind_idx) = self.page_kinds.get(index) else {
                return false;
            };
            if !same_size_kind(self.kinds[kind_idx].rep_size, page_box.turned_size(0)) {
                return false;
            }
        }
        true
    }

    pub(crate) fn has_samples(&self) -> bool {
        self.probes.iter().any(Option::is_some)
    }

    #[cfg(test)]
    /// True while the `SizeKind` of `page` still waits for its initial sample
    /// batch to finish (probes run at high priority until settled).
    pub(crate) fn needs_settle_for(&self, page: usize) -> bool {
        let Some(&kind_idx) = page.checked_sub(1).and_then(|i| self.page_kinds.get(i)) else {
            return false;
        };
        !self.kinds[kind_idx].settled
    }

    #[cfg(test)]
    pub(crate) fn is_kind_settled(&self, page: usize) -> bool {
        !self.needs_settle_for(page)
    }

    pub(crate) fn observe_visible(&mut self, visible_pages: &[usize]) {
        self.visible.clear();
        self.visible.extend_from_slice(visible_pages);
    }

    /// Never read unrelated groups. Measure the visible sheet before the
    /// interior samples that determine its group's common crop.
    pub(crate) fn next_probe(&self, current: usize) -> Option<u32> {
        let pages = || std::iter::once(current).chain(self.visible.iter().copied());
        for page in pages() {
            let Some(&kind) = self.page_kinds.get(page.wrapping_sub(1)) else {
                continue;
            };
            let group = &self.kinds[kind];
            if self.probes[page - 1].is_none()
                && (!group.settled || group.crop_for_page(page).is_some())
            {
                return Some(page as u32);
            }
        }
        for page in pages() {
            let Some(&kind) = self.page_kinds.get(page.wrapping_sub(1)) else {
                continue;
            };
            let group = &self.kinds[kind];
            if !group.settled
                && let Some(target) = group
                    .sample_targets
                    .iter()
                    .copied()
                    .filter(|&p| self.probes[p as usize - 1].is_none())
                    .min_by_key(|&p| (p as usize).abs_diff(page))
            {
                return Some(target);
            }
        }
        None
    }

    /// Records the probe outcome for 1-based `page`. Returns `true` when
    /// displayed page crops may have changed (a kind just settled, or a newly
    /// probed page in a settled kind is an outlier/full-bleed needing expansion).
    pub(crate) fn record_probe(&mut self, page: u32, probe: PageProbe) -> bool {
        let Some(index) = page.checked_sub(1).map(|i| i as usize) else {
            return false;
        };
        if index >= self.probes.len() {
            return false;
        }
        self.probes[index] = Some(probe);
        let kind_idx = self.page_kinds[index];
        let kind = &mut self.kinds[kind_idx];
        if !kind.settled {
            let all_sampled = kind
                .sample_targets
                .iter()
                .all(|&target| self.probes[target as usize - 1].is_some());
            if !all_sampled {
                return false;
            }
            kind.settled = true;
            let (odd, even) = compute_kind_group_crops(&kind.sample_targets, &self.probes);
            kind.odd_crop = odd;
            kind.even_crop = even;
            if odd.is_none() && even.is_none() {
                return false;
            }
            self.dirty.extend(
                kind.pages
                    .iter()
                    .map(|&p| p as usize)
                    .filter(|&p| matches!(self.probes[p - 1], Some(PageProbe::Trimmed(_)))),
            );
            return true;
        }
        if kind.crop_for_page(page as usize).is_some() {
            self.dirty.insert(page as usize);
            return true;
        }
        false
    }

    /// Effective reading crop for 1-based `page`, combining its settled kind
    /// crop with its own probed box (if wider/full-bleed) and any live
    /// annotations on that page so no content or annotation is clipped.
    pub(crate) fn effective_crop(
        &self,
        page: usize,
        annotation_rects: &[MarginCrop],
    ) -> Option<MarginCrop> {
        let index = page.checked_sub(1)?;
        let &kind_idx = self.page_kinds.get(index)?;
        let group = self.kinds[kind_idx].crop_for_page(page)?;
        let mut crop = match self.probes.get(index).copied().flatten() {
            Some(PageProbe::FullBleed) => return None,
            Some(PageProbe::Trimmed(own)) => group.union(own),
            Some(PageProbe::Blank | PageProbe::Failed) | None => return None,
        };
        for &rect in annotation_rects {
            crop = crop.union(rect.padded(ANNOTATION_PADDING, ANNOTATION_PADDING));
        }
        let crop = crop.enforce_min_size();
        crop.is_worth_cropping().then_some(crop)
    }

    pub(super) fn keep_whole(&mut self, page: usize) {
        self.probes[page - 1] = Some(PageProbe::FullBleed);
    }
}

fn same_size_kind(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() <= a.0 * 0.02 + 2.0 && (a.1 - b.1).abs() <= a.1 * 0.02 + 2.0
}

fn select_sample_targets(kind_pages: &[u32]) -> Vec<u32> {
    if kind_pages.len() <= FULL_SAMPLE_THRESHOLD {
        return kind_pages.to_vec();
    }
    let odd: Vec<u32> = kind_pages.iter().copied().filter(|p| p % 2 == 1).collect();
    let even: Vec<u32> = kind_pages.iter().copied().filter(|p| p % 2 == 0).collect();
    let mut targets = Vec::with_capacity(STRATIFIED_SAMPLE_COUNT);
    let mut pick_from = |pool: &[u32], count: usize| {
        if pool.is_empty() || count == 0 {
            return;
        }
        if pool.len() <= count {
            targets.extend_from_slice(pool);
            return;
        }
        // Span interior 10%..90% of the pool so a full-bleed cover on page 1
        // or back cover on the last page never crowds out body pages.
        let n = pool.len();
        for slot in 0..count {
            let frac = if count == 1 {
                0.5
            } else {
                0.1 + 0.8 * (slot as f64 / (count - 1) as f64)
            };
            let idx = ((n - 1) as f64 * frac).round() as usize;
            let page = pool[idx.min(n - 1)];
            if !targets.contains(&page) {
                targets.push(page);
            }
        }
    };
    if !odd.is_empty() && !even.is_empty() {
        let half = STRATIFIED_SAMPLE_COUNT / 2;
        pick_from(&odd, half);
        pick_from(&even, STRATIFIED_SAMPLE_COUNT - half);
    } else if !odd.is_empty() {
        pick_from(&odd, STRATIFIED_SAMPLE_COUNT);
    } else {
        pick_from(&even, STRATIFIED_SAMPLE_COUNT);
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}

fn compute_kind_group_crops(
    sample_targets: &[u32],
    probes: &[Option<PageProbe>],
) -> (Option<MarginCrop>, Option<MarginCrop>) {
    let mut odd_samples = Vec::new();
    let mut even_samples = Vec::new();
    let mut full_bleed_count = 0usize;
    for &page in sample_targets {
        match probes.get(page as usize - 1).copied().flatten() {
            Some(PageProbe::Trimmed(crop)) => {
                if page % 2 == 1 {
                    odd_samples.push(crop);
                } else {
                    even_samples.push(crop);
                }
            }
            Some(PageProbe::FullBleed) => full_bleed_count += 1,
            _ => {}
        }
    }
    let trimmed_count = odd_samples.len() + even_samples.len();
    if full_bleed_count > trimmed_count {
        return (None, None);
    }
    let odd_raw = union_without_outliers(&odd_samples);
    let even_raw = union_without_outliers(&even_samples);

    match (odd_raw, even_raw) {
        (Some(odd), Some(even)) => {
            let shared_top = odd.top.min(even.top);
            let shared_bottom = odd.bottom.max(even.bottom);
            let symmetric = (odd.left - even.left).abs() < MIRROR_SHIFT_THRESHOLD
                && (odd.right - even.right).abs() < MIRROR_SHIFT_THRESHOLD;
            if symmetric {
                let merged = MarginCrop {
                    left: odd.left.min(even.left),
                    top: shared_top,
                    right: odd.right.max(even.right),
                    bottom: shared_bottom,
                }
                .enforce_min_size();
                let keep = merged.is_worth_cropping().then_some(merged);
                (keep, keep)
            } else {
                // Mirrored/alternating binding gutters: keep each parity centered
                // over its own text column while matching width and vertical span
                // so page turns and spreads never jump in scale or baseline.
                let target_w = odd.width().max(even.width());
                let odd_eq = MarginCrop {
                    top: shared_top,
                    bottom: shared_bottom,
                    ..odd
                }
                .expand_horizontal_to_width(target_w)
                .enforce_min_size();
                let even_eq = MarginCrop {
                    top: shared_top,
                    bottom: shared_bottom,
                    ..even
                }
                .expand_horizontal_to_width(target_w)
                .enforce_min_size();
                let odd_keep = odd_eq.is_worth_cropping().then_some(odd_eq);
                let even_keep = even_eq.is_worth_cropping().then_some(even_eq);
                (odd_keep, even_keep)
            }
        }
        (Some(odd), None) => {
            let keep = odd.enforce_min_size();
            let keep = keep.is_worth_cropping().then_some(keep);
            (keep, None)
        }
        (None, Some(even)) => {
            let keep = even.enforce_min_size();
            let keep = keep.is_worth_cropping().then_some(keep);
            (None, keep)
        }
        (None, None) => (None, None),
    }
}

fn union_without_outliers(samples: &[MarginCrop]) -> Option<MarginCrop> {
    if samples.is_empty() {
        return None;
    }
    if samples.len() < 4 {
        return samples.iter().copied().reduce(MarginCrop::union);
    }
    let mut widths: Vec<f64> = samples.iter().map(|c| c.width()).collect();
    let mut heights: Vec<f64> = samples.iter().map(|c| c.height()).collect();
    widths.sort_by(f64::total_cmp);
    heights.sort_by(f64::total_cmp);
    let med_w = widths[widths.len() / 2];
    let med_h = heights[heights.len() / 2];
    let normal = samples
        .iter()
        .copied()
        .filter(|crop| {
            crop.width() <= 0.94
                && crop.height() <= 0.94
                && crop.width() <= med_w + 0.20
                && crop.height() <= med_h + 0.20
        })
        .reduce(MarginCrop::union);
    normal.or_else(|| samples.iter().copied().reduce(MarginCrop::union))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letter(rotation: u16) -> PageBox {
        PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation,
            user_unit: 1.0,
        }
    }

    fn make_bgra(
        width: u32,
        height: u32,
        bg: [u8; 3],
        ink_rect: Option<[u32; 4]>,
        ink: [u8; 3],
    ) -> Vec<u8> {
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        for y in 0..height {
            for x in 0..width {
                let offset = (y as usize * width as usize + x as usize) * 4;
                let is_ink =
                    ink_rect.is_some_and(|[x0, y0, x1, y1]| x >= x0 && x < x1 && y >= y0 && y < y1);
                let [r, g, b] = if is_ink { ink } else { bg };
                pixels[offset] = b;
                pixels[offset + 1] = g;
                pixels[offset + 2] = r;
                pixels[offset + 3] = 255;
            }
        }
        pixels
    }

    #[test]
    fn detects_wide_white_margins_with_breathing_padding() {
        let page = letter(0);
        let bgra = make_bgra(
            200,
            260,
            [255, 255, 255],
            Some([40, 39, 160, 221]),
            [20, 20, 20],
        );
        let PageProbe::Trimmed(crop) = detect_page_margins(200, 260, &bgra, page) else {
            panic!("expected trimmed crop");
        };
        assert!(crop.left > 0.14 && crop.left < 0.20, "left={}", crop.left);
        assert!(
            crop.right > 0.80 && crop.right < 0.86,
            "right={}",
            crop.right
        );
        assert!(crop.top > 0.10 && crop.top < 0.15, "top={}", crop.top);
        assert!(
            crop.bottom > 0.85 && crop.bottom < 0.90,
            "bottom={}",
            crop.bottom
        );
    }

    #[test]
    fn keeps_dark_or_colored_full_bleed_covers_uncropped() {
        let page = letter(0);
        // Dark navy cover with bright title in the middle.
        let dark = make_bgra(
            200,
            260,
            [20, 40, 85],
            Some([50, 80, 150, 140]),
            [255, 255, 255],
        );
        assert_eq!(
            detect_page_margins(200, 260, &dark, page),
            PageProbe::FullBleed
        );

        // Saturated yellow slide background.
        let yellow = make_bgra(
            200,
            260,
            [255, 240, 140],
            Some([50, 80, 150, 140]),
            [20, 20, 20],
        );
        assert_eq!(
            detect_page_margins(200, 260, &yellow, page),
            PageProbe::FullBleed
        );
    }

    #[test]
    fn classifies_blank_and_already_tight_pages() {
        let page = letter(0);
        let blank = make_bgra(200, 260, [255, 255, 255], None, [0, 0, 0]);
        assert_eq!(
            detect_page_margins(200, 260, &blank, page),
            PageProbe::Blank
        );

        let tight = make_bgra(200, 260, [255, 255, 255], Some([2, 2, 198, 258]), [0, 0, 0]);
        assert_eq!(
            detect_page_margins(200, 260, &tight, page),
            PageProbe::FullBleed
        );
    }

    #[test]
    fn noisy_aged_paper_ignores_isolated_dust_specks_and_preserves_text() {
        let page = letter(0);
        let w = 200u32;
        let h = 260u32;
        let mut bgra = make_bgra(
            w,
            h,
            [244, 239, 224],
            Some([45, 45, 155, 215]),
            [35, 35, 35],
        );
        // Add gentle uniform scan grain across the paper (±4) so MAD > 0.
        for y in 0..h {
            for x in 0..w {
                let off = (y as usize * w as usize + x as usize) * 4;
                if bgra[off + 2] > 200 {
                    let delta: i16 = if (x + y) % 2 == 0 { 4 } else { -4 };
                    for c in 0..3 {
                        bgra[off + c] = (i16::from(bgra[off + c]) + delta).clamp(0, 255) as u8;
                    }
                }
            }
        }
        // Plant an isolated single-pixel dark dust speck near the outer margin.
        let dust = (10usize * w as usize + 8usize) * 4;
        bgra[dust] = 20;
        bgra[dust + 1] = 20;
        bgra[dust + 2] = 20;

        let PageProbe::Trimmed(crop) = detect_page_margins(w, h, &bgra, page) else {
            panic!("aged scan should still trim margins");
        };
        assert!(
            crop.left > 0.16,
            "isolated margin dust speck must not defeat crop: left={}",
            crop.left
        );
        assert!(crop.top > 0.12, "top={}", crop.top);
    }

    #[test]
    fn clean_digital_page_preserves_single_pixel_hairline_rule() {
        let page = letter(0);
        let w = 200u32;
        let h = 260u32;
        let mut bgra = make_bgra(
            w,
            h,
            [255, 255, 255],
            Some([50, 60, 150, 200]),
            [20, 20, 20],
        );
        // Single-pixel horizontal header rule at y = 26, x = 50..150.
        for x in 50..150 {
            let off = (26usize * w as usize + x as usize) * 4;
            bgra[off] = 160;
            bgra[off + 1] = 160;
            bgra[off + 2] = 160;
        }
        let PageProbe::Trimmed(crop) = detect_page_margins(w, h, &bgra, page) else {
            panic!("expected trimmed crop");
        };
        assert!(
            crop.top <= 26.0 / h as f64,
            "1px digital header rule must stay inside crop: top={}",
            crop.top
        );
    }

    #[test]
    fn crop_to_page_box_projects_identically_for_all_four_rotations() {
        let crop = MarginCrop {
            left: 0.20,
            top: 0.10,
            right: 0.85,
            bottom: 0.80,
        };
        for rotation in [0u16, 90, 180, 270] {
            let full = PageBox {
                view_box: [18.0, 24.0, 630.0, 816.0],
                rotation,
                user_unit: 1.5,
            };
            let cropped = crop.to_page_box(full);
            let (full_w, full_h) = full.turned_size(0);
            let (crop_w, crop_h) = cropped.turned_size(0);
            assert!(
                (crop_w - full_w * crop.width()).abs() < 1e-6,
                "rotation {rotation}: crop_w={crop_w} expected {}",
                full_w * crop.width()
            );
            assert!(
                (crop_h - full_h * crop.height()).abs() < 1e-6,
                "rotation {rotation}: crop_h={crop_h} expected {}",
                full_h * crop.height()
            );

            // Verify every cropped corner maps to the exact expected pixel in full space.
            let (m_full, fw, fh) = page_transform(full.view_box, full.user_unit, 1.0, rotation);
            let project = |x: f64, y: f64| {
                (
                    (m_full[0] * x + m_full[2] * y + m_full[4]) / fw,
                    (m_full[1] * x + m_full[3] * y + m_full[5]) / fh,
                )
            };
            let [cx0, cy0, cx1, cy1] = cropped.view_box;
            let pts = [
                project(cx0, cy0),
                project(cx1, cy0),
                project(cx0, cy1),
                project(cx1, cy1),
            ];
            let min_u = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
            let max_u = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
            let min_v = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
            let max_v = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
            assert!((min_u - crop.left).abs() < 1e-9, "rot {rotation}");
            assert!((max_u - crop.right).abs() < 1e-9, "rot {rotation}");
            assert!((min_v - crop.top).abs() < 1e-9, "rot {rotation}");
            assert!((max_v - crop.bottom).abs() < 1e-9, "rot {rotation}");
        }
    }

    #[test]
    fn same_kind_pages_share_one_crop_and_sparse_pages_do_not_jump() {
        let pages = vec![letter(0); 6];
        let mut margins = Margins::new(&pages);
        let body = MarginCrop {
            left: 0.15,
            top: 0.12,
            right: 0.85,
            bottom: 0.88,
        };
        let sparse = MarginCrop {
            left: 0.30,
            top: 0.25,
            right: 0.70,
            bottom: 0.45,
        };
        for p in 1..=6u32 {
            let probe = match p {
                1 => PageProbe::FullBleed, // cover
                4 => PageProbe::Trimmed(sparse),
                6 => PageProbe::Blank,
                _ => PageProbe::Trimmed(body),
            };
            margins.record_probe(p, probe);
        }
        assert!(margins.is_kind_settled(2));
        // Cover stays full-bleed (uncropped).
        assert_eq!(margins.effective_crop(1, &[]), None);
        // Measured text shares the group crop. Blank probes cannot establish safe margins.
        assert_eq!(margins.effective_crop(2, &[]), Some(body));
        assert_eq!(margins.effective_crop(3, &[]), Some(body));
        assert_eq!(margins.effective_crop(4, &[]), Some(body));
        assert_eq!(margins.effective_crop(5, &[]), Some(body));
        assert_eq!(margins.effective_crop(6, &[]), None);
    }

    #[test]
    fn mirrored_odd_even_gutters_get_equal_width_and_height_without_jumping() {
        let pages = vec![letter(0); 6];
        let mut margins = Margins::new(&pages);
        let odd_body = MarginCrop {
            left: 0.22,
            top: 0.10,
            right: 0.90,
            bottom: 0.88,
        };
        let even_body = MarginCrop {
            left: 0.10,
            top: 0.12,
            right: 0.76,
            bottom: 0.90,
        };
        for p in 1..=6u32 {
            let crop = if p % 2 == 1 { odd_body } else { even_body };
            margins.record_probe(p, PageProbe::Trimmed(crop));
        }
        let odd = margins.effective_crop(1, &[]).unwrap();
        let even = margins.effective_crop(2, &[]).unwrap();
        assert!(
            (odd.width() - even.width()).abs() < 1e-9,
            "odd width {} != even width {}",
            odd.width(),
            even.width()
        );
        assert!((odd.top - even.top).abs() < 1e-9);
        assert!((odd.bottom - even.bottom).abs() < 1e-9);
        // Each parity still trims its own wide binding gutter.
        assert!(odd.left > 0.20, "odd binding gutter trimmed: {:?}", odd);
        assert!(even.right < 0.80, "even binding gutter trimmed: {:?}", even);
        // All odd pages share the exact same crop, and all even pages share the exact same crop.
        assert_eq!(margins.effective_crop(3, &[]), Some(odd));
        assert_eq!(margins.effective_crop(4, &[]), Some(even));
    }

    #[test]
    fn mixed_portrait_and_landscape_pages_form_distinct_kinds() {
        let portrait = letter(0);
        let landscape = PageBox {
            view_box: [0.0, 0.0, 792.0, 612.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let pages = vec![portrait, portrait, landscape, landscape];
        let mut margins = Margins::new(&pages);
        let p_crop = MarginCrop {
            left: 0.20,
            top: 0.15,
            right: 0.80,
            bottom: 0.85,
        };
        let l_crop = MarginCrop {
            left: 0.10,
            top: 0.25,
            right: 0.90,
            bottom: 0.75,
        };
        // Settling portrait pages applies immediately to portrait without waiting for landscape.
        assert!(!margins.record_probe(1, PageProbe::Trimmed(p_crop)));
        assert!(margins.record_probe(2, PageProbe::Trimmed(p_crop)));
        assert!(margins.is_kind_settled(1));
        assert!(!margins.is_kind_settled(3));
        assert_eq!(margins.effective_crop(1, &[]), Some(p_crop));
        assert_eq!(margins.effective_crop(3, &[]), None);

        assert!(!margins.record_probe(3, PageProbe::Trimmed(l_crop)));
        assert!(margins.record_probe(4, PageProbe::Trimmed(l_crop)));
        assert_eq!(margins.effective_crop(1, &[]), Some(p_crop));
        assert_eq!(margins.effective_crop(3, &[]), Some(l_crop));
    }

    #[test]
    fn live_annotation_in_margin_expands_only_that_page() {
        let pages = vec![letter(0); 2];
        let mut margins = Margins::new(&pages);
        let body = MarginCrop {
            left: 0.20,
            top: 0.20,
            right: 0.80,
            bottom: 0.80,
        };
        margins.record_probe(1, PageProbe::Trimmed(body));
        margins.record_probe(2, PageProbe::Trimmed(body));
        let note_in_left_margin = MarginCrop {
            left: 0.05,
            top: 0.40,
            right: 0.09,
            bottom: 0.44,
        };
        let p1 = margins.effective_crop(1, &[note_in_left_margin]).unwrap();
        let p2 = margins.effective_crop(2, &[]).unwrap();
        assert!(
            p1.left <= 0.05,
            "margin annotation must remain visible: {p1:?}"
        );
        assert_eq!(p2, body, "other pages keep the book crop");
    }

    #[test]
    fn mostly_full_bleed_kind_stays_uncropped() {
        let pages = vec![letter(0); 6];
        let mut margins = Margins::new(&pages);
        let single_trimmed = MarginCrop {
            left: 0.20,
            top: 0.20,
            right: 0.80,
            bottom: 0.80,
        };
        for p in 1..=6u32 {
            let probe = if p == 2 {
                PageProbe::Trimmed(single_trimmed)
            } else {
                PageProbe::FullBleed
            };
            margins.record_probe(p, probe);
        }
        assert!(margins.is_kind_settled(1));
        for p in 1..=6 {
            assert_eq!(margins.effective_crop(p, &[]), None);
        }
    }

    #[test]
    fn anchor_remapping_preserves_document_point_across_toggle_and_rotations() {
        let crop = MarginCrop {
            left: 0.20,
            top: 0.15,
            right: 0.80,
            bottom: 0.85,
        };
        for page_rot in [0u16, 90, 180, 270] {
            let full = letter(page_rot);
            let cropped = crop.to_page_box(full);
            for view_rot in [0u16, 90, 180, 270] {
                let (cx, cy) = remap_anchor_fractions(full, cropped, view_rot, 0.34, 0.61);
                assert!((cx - 0.34).abs() > 0.01);
                let (back_x, back_y) = remap_anchor_fractions(cropped, full, view_rot, cx, cy);
                assert!(
                    (back_x - 0.34).abs() < 1e-9 && (back_y - 0.61).abs() < 1e-9,
                    "roundtrip failed for page_rot={page_rot} view_rot={view_rot}: ({back_x}, {back_y})"
                );
            }
        }
    }

    #[test]
    fn only_complete_measured_pages_can_use_the_group_crop() {
        let mut pages = vec![letter(0); 2000];
        pages.push(letter(90));
        let mut m = Margins::new(&pages);
        let body = MarginCrop {
            left: 0.2,
            top: 0.1,
            right: 0.8,
            bottom: 0.9,
        };
        assert_eq!(m.next_probe(1), Some(1));
        for page in m.kinds[0].sample_targets.clone() {
            m.record_probe(page, PageProbe::Trimmed(body));
        }
        assert_eq!(m.effective_crop(1, &[]), None);
        m.record_probe(1, PageProbe::Failed);
        assert_eq!(m.effective_crop(1, &[]), None);
        assert_eq!(m.next_probe(1), None);
        m.observe_visible(&[2, 3]);
        assert_eq!(m.next_probe(3), Some(3));
        let stamp = MarginCrop { left: 0.01, ..body };
        assert!(m.record_probe(3, PageProbe::Trimmed(stamp)));
        assert_eq!(m.effective_crop(3, &[]), Some(stamp));
        assert_eq!(m.effective_crop(2, &[]), None);
        assert!(m.record_probe(2, PageProbe::Trimmed(body)));
        assert_eq!(m.effective_crop(2, &[]), Some(body));
        assert_eq!(m.next_probe(2), None);
    }

    #[test]
    fn faint_footer_outside_dark_body_is_retained() {
        let mut pixels = make_bgra(300, 400, [255; 3], Some([60, 80, 240, 320]), [0; 3]);
        for x in 135..165 {
            let start = (380 * 300 + x) * 4;
            pixels[start..start + 3].fill(243);
        }
        let PageProbe::Trimmed(crop) = detect_page_margins(300, 400, &pixels, letter(0)) else {
            panic!("white side margins should still trim")
        };
        assert!(crop.bottom > 0.95);
    }
}
