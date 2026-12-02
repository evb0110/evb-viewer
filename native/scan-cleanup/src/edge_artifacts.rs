//! Acquisition artifacts along the raster edges: scanner beds and their
//! fringes, border rails, and the rails a book's fore-edge or binding shadow
//! leaves down a leaf's sides. Content crops, picture qualification and text
//! tone all exclude these; none of them is page content.

use crate::engine::render::PageHalf;
use scan_primitives::{
    morphology::{dilate, open, reconstruct_binary},
    threshold::{otsu_threshold, threshold_global, threshold_local, LocalThreshold},
    BinaryImage, Component, ComponentMap, GrayImage, Rect,
};
use std::ops::Range;

/// Rasterizing a page whose size is not a whole number of pixels leaves a
/// pixel of paper along its edges, so an object that close still touches one.
const RASTER_EDGE_SLIVER_PX: usize = 2;

pub(crate) fn touches_raster_edge(component: &Component, width: usize, height: usize) -> bool {
    component.left <= RASTER_EDGE_SLIVER_PX
        || component.top <= RASTER_EDGE_SLIVER_PX
        || component.right + 1 + RASTER_EDGE_SLIVER_PX >= width
        || component.bottom + 1 + RASTER_EDGE_SLIVER_PX >= height
}

/// A thin band running down the left or right page edge: a scanner rail, the
/// dark strip of a book's fore-edge, or the end of a binding shadow. It hugs
/// the edge, often a few pixels inside it where the page's own lighter edge
/// lies beyond, and is many times taller than it is thick. Authored marks near
/// a side edge do not have that shape: a glyph or a rule cut by the edge meets
/// it end-on, and a frame rule sits inside the margin, not in the outer
/// twentieth of the sheet. A band touching the edge counts from a fortieth of
/// the page's height; one inset from it must run at least an eighth of it.
/// Head and tail bars are left to the trim loop, which owns those sides.
///
/// A deskewed page tilts the band, which widens its bounding box. A box wider
/// than the band may be is still a band when every row of it is thin and the
/// row centres drift without jumping, as a straight tilted strip does; line
/// beginnings merged into one shape jump from line to line.
fn is_side_edge_rail(components: &ComponentMap, component: &Component, page: Rect) -> bool {
    let length = component.bottom - component.top + 1;
    let box_thickness = component.right - component.left + 1;
    let band = (page.width / 20.0).ceil();
    let touching = component.left as f64 <= page.x + RASTER_EDGE_SLIVER_PX as f64
        || (component.right + 1 + RASTER_EDGE_SLIVER_PX) as f64 >= page.right();
    let inside_band =
        (component.right as f64) < page.x + band || component.left as f64 + band >= page.right();
    let long_enough = (length * if touching { 40 } else { 8 }) as f64 >= page.height;
    if !inside_band || !long_enough {
        return false;
    }
    if (box_thickness * 40) as f64 <= page.width {
        return length >= box_thickness.saturating_mul(8);
    }
    let mut widths = Vec::with_capacity(length);
    let mut previous_centre: Option<usize> = None;
    for y in component.top..=component.bottom {
        let mut first = None;
        let mut last = 0;
        for x in component.left..=component.right {
            if components.label_at(x, y) == component.label {
                first.get_or_insert(x);
                last = x;
            }
        }
        let Some(first) = first else {
            continue;
        };
        widths.push(last + 1 - first);
        let centre = (first + last) / 2;
        if previous_centre.is_some_and(|previous| previous.abs_diff(centre) > 2) {
            return false;
        }
        previous_centre = Some(centre);
    }
    widths.sort_unstable();
    let row_thickness = widths
        .get(widths.len() * 9 / 10)
        .copied()
        .unwrap_or(box_thickness);
    (row_thickness * 40) as f64 <= page.width && length >= row_thickness.saturating_mul(8)
}

/// Side rails and their inner columns. Detached dashes use the same outer
/// twentieth as bands, but must form a spatially connected, isolated run.
/// Separate compact edge marks cannot borrow another strand's length.
pub(crate) fn side_edge_rails(
    binary: &BinaryImage,
    page: Option<Rect>,
) -> (BinaryImage, [Option<usize>; 2]) {
    let (width, height) = (binary.width(), binary.height());
    let page = page.unwrap_or_else(|| Rect::new(0.0, 0.0, width as f64, height as f64));
    let components = ComponentMap::from_binary(binary);
    let mut rail = vec![false; components.components().len() + 1];
    for component in components.components() {
        rail[component.label as usize] = is_side_edge_rail(&components, component, page);
    }
    let clearance = (width / 50).max(4);
    let owner_area = (width / 50).max(4);
    let reach = [0, 1].map(|index| {
        let band = [page.x, width as f64 - page.right()][index] + (page.width / 20.0).ceil();
        let depth = |component: &Component| [component.right, width - 1 - component.left][index];
        let column = |cross: usize| [cross, width - 1 - cross][index];
        let piece = |component: &Component| {
            !rail[component.label as usize]
                && (depth(component) as f64) < band
                && component.bottom + 1 - component.top
                    >= (component.right + 1 - component.left) * 2
        };
        let isolated = components
            .components()
            .iter()
            .filter(|component| piece(component))
            .filter(|component| {
                let rows = component.top.saturating_sub(clearance)
                    ..=(component.bottom + clearance).min(height - 1);
                let columns = depth(component) + 1..=(depth(component) + clearance).min(width - 1);
                !rows.clone().any(|y| {
                    columns.clone().any(|cross| {
                        let x = column(cross);
                        let label = components.label_at(x, y) as usize;
                        label != 0
                            && !piece(&components.components()[label - 1])
                            && !rail[label]
                            && components.components()[label - 1].area >= owner_area
                    })
                })
            });
        let mut pending = components
            .components()
            .iter()
            .filter(|component| rail[component.label as usize] && (depth(component) as f64) < band)
            .chain(isolated)
            .collect::<Vec<_>>();
        let mut covered = vec![false; height];
        while let Some(seed) = pending.pop() {
            let mut run = vec![seed];
            let mut next = 0;
            while let Some(&member) = run.get(next) {
                run.extend(pending.extract_if(.., |candidate| {
                    candidate.left <= member.right + RASTER_EDGE_SLIVER_PX
                        && member.left <= candidate.right + RASTER_EDGE_SLIVER_PX
                        && candidate.top <= member.bottom + clearance
                        && member.top <= candidate.bottom + clearance
                }));
                next += 1;
            }
            covered.fill(false);
            for component in &run {
                covered[component.top..=component.bottom].fill(true);
            }
            if run.len() > 1 && covered.iter().filter(|&&covered| covered).count() * 40 >= height {
                for component in run {
                    rail[component.label as usize] = true;
                }
            }
        }
        components
            .components()
            .iter()
            .filter(|component| rail[component.label as usize] && (depth(component) as f64) < band)
            .map(depth)
            .max()
            .map(column)
    });
    (
        components.retain(|component| rail[component.label as usize]),
        reach,
    )
}

/// A scanner bed, border rail or edge shadow is one large component attached
/// to the raster edge. It is never page content or line art.
pub(crate) fn is_scanner_border_shadow(component: &Component, width: usize, height: usize) -> bool {
    touches_raster_edge(component, width, height) && component.area > width.max(height) / 3
}

/// Which of `binary`'s components are solid scanner beds, by label. A bed is a
/// border shadow most of whose pixels sit where both their row and their
/// column cross at least a line of text's height of it. An authored frame on
/// the page edge is thin line art however far it runs, and is no bed. A scan
/// placed on a larger page keeps a paper margin outside its bed, so a bed that
/// runs half the raster may start anywhere in the 1/40 edge zone.
pub(crate) fn scanner_bed_labels(
    components: &ComponentMap,
    binary: &BinaryImage,
    nominal_height: f64,
) -> Vec<bool> {
    let (width, height) = (binary.width(), binary.height());
    let solid_radius = ((nominal_height - 1.0) / 2.0).ceil().max(1.0) as usize;
    let solid = open(binary, solid_radius, 0).and(&open(binary, 0, solid_radius));
    let solid_pixels = components.mask_counts_by_component(&solid);
    let (zone_x, zone_y) = (width.div_ceil(40), height.div_ceil(40));
    let mut beds = vec![false; components.components().len() + 1];
    for component in components.components() {
        let behind_a_margin = ((component.top < zone_y || component.bottom + zone_y >= height)
            && (component.right - component.left + 1) * 2 >= width)
            || ((component.left < zone_x || component.right + zone_x >= width)
                && (component.bottom - component.top + 1) * 2 >= height);
        beds[component.label as usize] = solid_pixels[component.label as usize] * 2
            >= component.area
            && (behind_a_margin || is_scanner_border_shadow(component, width, height));
    }
    beds
}

/// The solid scanner beds of the raw scan. Normalization can hollow a bed to a
/// rim, which reads as line art, so every plane asks this one mask.
pub(crate) fn scanner_bed_mask(raw: &GrayImage, nominal_height: f64) -> BinaryImage {
    let binary = threshold_global(raw, otsu_threshold(raw));
    let components = ComponentMap::from_binary(&binary);
    let beds = scanner_bed_labels(&components, &binary, nominal_height);
    components.retain(|component| beds[component.label as usize])
}

/// Reconstructs the long, edge-attached objects used by content detection as
/// scanner-border evidence. The opening seeds require sustained horizontal or
/// vertical structure before reconstruction, so ordinary edge-touching content
/// is not enough to qualify.
pub(crate) fn border_artifact_mask(working: &GrayImage) -> BinaryImage {
    let binary = threshold_local(
        working,
        25,
        LocalThreshold::Wolf {
            k: 0.5,
            deviation_floor: 3.0,
            minimum_percentile: 0.01,
            hard_ink: 48,
            hard_paper: 248,
        },
    );
    border_artifact_mask_from_binary(working, &binary)
}

pub(crate) fn border_artifact_mask_from_binary(
    working: &GrayImage,
    binary: &BinaryImage,
) -> BinaryImage {
    let horizontal_seed = open(binary, 40, 2);
    let vertical_seed = open(binary, 2, 40);
    let border_candidates = reconstruct_binary(&horizontal_seed, binary)
        .or(&reconstruct_binary(&vertical_seed, binary));
    let retained = ComponentMap::from_binary(&border_candidates).retain(|component| {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        touches_raster_edge(component, working.width(), working.height())
            && (width * 2 >= working.width() || height * 2 >= working.height())
    });
    // A scanner border is usually a thin band hugging the page edge. Threshold
    // bloom on a normalized raster can bridge such a band to the nearest
    // authored structure (observed: a top bar swallowing the running head and
    // its rule through geodesic reconstruction), so the artifact mask is
    // clipped to the same 1/40 edge zone the mode selector uses for border
    // shapes. A solid scanner bed is the exception: rows or columns it covers
    // edge to edge are no authored structure, so the mask follows the bed and
    // its stippled fringe instead of leaving the bed's inner part as content.
    let (width, height) = (working.width(), working.height());
    let row_coverage = |y: usize, span: Range<usize>| {
        let length = span.len().max(1);
        span.filter(|&x| retained.get(x, y)).count() as f64 / length as f64
    };
    let column_coverage = |x: usize, span: Range<usize>| {
        let length = span.len().max(1);
        span.filter(|&y| retained.get(x, y)).count() as f64 / length as f64
    };
    let from_end = |extent: usize, band: Range<usize>| extent - band.end..extent - band.start;
    let top = scanner_bed_depth(
        height,
        width,
        row_coverage,
        column_coverage,
        |depth, band| column_coverage(width - 1 - depth, band),
    );
    let bottom = scanner_bed_depth(
        height,
        width,
        |depth, span| row_coverage(height - 1 - depth, span),
        |depth, band| column_coverage(depth, from_end(height, band)),
        |depth, band| column_coverage(width - 1 - depth, from_end(height, band)),
    );
    let left = scanner_bed_depth(
        width,
        height,
        column_coverage,
        row_coverage,
        |depth, band| row_coverage(height - 1 - depth, band),
    );
    let right = scanner_bed_depth(
        width,
        height,
        |depth, span| column_coverage(width - 1 - depth, span),
        |depth, band| row_coverage(depth, from_end(width, band)),
        |depth, band| row_coverage(height - 1 - depth, from_end(width, band)),
    );
    BinaryImage::from_fn_parallel(width, height, |x, y| {
        retained.get(x, y) && (x < left || x + right >= width || y < top || y + bottom >= height)
    })
}

/// The end of a solid scanner bed along one edge: lines at least 90% covered
/// by the border component, starting inside the 1/40 edge zone and never
/// deeper than a fifth of the page. Zero when the edge has no bed.
fn solid_bed_depth(extent: usize, coverage_at_depth: impl Fn(usize) -> f64) -> usize {
    let zone = extent.div_ceil(40).max(1);
    let limit = extent / 5;
    let Some(start) = (0..zone.min(limit)).find(|&depth| coverage_at_depth(depth) >= 0.9) else {
        return 0;
    };
    (start..limit)
        .find(|&depth| coverage_at_depth(depth) < 0.9)
        .unwrap_or(limit)
}

/// How far from one edge the border mask may reach: the 1/40 edge zone, or a
/// solid scanner bed and the stippled fringe after it, whichever is deeper.
/// A fringe is never deeper than the bed it frays from, and it is measured
/// between the beds the neighbouring edges (`near`, `far`) carry beside it.
fn scanner_bed_depth(
    extent: usize,
    cross_extent: usize,
    along: impl Fn(usize, Range<usize>) -> f64,
    near: impl Fn(usize, Range<usize>) -> f64,
    far: impl Fn(usize, Range<usize>) -> f64,
) -> usize {
    let zone = extent.div_ceil(40).max(1);
    let solid_end = solid_bed_depth(extent, |depth| along(depth, 0..cross_extent));
    if solid_end == 0 {
        return zone;
    }
    let limit = (extent / 5).min(solid_end * 2);
    let band = solid_end..limit.max(solid_end);
    let near_bed = solid_bed_depth(cross_extent, |depth| near(depth, band.clone()));
    let far_bed = solid_bed_depth(cross_extent, |depth| far(depth, band.clone()));
    let span = near_bed..cross_extent.saturating_sub(far_bed).max(near_bed);
    let fringe_end = (solid_end..limit)
        .find(|&depth| along(depth, span.clone()) < 0.2)
        .unwrap_or(limit);
    zone.max(fringe_end)
}

/// Shared acquisition-edge scanner-bar verdict for a single page or spread leaf.
///
/// Computed once from the raw (pre-normalization, pre-deskew) source leaf using
/// independent physical-sheet boundary evidence, after honoring manual
/// protection authority. Every downstream consumer (crop classification,
/// picture/faint unions, full-resolution crop support, B&W finalization, and
/// Mixed background suppression) reads from this single verdict.
#[derive(Clone, Debug)]
pub(crate) struct AcquisitionEdgeVerdict {
    pub mask: BinaryImage,
}

impl AcquisitionEdgeVerdict {
    pub(crate) fn empty(width: usize, height: usize) -> Self {
        Self {
            mask: BinaryImage::new(width, height),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.mask.count_black() == 0
    }
}

/// Physical outer acquisition sides `[left, top, right, bottom]` for a leaf.
/// Spread halves exclude their fold side, which belongs to `fold_edge_filtering`.
pub(crate) fn allowed_acquisition_sides(half: PageHalf) -> [bool; 4] {
    match half {
        PageHalf::Full => [true, true, true, true],
        PageHalf::Left => [true, true, false, true],
        PageHalf::Right => [false, true, true, true],
    }
}

#[derive(Clone, Copy)]
struct AcceptedBarEndpoint {
    u: usize,
    d0: usize,
    d1: usize,
}

#[derive(Clone, Copy)]
struct AcceptedSideBar {
    side: usize,
    near: AcceptedBarEndpoint,
    far: AcceptedBarEndpoint,
}

fn percentile_u8(samples: &mut [u8], numerator: usize, denominator: usize) -> u8 {
    if samples.is_empty() {
        return 255;
    }
    let idx = (samples.len().saturating_sub(1) * numerator) / denominator.max(1);
    let (_, nth, _) = samples.select_nth_unstable(idx);
    *nth
}

fn percentile_usize(samples: &mut [usize], numerator: usize, denominator: usize) -> usize {
    if samples.is_empty() {
        return 0;
    }
    let idx = (samples.len().saturating_sub(1) * numerator) / denominator.max(1);
    let (_, nth, _) = samples.select_nth_unstable(idx);
    *nth
}

fn sample_strip_pixel(raw: &GrayImage, side: usize, u: usize, d: usize) -> u8 {
    let (w, h) = (raw.width(), raw.height());
    match side {
        0 => raw.get(d, u),
        1 => raw.get(u, d),
        2 => raw.get(w - 1 - d, u),
        _ => raw.get(u, h - 1 - d),
    }
}

fn set_strip_pixel(mask: &mut BinaryImage, side: usize, u: usize, d: usize) {
    let (w, h) = (mask.width(), mask.height());
    match side {
        0 => mask.set(d, u, true),
        1 => mask.set(u, d, true),
        2 => mask.set(w - 1 - d, u, true),
        _ => mask.set(u, h - 1 - d, true),
    }
}

/// Detects acquisition-edge scanner/backing bars along `allowed_sides`
/// (`[left, top, right, bottom]`) of a raw pre-normalization leaf.
///
/// Requires independent physical-sheet boundary evidence (continuous-tone scan
/// with either a flat bright outer surround + corner/sheet-boundary step, or a
/// flush continuous-tone backing bed with shaded penumbra), and vetoes inward-
/// turning authored frames/tabs as well as any pixel protected by
/// `manual_protected`.
pub(crate) fn detect_acquisition_edge_bars(
    raw: &GrayImage,
    dpi: f64,
    allowed_sides: [bool; 4],
    manual_protected: Option<&BinaryImage>,
) -> AcquisitionEdgeVerdict {
    let (w, h) = (raw.width(), raw.height());
    if w < 32 || h < 32 || !allowed_sides.iter().any(|&allowed| allowed) {
        return AcquisitionEdgeVerdict::empty(w, h);
    }

    // Measure continuous-tone midtone density and interior paper reference.
    // Bilevel / near-binary edge-frame scans (such as 06-arabic-edge-frame)
    // lack continuous-tone paper shading and are excluded from this path.
    let mut midtones = 0usize;
    let mut interior_hist = [0usize; 256];
    let mut interior_count = 0usize;
    let (pad_x, pad_y) = (w / 20, h / 20);
    for y in 0..h {
        let in_y = y >= pad_y && y < h - pad_y;
        for x in 0..w {
            let v = raw.get(x, y);
            if (21..=234).contains(&v) {
                midtones += 1;
            }
            if in_y && x >= pad_x && x < w - pad_x {
                interior_hist[usize::from(v)] += 1;
                interior_count += 1;
            }
        }
    }
    let mid_frac = midtones as f64 / w.saturating_mul(h).max(1) as f64;
    if mid_frac < 0.035 {
        return AcquisitionEdgeVerdict::empty(w, h);
    }
    let paper = {
        let target = interior_count.saturating_mul(85) / 100;
        let mut acc = 0usize;
        let mut ref_val = 250u8;
        for (value, &count) in interior_hist.iter().enumerate() {
            acc += count;
            if acc >= target {
                ref_val = value as u8;
                break;
            }
        }
        ref_val
    };

    let core_cut = (i32::from(paper) - 65).clamp(90, 185) as u8;
    let support_cut = (i32::from(paper) - 26).clamp(120, 222) as u8;
    let surround_floor = (i32::from(paper) - 30).clamp(210, 240) as u8;

    let px_per_mm = dpi.max(72.0) / 25.4;
    let min_thick_px = (0.35 * px_per_mm).round().max(2.0) as usize;
    let min_strong_thick_px = (0.45 * px_per_mm).round().max(3.0) as usize;
    let min_clear_gap = (0.8 * px_per_mm).round().max(3.0) as usize;
    let corner_tol = (3.0 * px_per_mm).round().max(6.0) as usize;
    let inward_turn_depth = (2.5 * px_per_mm).round().max(8.0) as usize;

    // Measure flat bright raster-surround depth on all four sides (even fold
    // sides, because orthogonal surround depth locates physical sheet corners).
    let mut sur_depth = [0usize; 4];
    for (side, depth_slot) in sur_depth.iter_mut().enumerate() {
        let is_horiz = side == 1 || side == 3;
        let extent = if is_horiz { h } else { w };
        let span = if is_horiz { w } else { h };
        let limit = (extent / 15).max(2);
        let mut d = 0usize;
        while d < limit {
            let bright = (0..span)
                .filter(|&u| sample_strip_pixel(raw, side, u, d) >= 242)
                .count();
            if bright.saturating_mul(1000) >= span.saturating_mul(980) {
                d += 1;
            } else {
                break;
            }
        }
        *depth_slot = d;
    }

    let mut mask = BinaryImage::new(w, h);
    let mut accepted_bars: Vec<AcceptedSideBar> = Vec::new();

    for (side, &allowed) in allowed_sides.iter().enumerate() {
        if !allowed {
            continue;
        }
        let is_horiz = side == 1 || side == 3;
        let extent = if is_horiz { h } else { w };
        let span = if is_horiz { w } else { h };
        let inset_max = (extent / if is_horiz { 25 } else { 18 }).max(4);
        let depth_max = (extent / if is_horiz { 18 } else { 12 }).max(8);
        let max_bar_thick = (5.0 * px_per_mm).round().max(6.0) as usize;
        let min_span = (span / if is_horiz { 5 } else { 6 }).max(24);
        let probe_d = extent.min(depth_max + min_clear_gap + 28);

        let mut d0_arr = vec![None::<usize>; span];
        let mut d1_arr = vec![0usize; span];
        let mut min_val = vec![255u8; span];

        for u in 0..span {
            let search_end = inset_max.min(probe_d);
            let Some(core_idx) =
                (0..search_end).find(|&d| sample_strip_pixel(raw, side, u, d) <= core_cut)
            else {
                continue;
            };
            let mut a = core_idx;
            while a > 0 && sample_strip_pixel(raw, side, u, a - 1) <= support_cut {
                a -= 1;
            }
            let check_end = a.saturating_sub(2);
            if (0..check_end).any(|d| sample_strip_pixel(raw, side, u, d) < surround_floor) {
                continue;
            }
            let mut b = core_idx;
            let expand_limit = depth_max.min(probe_d);
            while b + 1 < expand_limit && sample_strip_pixel(raw, side, u, b + 1) <= support_cut {
                b += 1;
            }
            let thick = b - a + 1;
            if thick > max_bar_thick {
                continue;
            }
            let gap_end = (b + 1 + min_clear_gap).min(probe_d);
            if (b + 1..gap_end).any(|d| sample_strip_pixel(raw, side, u, d) <= core_cut) {
                continue;
            }
            let mut darkest = 255u8;
            for d in a..=b {
                darkest = darkest.min(sample_strip_pixel(raw, side, u, d));
            }
            d0_arr[u] = Some(a);
            d1_arr[u] = b;
            min_val[u] = darkest;
        }

        let max_gap_u = (2.0 * px_per_mm).round().max(4.0) as usize;
        let mut u = 0usize;
        while u < span {
            let Some(first_d0) = d0_arr[u] else {
                u += 1;
                continue;
            };
            let mut run_u = vec![u];
            let mut last_u = u;
            let mut last_d0 = first_d0;
            let mut v = u + 1;
            while v < span && v - last_u <= max_gap_u {
                if let Some(next_d0) = d0_arr[v] {
                    if next_d0.abs_diff(last_d0) <= (v - last_u + 2).max(3) {
                        run_u.push(v);
                        last_u = v;
                        last_d0 = next_d0;
                    }
                }
                v += 1;
            }
            u = last_u + 1;

            let u_start = run_u[0];
            let u_end = *run_u.last().expect("run is non-empty");
            let u_span = u_end - u_start + 1;
            if u_span < min_span || run_u.len().saturating_mul(100) < u_span.saturating_mul(72) {
                continue;
            }

            let mut d0s: Vec<usize> = run_u.iter().filter_map(|&uu| d0_arr[uu]).collect();
            let mut thicks: Vec<usize> = run_u
                .iter()
                .filter_map(|&uu| d0_arr[uu].map(|a| d1_arr[uu] - a + 1))
                .collect();
            let mut mins: Vec<u8> = run_u.iter().map(|&uu| min_val[uu]).collect();
            let med_d0 = percentile_usize(&mut d0s, 50, 100);
            let p90_thick = percentile_usize(&mut thicks, 90, 100);
            let p10_min = percentile_u8(&mut mins, 10, 100);

            let max_bar_p10_min = core_cut
                .saturating_sub(10)
                .min(paper.saturating_sub(115))
                .min(136);
            if p90_thick < min_thick_px || p10_min > max_bar_p10_min {
                continue;
            }

            let orth_near_sur = sur_depth[if is_horiz { 0 } else { 1 }];
            let orth_far_sur = sur_depth[if is_horiz { 2 } else { 3 }];
            let near_corner = u_start <= orth_near_sur + corner_tol;
            let far_corner = u_end + 1 + orth_far_sur + corner_tol >= span;
            let anchors_corner = near_corner || far_corner;
            let on_near_sheet_corner = u_start <= orth_near_sur + 2;
            let on_far_sheet_corner = u_end + 1 + orth_far_sur + 2 >= span;

            // Authored-box / marginal-tab veto: if an endpoint turns inward
            // into the page as a crisp perpendicular stroke that does NOT
            // continue outward to the orthogonal physical sheet boundary (as
            // an L-corner scanner bar does), reject it.
            let turns_inward = |endpoint_u: usize, d1_val: usize, is_near: bool| -> bool {
                let u_lo = endpoint_u.saturating_sub(4);
                let u_hi = (endpoint_u + 5).min(span);
                let d_lo = (d1_val + 1).min(probe_d);
                let d_hi = (d1_val + 1 + inward_turn_depth).min(probe_d);
                if d_hi <= d_lo + 4 {
                    return false;
                }
                let hit_cols = (d_lo..d_hi)
                    .filter(|&d| {
                        (u_lo..u_hi).any(|uu| sample_strip_pixel(raw, side, uu, d) <= core_cut)
                    })
                    .count();
                if hit_cols.saturating_mul(10) < (d_hi - d_lo).saturating_mul(7) {
                    return false;
                }
                // Distinguish an L-corner scanner bar (whose perpendicular arm
                // extends to the orthogonal sheet surround) from an inset
                // authored border leg (backed by paper on its outer side).
                let d_mid = (d_lo + d_hi) / 2;
                let reaches_orth_edge = if is_near {
                    let mut u_cur = (u_lo..u_hi)
                        .find(|&uu| sample_strip_pixel(raw, side, uu, d_mid) <= core_cut)
                        .unwrap_or(endpoint_u);
                    while u_cur > orth_near_sur
                        && sample_strip_pixel(raw, side, u_cur - 1, d_mid) <= core_cut
                    {
                        u_cur -= 1;
                    }
                    u_cur <= orth_near_sur + 2
                } else {
                    let far_limit = span.saturating_sub(1 + orth_far_sur);
                    let mut u_cur = (u_lo..u_hi)
                        .rev()
                        .find(|&uu| sample_strip_pixel(raw, side, uu, d_mid) <= core_cut)
                        .unwrap_or(endpoint_u);
                    while u_cur < far_limit
                        && sample_strip_pixel(raw, side, u_cur + 1, d_mid) <= core_cut
                    {
                        u_cur += 1;
                    }
                    u_cur + 2 >= far_limit
                };
                !reaches_orth_edge
            };
            if (!on_near_sheet_corner && turns_inward(u_start, d1_arr[u_start], true))
                || (!on_far_sheet_corner && turns_inward(u_end, d1_arr[u_end], false))
            {
                continue;
            }

            let stride = (run_u.len() / 60).max(1);
            let mut out_vals = Vec::new();
            let mut adj_out_vals = Vec::new();
            let mut in_vals = Vec::new();
            let mut penumbra_vals = Vec::new();
            let mut deep_penumbra_vals = Vec::new();
            for &uu in run_u.iter().step_by(stride) {
                let a = d0_arr[uu].unwrap_or(0);
                let b = d1_arr[uu];
                if a >= 3 {
                    for d in 0..a - 2 {
                        out_vals.push(sample_strip_pixel(raw, side, uu, d));
                    }
                    adj_out_vals.push(sample_strip_pixel(raw, side, uu, a - 3));
                }
                if a >= 2 {
                    adj_out_vals.push(sample_strip_pixel(raw, side, uu, a - 2));
                }
                let in_s = (b + min_clear_gap + 2).min(probe_d);
                let in_e = (in_s + 20).min(probe_d);
                for d in in_s..in_e {
                    in_vals.push(sample_strip_pixel(raw, side, uu, d));
                }
                let pen_e = (b + 6).min(probe_d);
                for d in (b + 1).min(probe_d)..pen_e {
                    penumbra_vals.push(sample_strip_pixel(raw, side, uu, d));
                }
                let deep_pen_e = (b + 4).min(probe_d);
                for d in (b + 2).min(probe_d)..deep_pen_e {
                    deep_penumbra_vals.push(sample_strip_pixel(raw, side, uu, d));
                }
            }

            let out_med = if out_vals.is_empty() {
                0
            } else {
                percentile_u8(&mut out_vals, 50, 100)
            };
            let out_p10 = if out_vals.is_empty() {
                0
            } else {
                percentile_u8(&mut out_vals, 10, 100)
            };
            let adj_out_med = if adj_out_vals.is_empty() {
                0
            } else {
                percentile_u8(&mut adj_out_vals, 50, 100)
            };
            let in_med = if in_vals.is_empty() {
                paper
            } else {
                percentile_u8(&mut in_vals, 50, 100)
            };
            let pen_p10 = if penumbra_vals.is_empty() {
                255
            } else {
                percentile_u8(&mut penumbra_vals, 10, 100)
            };
            let deep_pen_p25 = if deep_penumbra_vals.is_empty() {
                255
            } else {
                percentile_u8(&mut deep_penumbra_vals, 25, 100)
            };

            // Require the flat white surround to extend right up to the bar's
            // outer ramp so a detached printed rule sitting inside toned paper
            // cannot inherit the sheet's outer surround step.
            let has_flat_surround =
                med_d0 >= 2 && out_med >= 248 && out_p10 >= 242 && adj_out_med >= 248;
            let at_sheet_surround =
                sur_depth[side] >= 2 && med_d0.abs_diff(sur_depth[side]) <= 4 && has_flat_surround;
            let cross_edge_step = has_flat_surround && i32::from(out_med) - i32::from(in_med) >= 4;
            let has_penumbra = i32::from(pen_p10) <= i32::from(paper) - 14;
            // A crisp flush authored frame can have a 1 px antialiasing fringe at
            // `b + 1`, whereas a physical scanner bed casts a multi-pixel shadow
            // penumbra into `b + 2..b + 6`.
            let has_deep_penumbra = i32::from(deep_pen_p25) <= i32::from(paper) - 10;

            let flush_continuous_bed = med_d0 < 2
                && mid_frac >= 0.04
                && has_penumbra
                && has_deep_penumbra
                && (anchors_corner || u_span.saturating_mul(2) >= span);
            let inset_sheet_rail = has_flat_surround
                && ((at_sheet_surround
                    && (anchors_corner || (cross_edge_step && u_span.saturating_mul(2) >= span)))
                    || (cross_edge_step && anchors_corner))
                && (has_penumbra || p90_thick >= min_strong_thick_px || p10_min <= 60);

            if !inset_sheet_rail && !flush_continuous_bed {
                continue;
            }

            accepted_bars.push(AcceptedSideBar {
                side,
                near: AcceptedBarEndpoint {
                    u: u_start,
                    d0: d0_arr[u_start].unwrap_or(0),
                    d1: d1_arr[u_start],
                },
                far: AcceptedBarEndpoint {
                    u: u_end,
                    d0: d0_arr[u_end].unwrap_or(0),
                    d1: d1_arr[u_end],
                },
            });

            // Mark only scanlines accepted by `run_u`, bridging skipped internal
            // gap columns strictly at the last accepted bar depth so a separate
            // deeper stroke inside a short break is never marked.
            let mut prev_a = d0_arr[u_start].unwrap_or(0);
            let mut prev_b = d1_arr[u_start];
            let mut run_cursor = 0usize;
            for uu in u_start..=u_end {
                let (a, b) = if run_u.get(run_cursor) == Some(&uu) {
                    run_cursor += 1;
                    let cur_a = d0_arr[uu].unwrap_or(prev_a);
                    prev_a = cur_a;
                    prev_b = d1_arr[uu];
                    (cur_a, d1_arr[uu])
                } else {
                    (prev_a, prev_b)
                };
                for d in a..=b {
                    if sample_strip_pixel(raw, side, uu, d) <= support_cut {
                        set_strip_pixel(&mut mask, side, uu, d);
                    }
                }
            }

            // Follow a faint continuation of an already-accepted inset physical
            // sheet rail along its established outer-surround trajectory (e.g.
            // a fore-edge whose lower tail fades above `core_cut` yet still
            // binarizes as a dark stub). Require the flat outer surround, clear
            // inner margin, and tight depth tracking so authored marks beside
            // the edge are never absorbed.
            if inset_sheet_rail {
                let tail_gap_limit = (3.0 * px_per_mm).round().max(8.0) as usize;
                let tail_cut = support_cut.max(paper.saturating_sub(14));
                let trace_tail = |mask: &mut BinaryImage,
                                  start_u: usize,
                                  dir: isize,
                                  mut track_a: usize,
                                  mut track_b: usize| {
                    let mut u_cur = start_u as isize + dir;
                    let mut gap = 0usize;
                    while u_cur >= 0 && (u_cur as usize) < span && gap <= tail_gap_limit {
                        let uu = u_cur as usize;
                        let lo = track_a.saturating_sub(3);
                        let hi = (track_b + 3).min(depth_max.min(probe_d).saturating_sub(1));
                        let found =
                            (lo..=hi).find(|&d| sample_strip_pixel(raw, side, uu, d) <= tail_cut);
                        if let Some(first_d) = found {
                            let mut a = first_d;
                            while a > lo && sample_strip_pixel(raw, side, uu, a - 1) <= tail_cut {
                                a -= 1;
                            }
                            let mut b = first_d;
                            while b < hi && sample_strip_pixel(raw, side, uu, b + 1) <= tail_cut {
                                b += 1;
                            }
                            let outer_clear = a >= 2
                                && (0..a.saturating_sub(1)).all(|d| {
                                    sample_strip_pixel(raw, side, uu, d) >= surround_floor
                                });
                            let inner_clear_end = (b + 1 + min_clear_gap).min(probe_d);
                            let inner_clear = (b + 1..inner_clear_end)
                                .all(|d| sample_strip_pixel(raw, side, uu, d) > core_cut);
                            let detached_dark = gap > 2
                                && (a..=b)
                                    .any(|d| sample_strip_pixel(raw, side, uu, d) <= core_cut);
                            if outer_clear && inner_clear && !detached_dark && b - a < max_bar_thick
                            {
                                for d in a..=b {
                                    set_strip_pixel(mask, side, uu, d);
                                }
                                track_a = a;
                                track_b = b;
                                gap = 0;
                            } else {
                                gap += 1;
                            }
                        } else {
                            gap += 1;
                        }
                        u_cur += dir;
                    }
                };
                let start_a = d0_arr[u_start].unwrap_or(0);
                let start_b = d1_arr[u_start];
                let end_a = d0_arr[u_end].unwrap_or(0);
                let end_b = d1_arr[u_end];
                trace_tail(&mut mask, u_start, -1, start_a, start_b);
                trace_tail(&mut mask, u_end, 1, end_a, end_b);
            }
        }
    }

    // Close L-corner junctions where two adjacent orthogonal accepted rails meet
    // at a shared physical sheet corner.
    let corner_bridge = corner_tol.saturating_mul(2);
    for first in &accepted_bars {
        for second in &accepted_bars {
            let (left_right, top_bottom) = match (first.side, second.side) {
                (0 | 2, 1 | 3) => (first, second),
                _ => continue,
            };
            let vert_end = if top_bottom.side == 1 {
                left_right.near
            } else {
                left_right.far
            };
            let horiz_end = if left_right.side == 0 {
                top_bottom.near
            } else {
                top_bottom.far
            };
            let vert_x_range = if left_right.side == 0 {
                vert_end.d0..=vert_end.d1
            } else {
                w.saturating_sub(1 + vert_end.d1)..=w.saturating_sub(1 + vert_end.d0)
            };
            let horiz_y_range = if top_bottom.side == 1 {
                horiz_end.d0..=horiz_end.d1
            } else {
                h.saturating_sub(1 + horiz_end.d1)..=h.saturating_sub(1 + horiz_end.d0)
            };
            let x_min = (*vert_x_range.start()).min(horiz_end.u);
            let x_max = (*vert_x_range.end()).max(horiz_end.u);
            let y_min = (*horiz_y_range.start()).min(vert_end.u);
            let y_max = (*horiz_y_range.end()).max(vert_end.u);
            if x_max.saturating_sub(x_min) <= corner_bridge
                && y_max.saturating_sub(y_min) <= corner_bridge
            {
                for y in y_min..=y_max.min(h - 1) {
                    for x in x_min..=x_max.min(w - 1) {
                        if raw.get(x, y) <= support_cut {
                            mask.set(x, y, true);
                        }
                    }
                }
            }
        }
    }

    if let Some(protected) = manual_protected {
        debug_assert_eq!((protected.width(), protected.height()), (w, h));
        mask = mask.subtract(protected);
    }

    AcquisitionEdgeVerdict { mask }
}

/// Applies the rendered shared acquisition-edge verdict to a final binary
/// foreground raster. Removes accepted bar pixels plus compact edge-corridor
/// components whose majority area belongs to the verdict, without crossing into
/// interior authored print or `manual_protected`.
///
/// Returns `(binary_removed, background_suppression)` where `binary_removed`
/// holds the foreground pixels cleared from `binary` and
/// `background_suppression` holds the full dilated acquisition footprint (for
/// Mixed background whitening so the continuous-tone background cannot repaint
/// a removed scanner bar).
pub(crate) fn remove_acquisition_edge_bars(
    binary: &BinaryImage,
    acquisition_mask: &BinaryImage,
    manual_protected: Option<&BinaryImage>,
    dpi: f64,
    canonical_dpi: f64,
) -> (BinaryImage, BinaryImage) {
    let (w, h) = (binary.width(), binary.height());
    debug_assert_eq!(
        (acquisition_mask.width(), acquisition_mask.height()),
        (w, h)
    );
    if acquisition_mask.count_black() == 0 {
        return (BinaryImage::new(w, h), BinaryImage::new(w, h));
    }
    // Cover the half-sample resampling halo when mapping canonical analysis
    // pixels onto a higher-DPI rendered grid (e.g. 150 -> 600 DPI).
    let sample_margin = ((dpi / canonical_dpi.max(1.0)).ceil() as usize).clamp(1, 4);
    let mut footprint = dilate(acquisition_mask, sample_margin, sample_margin);
    if let Some(protected) = manual_protected {
        debug_assert_eq!((protected.width(), protected.height()), (w, h));
        footprint = footprint.subtract(protected);
    }
    let components = ComponentMap::from_binary(binary);
    let overlap = components.mask_counts_by_component(&footprint);
    let protected_overlap = manual_protected.map(|mask| components.mask_counts_by_component(mask));
    let corridor_x = (w / 10).max(16);
    let corridor_y = (h / 10).max(16);
    let mut interior_pixels = vec![0usize; components.components().len() + 1];
    for y in corridor_y..h.saturating_sub(corridor_y) {
        for x in corridor_x..w.saturating_sub(corridor_x) {
            let label = components.label_at(x, y) as usize;
            if label != 0 {
                interior_pixels[label] += 1;
            }
        }
    }
    let whole_component: Vec<bool> = std::iter::once(false)
        .chain(components.components().iter().map(|component| {
            let label = component.label as usize;
            let in_manual = protected_overlap
                .as_ref()
                .is_some_and(|counts| counts[label] > 0);
            if in_manual || overlap[label] == 0 {
                return false;
            }
            interior_pixels[label] == 0 && overlap[label].saturating_mul(2) >= component.area
        }))
        .collect();
    let binary_removed = BinaryImage::from_fn_parallel(w, h, |x, y| {
        if !binary.get(x, y) {
            return false;
        }
        if footprint.get(x, y) {
            return true;
        }
        let label = components.label_at(x, y) as usize;
        label != 0 && whole_component[label]
    });
    let background_suppression = footprint.or(&binary_removed);
    (binary_removed, background_suppression)
}

/// Drops mask components whose dark ink (or total area, when a light component
/// has no pixels below Otsu's threshold) is at least 75% owned by the dilated
/// acquisition-edge halo.
pub(crate) fn drop_acquisition_owned_components(
    mask: &BinaryImage,
    raw: &GrayImage,
    acq_dilated: &BinaryImage,
) -> BinaryImage {
    let components = ComponentMap::from_binary(mask);
    let acq_counts = components.mask_counts_by_component(acq_dilated);
    if !acq_counts.iter().any(|&count| count > 0) {
        return mask.clone();
    }
    let threshold = otsu_threshold(raw);
    let mut dark_total = vec![0usize; components.components().len() + 1];
    let mut dark_in_acq = vec![0usize; components.components().len() + 1];
    for y in 0..mask.height() {
        for x in 0..mask.width() {
            let label = components.label_at(x, y) as usize;
            if label != 0 && acq_counts[label] > 0 && raw.get(x, y) < threshold {
                dark_total[label] += 1;
                if acq_dilated.get(x, y) {
                    dark_in_acq[label] += 1;
                }
            }
        }
    }
    components.retain(|component| {
        let label = component.label as usize;
        if acq_counts[label] == 0 {
            return true;
        }
        let total = dark_total[label];
        if total == 0 {
            acq_counts[label].saturating_mul(100) < component.area.saturating_mul(75)
        } else {
            dark_in_acq[label].saturating_mul(100) < total.saturating_mul(75)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fore_edge_rail_reports_the_column_its_inner_edge_reaches() {
        let mut page = BinaryImage::new(800, 1000);
        let mut fill = |x: Range<usize>, y: Range<usize>| {
            for row in y {
                for column in x.clone() {
                    page.set(column, row, true);
                }
            }
        };
        // Lines of glyphs, and a fore-edge strip a few pixels inside the
        // right edge of the raster.
        for line in 0..20 {
            for glyph in 0..30 {
                fill(
                    100 + glyph * 20..112 + glyph * 20,
                    100 + line * 40..116 + line * 40,
                );
            }
        }
        fill(785..790, 100..900);

        let (rails, reach) = side_edge_rails(&page, None);

        assert_eq!(reach, [None, Some(785)]);
        assert!(rails.get(787, 500), "the strip is not a rail");
        assert!(!rails.get(105, 105), "a glyph became a rail");
    }

    /// Builds a continuous-tone synthetic leaf (`w x h`) with an outer pure-white
    /// scanner surround (`sur_l, sur_t, sur_r, sur_b`) and warm textured paper
    /// inside, plus a folio/running-head/horizontal-rule block well inside.
    fn continuous_tone_leaf(w: usize, h: usize, sur: [usize; 4], paper: u8) -> GrayImage {
        let mut img = GrayImage::new(w, h, 255);
        for y in sur[1]..h.saturating_sub(sur[3]) {
            for x in sur[0]..w.saturating_sub(sur[2]) {
                // Continuous-tone paper variation + subtle grain so midtone
                // statistics match real scans.
                let grain = ((x.wrapping_mul(17) ^ y.wrapping_mul(31)) % 14) as u8;
                let value = paper.saturating_sub(grain);
                img.set(x, y, value);
            }
        }
        // Authored folio, running head, and header rule.
        for y in 95..112 {
            for x in 120..132 {
                img.set(x, y, 22);
            }
        }
        for word in 0..5 {
            let x0 = 260 + word * 44;
            for y in 94..108 {
                for x in x0..x0 + 28 {
                    img.set(x, y, 24);
                }
            }
        }
        for y in 122..124 {
            for x in 120..w.saturating_sub(80) {
                img.set(x, y, 26);
            }
        }
        // Body text lines so interior paper has normal print contrast.
        for line in 0..16 {
            let y0 = 170 + line * 48;
            if y0 + 12 >= h.saturating_sub(sur[3] + 40) {
                break;
            }
            for glyph in 0..24 {
                let x0 = 120 + glyph * 24;
                if x0 + 14 >= w.saturating_sub(sur[2] + 40) {
                    break;
                }
                for y in y0..y0 + 12 {
                    for x in x0..x0 + 12 {
                        img.set(x, y, 28);
                    }
                }
            }
        }
        img
    }

    #[test]
    fn inset_tapered_l_wedge_is_detected_while_authored_header_survives() {
        let mut leaf = continuous_tone_leaf(860, 1200, [14, 12, 12, 12], 246);
        // Tapered L-shaped scanner bar along left and top physical sheet edges.
        for y in 12..1188 {
            let x0 = 14 + (y / 300);
            for x in x0..x0 + 6 {
                leaf.set(x, y, 24);
            }
            leaf.set(x0 + 6, y, 180);
            leaf.set(x0 + 7, y, 212);
        }
        for x in 14..380 {
            let thick = 6usize.saturating_sub(x / 100).max(3);
            for y in 12..12 + thick {
                leaf.set(x, y, 20);
            }
            leaf.set(x, 12 + thick, 185);
            leaf.set(x, 12 + thick + 1, 215);
        }

        let verdict = detect_acquisition_edge_bars(
            &leaf,
            150.0,
            allowed_acquisition_sides(PageHalf::Left),
            None,
        );

        // Both arms and the L-corner junction are flagged.
        assert!(
            verdict.mask.get(16, 14),
            "L-corner junction must be detected"
        );
        assert!(
            verdict.mask.get(17, 600),
            "left vertical bar must be detected"
        );
        assert!(
            verdict.mask.get(220, 14),
            "top horizontal bar must be detected"
        );
        // Detached authored folio, running head, and header rule are untouched.
        assert!(!verdict.mask.get(124, 102), "folio must never be flagged");
        assert!(
            !verdict.mask.get(270, 100),
            "running head must never be flagged"
        );
        assert!(
            !verdict.mask.get(300, 123),
            "header rule must never be flagged"
        );
    }

    #[test]
    fn slanted_partial_head_bar_is_detected_on_right_leaf() {
        let mut leaf = continuous_tone_leaf(820, 1200, [0, 12, 12, 12], 248);
        // Slanted top-right head bar tapering into the right physical corner.
        for x in 320..808 {
            let thick = 3 + ((x - 320) * 6) / 488;
            for y in 12..12 + thick {
                leaf.set(x, y, 18);
            }
            leaf.set(x, 12 + thick, 195);
        }

        let verdict = detect_acquisition_edge_bars(
            &leaf,
            150.0,
            allowed_acquisition_sides(PageHalf::Right),
            None,
        );

        assert!(
            verdict.mask.get(600, 14),
            "slanted head bar must be detected"
        );
        assert!(!verdict.mask.get(124, 102), "folio must remain intact");
        assert!(
            !verdict.mask.get(300, 123),
            "header rule must remain intact"
        );
    }

    #[test]
    fn binary_edge_frame_and_authored_box_tab_and_pale_shadow_are_not_detected() {
        // 1. Binary edge-frame scan (06-arabic-edge-frame archetype): flush 0/255.
        let mut binary_frame = GrayImage::new(800, 1100, 255);
        for y in 0..14 {
            for x in 0..700 {
                binary_frame.set(x, y, 0);
            }
        }
        for y in 0..1100 {
            for x in 0..14 {
                binary_frame.set(x, y, 0);
            }
        }
        assert!(
            detect_acquisition_edge_bars(&binary_frame, 150.0, [true; 4], None).is_empty(),
            "binary flush edge frame must remain untouched"
        );

        // 2. Authored marginal tab box turning 90 deg inward (r09 archetype).
        let mut tab_page = continuous_tone_leaf(800, 1100, [0, 0, 24, 0], 254);
        for y in 80..380 {
            for x in 770..774 {
                tab_page.set(x, y, 25);
            }
        }
        for x in 720..774 {
            for y in 80..84 {
                tab_page.set(x, y, 25);
            }
            for y in 376..380 {
                tab_page.set(x, y, 25);
            }
        }
        assert!(
            detect_acquisition_edge_bars(&tab_page, 150.0, [true; 4], None).is_empty(),
            "authored inward-turning marginal tab box must remain untouched"
        );

        // 3. Pale gray sheet-edge shading (r12 archetype, luminance ~155).
        let mut pale_shadow = continuous_tone_leaf(800, 1100, [0, 12, 12, 12], 248);
        for x in 10..788 {
            for y in 12..22 {
                pale_shadow.set(x, y, 155);
            }
        }
        assert!(
            detect_acquisition_edge_bars(&pale_shadow, 150.0, [true; 4], None).is_empty(),
            "pale gray shadow must not trigger dark scanner-bar removal"
        );

        // 4. Manual protection strictly preserves user-protected region.
        let mut with_bar = continuous_tone_leaf(820, 1200, [0, 12, 12, 12], 248);
        for x in 320..808 {
            for y in 12..18 {
                with_bar.set(x, y, 18);
            }
            with_bar.set(x, 18, 195);
        }
        let mut manual_protected = BinaryImage::new(820, 1200);
        for x in 500..700 {
            for y in 0..40 {
                manual_protected.set(x, y, true);
            }
        }
        let verdict = detect_acquisition_edge_bars(
            &with_bar,
            150.0,
            allowed_acquisition_sides(PageHalf::Right),
            Some(&manual_protected),
        );
        assert!(
            !verdict.mask.get(600, 14),
            "manually protected region must stay out of acquisition-bar verdict"
        );
        assert!(
            verdict.mask.get(400, 14),
            "unprotected bar segment outside manual zone is still detected"
        );
    }

    #[test]
    fn detached_printed_rule_and_corner_inset_box_stay_intact() {
        // 1. Detached 3 px black printed rule sitting 3 px inside 230-tone
        // paper behind a 12 px white surround (columns 24..776 on an 800 px
        // leaf at 150 DPI). Must NOT inherit the sheet's outer surround step.
        let mut rule_page = continuous_tone_leaf(800, 1100, [12, 12, 12, 12], 230);
        for y in 15..18 {
            for x in 24..776 {
                rule_page.set(x, y, 0);
            }
        }
        assert!(
            detect_acquisition_edge_bars(&rule_page, 150.0, [true; 4], None).is_empty(),
            "detached printed rule inside toned paper must not be removed as a scanner bar"
        );

        // 2. Authored border box inset past the physical sheet corner (x=24
        // when left surround is 12 px) turning inward at both ends.
        let mut box_page = continuous_tone_leaf(800, 1100, [12, 12, 12, 12], 235);
        for y in 12..16 {
            for x in 24..776 {
                box_page.set(x, y, 10);
            }
        }
        for y in 16..80 {
            for x in 24..28 {
                box_page.set(x, y, 10);
            }
            for x in 772..776 {
                box_page.set(x, y, 10);
            }
        }
        assert!(
            detect_acquisition_edge_bars(&box_page, 150.0, [true; 4], None).is_empty(),
            "inward-turning authored border box inset from sheet corner must remain intact"
        );

        // 3. Flush black authored frame on toned paper with only a 1 px
        // antialiasing ramp at `b + 1` must remain intact, while a genuine
        // flush continuous-tone scanner bar with multi-pixel shadow penumbra
        // is detected.
        let mut flush_frame = continuous_tone_leaf(800, 1100, [0, 0, 0, 0], 230);
        for x in 0..800 {
            for y in 0..4 {
                flush_frame.set(x, y, 0);
            }
            flush_frame.set(x, 4, 210);
        }
        for y in 0..1100 {
            for x in 0..4 {
                flush_frame.set(x, y, 0);
            }
            for x in 796..800 {
                flush_frame.set(x, y, 0);
            }
        }
        assert!(
            detect_acquisition_edge_bars(&flush_frame, 150.0, [true; 4], None).is_empty(),
            "flush authored frame with 1 px antialiasing ramp on toned paper must remain intact"
        );

        let mut flush_bed = continuous_tone_leaf(800, 1100, [0, 0, 0, 0], 235);
        for x in 0..760 {
            for y in 0..8 {
                flush_bed.set(x, y, 18);
            }
            flush_bed.set(x, 8, 130);
            flush_bed.set(x, 9, 175);
            flush_bed.set(x, 10, 200);
            flush_bed.set(x, 11, 215);
            flush_bed.set(x, 12, 221);
        }
        let flush_verdict = detect_acquisition_edge_bars(&flush_bed, 150.0, [true; 4], None);
        assert!(
            flush_verdict.mask.get(400, 4),
            "genuine flush continuous-tone scanner bed with multi-pixel penumbra must be detected"
        );

        // 4. A separate deeper stroke inside a short break in an accepted top
        // bar must not be marked by the mask writer.
        let mut gapped_bar = continuous_tone_leaf(800, 1100, [12, 12, 12, 12], 244);
        for x in 12..620 {
            if (300..308).contains(&x) {
                // Separate stroke at depth 24..27 inside the break.
                for y in 24..27 {
                    gapped_bar.set(x, y, 15);
                }
                continue;
            }
            for y in 12..18 {
                gapped_bar.set(x, y, 16);
            }
            gapped_bar.set(x, 18, 190);
        }
        let gapped_verdict = detect_acquisition_edge_bars(&gapped_bar, 150.0, [true; 4], None);
        assert!(
            gapped_verdict.mask.get(200, 14),
            "accepted bar span must be detected"
        );
        assert!(
            !gapped_verdict.mask.get(304, 25),
            "separate deeper stroke inside a bar break must not be marked"
        );
    }

    #[test]
    fn drop_acquisition_owned_components_keeps_light_plate_touching_halo() {
        let mut raw = GrayImage::new(200, 200, 240);
        // Dark scanner bar on top-left so Otsu threshold sits below the light plate.
        for y in 0..20 {
            for x in 0..160 {
                raw.set(x, y, 20);
            }
        }
        // Flat light continuous-tone plate touching the bar halo at y=18..20.
        let mut mask = BinaryImage::new(200, 200);
        for y in 18..120 {
            for x in 30..150 {
                raw.set(x, y, 210);
                mask.set(x, y, true);
            }
        }
        let mut acq_dilated = BinaryImage::new(200, 200);
        for y in 0..22 {
            for x in 0..160 {
                acq_dilated.set(x, y, true);
            }
        }
        let retained = drop_acquisition_owned_components(&mask, &raw, &acq_dilated);
        assert!(
            retained.get(80, 60),
            "light plate with zero below-Otsu dark pixels touching the halo must be retained"
        );
    }

    #[test]
    fn inset_sheet_rail_follows_faint_lower_tail_while_sparing_nearby_authored_mark() {
        let mut page = continuous_tone_leaf(800, 1100, [14, 14, 14, 14], 242);
        // Strong upper fore-edge rail at x=14..18 running y=14..700.
        for y in 14..700 {
            for x in 14..18 {
                page.set(x, y, 22);
            }
            page.set(18, y, 175);
        }
        // Faint lower continuation along the same fore-edge trajectory (above core_cut
        // so it misses the primary run, yet darker than paper by ~28 gray levels).
        for y in 706..960 {
            for x in 15..18 {
                page.set(x, y, 212);
            }
        }
        // Separate authored mark deeper inside the page margin at x=65..74.
        for y in 740..790 {
            for x in 65..74 {
                page.set(x, y, 30);
            }
        }

        let verdict = detect_acquisition_edge_bars(&page, 150.0, [true; 4], None);
        assert!(
            verdict.mask.get(16, 300),
            "primary inset fore-edge rail must be detected"
        );
        assert!(
            verdict.mask.get(16, 840),
            "faint lower continuation along the accepted fore-edge trajectory must be detected"
        );
        assert!(
            !verdict.mask.get(69, 760),
            "unrelated inward authored mark must not be absorbed by tail continuation"
        );
    }

    #[test]
    fn inset_sheet_rail_tail_continuation_spares_detached_dark_mark_along_same_column() {
        let mut page = continuous_tone_leaf(800, 1100, [14, 14, 14, 14], 242);
        // Strong upper fore-edge rail at x=14..18 running y=14..700.
        for y in 14..700 {
            for x in 14..18 {
                page.set(x, y, 22);
            }
            page.set(18, y, 175);
        }
        // Faint lower continuation running y=706..960.
        for y in 706..960 {
            for x in 15..18 {
                page.set(x, y, 212);
            }
        }
        // Detached dark margin digit/mark 10 rows below the faint tail along the
        // exact same column (x=16..18, y=970..1000).
        for y in 970..1000 {
            for x in 16..18 {
                page.set(x, y, 20);
            }
        }

        let verdict = detect_acquisition_edge_bars(&page, 150.0, [true; 4], None);
        assert!(
            verdict.mask.get(16, 840),
            "faint lower continuation must still be detected"
        );
        assert!(
            !verdict.mask.get(17, 985),
            "detached dark mark below a gap must not be erased by faint-tail tracking"
        );
    }
}
