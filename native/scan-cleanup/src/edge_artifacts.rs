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

pub(crate) mod vertical_tracks;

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
    let components = ComponentMap::from_binary(binary);
    side_edge_rails_with_map(binary.width(), binary.height(), &components, page)
}

pub(crate) fn side_edge_rails_with_map(
    width: usize,
    height: usize,
    components: &ComponentMap,
    page: Option<Rect>,
) -> (BinaryImage, [Option<usize>; 2]) {
    let page = page.unwrap_or_else(|| Rect::new(0.0, 0.0, width as f64, height as f64));
    let mut rail = vec![false; components.components().len() + 1];
    for component in components.components() {
        rail[component.label as usize] = is_side_edge_rail(components, component, page);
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

/// Thin horizontal scanner-edge rails touching the top or bottom raster edge
/// within the outer fortieth of the sheet and isolated from interior ink.
/// Authored frames with perpendicular legs or lines of print right inside the
/// edge fail the inward clearance check; printed margin rules do not sit flush
/// on the raster edge.
pub(crate) fn horizontal_edge_rails(binary: &BinaryImage) -> (BinaryImage, [Option<usize>; 2]) {
    let (width, height) = (binary.width(), binary.height());
    if width == 0 || height == 0 {
        return (BinaryImage::new(width, height), [None, None]);
    }
    let components = ComponentMap::from_binary(binary);
    horizontal_edge_rails_with_map(width, height, &components)
}

pub(crate) fn horizontal_edge_rails_with_map(
    width: usize,
    height: usize,
    components: &ComponentMap,
) -> (BinaryImage, [Option<usize>; 2]) {
    if width == 0 || height == 0 {
        return (BinaryImage::new(width, height), [None, None]);
    }
    let mut rail = vec![false; components.components().len() + 1];
    let band = height.div_ceil(40).max(1);
    let clearance = (height / 50).max(4);
    let owner_area = (height / 50).max(4);
    let reach = [0, 1].map(|index| {
        let outer = |component: &Component| [component.top, height - 1 - component.bottom][index];
        let depth = |component: &Component| [component.bottom, height - 1 - component.top][index];
        let row = |cross: usize| [cross, height - 1 - cross][index];
        let piece = |component: &Component| {
            let length = component.right + 1 - component.left;
            let thickness = component.bottom + 1 - component.top;
            outer(component) <= RASTER_EDGE_SLIVER_PX
                && depth(component) < band
                && thickness * 40 <= height
                && length >= thickness.saturating_mul(2)
        };
        let single_rail = |component: &Component| {
            let length = component.right + 1 - component.left;
            let thickness = component.bottom + 1 - component.top;
            piece(component)
                && length >= thickness.saturating_mul(8)
                && length.saturating_mul(16) >= width
        };
        let mut pending = components
            .components()
            .iter()
            .filter(|component| piece(component))
            .filter(|component| {
                let columns = component.left.saturating_sub(clearance)
                    ..=(component.right + clearance).min(width - 1);
                let rows = depth(component) + 1..=(depth(component) + clearance).min(height - 1);
                !rows.clone().any(|cross| {
                    let y = row(cross);
                    columns.clone().any(|x| {
                        let label = components.label_at(x, y) as usize;
                        label != 0
                            && !piece(&components.components()[label - 1])
                            && components.components()[label - 1].area >= owner_area
                    })
                })
            })
            .collect::<Vec<_>>();
        let mut covered = vec![false; width];
        while let Some(seed) = pending.pop() {
            let mut run = vec![seed];
            let mut next = 0;
            while let Some(&member) = run.get(next) {
                run.extend(pending.extract_if(.., |candidate| {
                    candidate.top <= member.bottom + RASTER_EDGE_SLIVER_PX
                        && member.top <= candidate.bottom + RASTER_EDGE_SLIVER_PX
                        && candidate.left <= member.right + clearance
                        && member.left <= candidate.right + clearance
                }));
                next += 1;
            }
            covered.fill(false);
            for component in &run {
                covered[component.left..=component.right].fill(true);
            }
            let covered_width = covered.iter().filter(|&&c| c).count();
            if run.iter().any(|c| single_rail(c))
                || (run.len() > 1 && covered_width.saturating_mul(16) >= width)
            {
                for component in run {
                    rail[component.label as usize] = true;
                }
            }
        }
        components
            .components()
            .iter()
            .filter(|component| rail[component.label as usize] && depth(component) < band)
            .map(depth)
            .max()
            .map(row)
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

pub(crate) fn border_artifact_mask_from_binary_without_horizontal_rails(
    working: &GrayImage,
    binary: &BinaryImage,
) -> BinaryImage {
    let (width, height) = (working.width(), working.height());
    let horizontal_seed = open(binary, 40, 2);
    let vertical_seed = open(binary, 2, 40);
    let has_horizontal = horizontal_seed.count_black() > 0;
    let has_vertical = vertical_seed.count_black() > 0;
    if !has_horizontal && !has_vertical {
        return BinaryImage::new(width, height);
    }
    let border_candidates = match (has_horizontal, has_vertical) {
        (true, true) => reconstruct_binary(&horizontal_seed, binary)
            .or(&reconstruct_binary(&vertical_seed, binary)),
        (true, false) => reconstruct_binary(&horizontal_seed, binary),
        (false, true) => reconstruct_binary(&vertical_seed, binary),
        (false, false) => unreachable!(),
    };
    let retained = ComponentMap::from_binary(&border_candidates).retain(|component| {
        let comp_width = component.right - component.left + 1;
        let comp_height = component.bottom - component.top + 1;
        touches_raster_edge(component, width, height)
            && (comp_width * 2 >= width || comp_height * 2 >= height)
    });
    if retained.count_black() == 0 {
        return retained;
    }
    // A scanner border is usually a thin band hugging the page edge. Threshold
    // bloom on a normalized raster can bridge such a band to the nearest
    // authored structure (observed: a top bar swallowing the running head and
    // its rule through geodesic reconstruction), so the artifact mask is
    // clipped to the same 1/40 edge zone the mode selector uses for border
    // shapes. A solid scanner bed is the exception: rows or columns it covers
    // edge to edge are no authored structure, so the mask follows the bed and
    // its stippled fringe instead of leaving the bed's inner part as content.
    let row_coverage = |y: usize, span: Range<usize>| {
        if span.is_empty() {
            return 0.0;
        }
        let length = span.len();
        retained.count_black_in_row_range(y, span.start, span.end - 1) as f64 / length as f64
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
    retained.clip_to_border_bands(left, right, top, bottom)
}

pub(crate) fn border_artifact_mask_from_binary(
    working: &GrayImage,
    binary: &BinaryImage,
) -> BinaryImage {
    border_artifact_mask_from_binary_without_horizontal_rails(working, binary)
        .or(&horizontal_edge_rails(binary).0)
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
/// Spread halves exclude their fold side: the page-level vertical track
/// ownership owns binding marks there, and `fold_edge_filtering` keeps its
/// measured-band fragment cleanup.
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

/// Detects inset horizontal scanner-edge bars on bilevel or white-padded
/// scans, where flat pure-white canvas padding sits outboard of a thin dark
/// copier/scanner platen bar (e.g. a scan padded to a larger canvas size).
///
/// Flush binary edge frames (such as `06-arabic-edge-frame`, `sur_depth < 2`),
/// interior centered rules (reaching neither side edge), text-adjacent rules
/// (failing inward white-margin clearance), and closed 3-sided/4-sided
/// authored frames are explicitly spared.
fn padded_bilevel_horizontal_bars_with_surround(
    binary: &BinaryImage,
    dpi: f64,
    allowed_sides: [bool; 4],
) -> (BinaryImage, [usize; 4]) {
    let (w, h) = (binary.width(), binary.height());
    let mut mask = BinaryImage::new(w, h);
    if w < 32 || h < 32 || (!allowed_sides[1] && !allowed_sides[3]) {
        return (mask, [0; 4]);
    }

    let sample_bit = |side: usize, u: usize, d: usize| -> bool {
        match side {
            0 => binary.get(d, u),
            1 => binary.get(u, d),
            2 => binary.get(w - 1 - d, u),
            _ => binary.get(u, h - 1 - d),
        }
    };
    let set_bit = |out: &mut BinaryImage, side: usize, u: usize, d: usize| match side {
        0 => out.set(d, u, true),
        1 => out.set(u, d, true),
        2 => out.set(w - 1 - d, u, true),
        _ => out.set(u, h - 1 - d, true),
    };

    // Measure empty white outer canvas padding on all four sides. When one
    // horizontal side is a split cut (`!allowed_sides[0]` or `!allowed_sides[2]`),
    // the opposite outer side represents half the sheet width, so double its
    // search fraction to keep the same physical sheet-shift allowance.
    let mut sur_depth = [0usize; 4];
    for (side, depth_slot) in sur_depth.iter_mut().enumerate() {
        let is_horiz = side == 1 || side == 3;
        let extent = if is_horiz { h } else { w };
        let span = if is_horiz { w } else { h };
        let is_split_outer = (side == 0 && !allowed_sides[2]) || (side == 2 && !allowed_sides[0]);
        let limit = if is_split_outer {
            (extent / 7).max(2)
        } else {
            (extent / 14).max(2)
        };
        let mut d = 0usize;
        while d < limit {
            let black = (0..span).filter(|&u| sample_bit(side, u, d)).count();
            if black.saturating_mul(200) <= span {
                d += 1;
            } else {
                break;
            }
        }
        *depth_slot = d;
    }

    let px_per_mm = dpi.max(72.0) / 25.4;
    let max_padding = (h / 60).max(4);
    let depth_max = (h / 25).max(12).min(h);
    let max_bar_thick = ((4.5 * px_per_mm).round() as usize).clamp(6, (h / 35).max(6));
    let clear_gap = ((1.2 * px_per_mm).round() as usize).clamp(4, (h / 50).max(4));
    let inward_margin = ((2.5 * px_per_mm).round() as usize).clamp(8, (h / 40).max(8));
    let max_gap_u = (3.5 * px_per_mm).round().max(8.0) as usize;
    let bridge_gap_u = (12.0 * px_per_mm).round().max(24.0) as usize;
    let edge_tol = (w / 50).max(4);
    let corner_inset = (w / 60).max(6);
    let corner_tol = (3.0 * px_per_mm).round().max(6.0) as usize;
    let inward_turn_depth = (2.5 * px_per_mm).round().max(8.0) as usize;
    let symmetric_leg_min = (h / 5).max(16);

    struct CandidateBar {
        side: usize,
        u_start: usize,
        u_end: usize,
        med_d0: usize,
        p90_d1: usize,
        run_u: Vec<usize>,
        d0_arr: Vec<Option<usize>>,
        d1_arr: Vec<usize>,
    }

    let vertical_leg_span = |side: usize, u_center: usize, d_start: usize, max_depth: usize| {
        let u_lo = u_center.saturating_sub(4);
        let u_hi = (u_center + 5).min(w);
        let d_end = (d_start + max_depth).min(h);
        if d_end <= d_start {
            return 0usize;
        }
        let mut run = 0usize;
        let mut gap = 0usize;
        for d in d_start..d_end {
            if (u_lo..u_hi).any(|uu| sample_bit(side, uu, d)) {
                run += 1;
                gap = 0;
            } else {
                gap += 1;
                if gap > 6 {
                    break;
                }
            }
        }
        run
    };

    let mut candidates: [Option<CandidateBar>; 2] = [None, None];
    for (slot, side) in [1usize, 3usize].into_iter().enumerate() {
        let pad = sur_depth[side];
        if pad < 2 || pad > max_padding {
            continue;
        }
        let inset_end = (pad + 5).min(depth_max);
        let mut d0_arr = vec![None::<usize>; w];
        let mut d1_arr = vec![0usize; w];
        for u in 0..w {
            let Some(a) = (0..inset_end).find(|&d| sample_bit(side, u, d)) else {
                continue;
            };
            if a < 2 || (0..a - 1).any(|d| sample_bit(side, u, d)) {
                continue;
            }
            let mut b = a;
            while b + 1 < depth_max {
                if sample_bit(side, u, b + 1) {
                    b += 1;
                } else if b + 2 < depth_max && sample_bit(side, u, b + 2) {
                    b += 2;
                } else {
                    break;
                }
            }
            if b - a + 1 > max_bar_thick {
                continue;
            }
            let gap_end = (b + 1 + clear_gap).min(h);
            if (b + 1..gap_end).any(|d| sample_bit(side, u, d)) {
                continue;
            }
            d0_arr[u] = Some(a);
            d1_arr[u] = b;
        }

        // Link columns across short gaps, then merge collinear pieces along the
        // same outer row across wider clean gaps (e.g. a thin broken platen line).
        let mut raw_runs: Vec<Vec<usize>> = Vec::new();
        let mut u = 0usize;
        while u < w {
            let Some(first_d0) = d0_arr[u] else {
                u += 1;
                continue;
            };
            let mut run_u = vec![u];
            let mut last_u = u;
            let mut last_d0 = first_d0;
            let mut v = u + 1;
            while v < w && v - last_u <= max_gap_u {
                if let Some(next_d0) = d0_arr[v] {
                    if next_d0.abs_diff(last_d0) <= 3 {
                        run_u.push(v);
                        last_u = v;
                        last_d0 = next_d0;
                    }
                }
                v += 1;
            }
            u = last_u + 1;
            raw_runs.push(run_u);
        }

        let mut merged_runs: Vec<Vec<usize>> = Vec::new();
        for run in raw_runs {
            let can_merge = merged_runs.last().is_some_and(|prev| {
                let prev_end = *prev.last().expect("run non-empty");
                let next_start = run[0];
                if next_start <= prev_end || next_start - prev_end > bridge_gap_u {
                    return false;
                }
                let prev_d0 = d0_arr[prev_end].unwrap_or(0);
                let next_d0 = d0_arr[next_start].unwrap_or(0);
                if prev_d0.abs_diff(next_d0) > 2 {
                    return false;
                }
                let check_d1 = d1_arr[prev_end].max(d1_arr[next_start]);
                let check_hi = (check_d1 + clear_gap).min(h);
                let check_lo = prev_d0.min(next_d0).saturating_sub(1);
                let busy = (prev_end + 1..next_start)
                    .filter(|&uu| (check_lo..check_hi).any(|d| sample_bit(side, uu, d)))
                    .count();
                busy.saturating_mul(4) < next_start - prev_end
            });
            if can_merge {
                merged_runs
                    .last_mut()
                    .expect("merged_runs non-empty")
                    .extend(run);
            } else {
                merged_runs.push(run);
            }
        }

        let mut best: Option<CandidateBar> = None;
        for run_u in merged_runs {
            let u_start = run_u[0];
            let u_end = *run_u.last().expect("run non-empty");
            let u_span = u_end - u_start + 1;
            if u_span.saturating_mul(2) < w
                || run_u.len().saturating_mul(100) < u_span.saturating_mul(65)
            {
                continue;
            }
            let mut d0s: Vec<usize> = run_u.iter().filter_map(|&uu| d0_arr[uu]).collect();
            let mut d1s: Vec<usize> = run_u.iter().map(|&uu| d1_arr[uu]).collect();
            let med_d0 = percentile_usize(&mut d0s, 50, 100);
            let p90_d1 = percentile_usize(&mut d1s, 90, 100);
            if med_d0 < 2 || med_d0 > pad + 2 {
                continue;
            }
            // Must anchor near at least one physical side edge (or cut edge).
            let touches_near = u_start <= edge_tol;
            let touches_far = u_end + 1 + edge_tol >= w;
            if !touches_near && !touches_far {
                continue;
            }
            // Sustained clean white margin immediately inboard across the bar's interior.
            let inner_start = u_start + corner_inset;
            let inner_end = u_end.saturating_sub(corner_inset);
            if inner_start < inner_end {
                let mut checked = 0usize;
                let mut clear = 0usize;
                for &uu in &run_u {
                    if uu < inner_start || uu > inner_end {
                        continue;
                    }
                    checked += 1;
                    let b = d1_arr[uu];
                    let hi = (b + 1 + inward_margin).min(h);
                    if !(b + 1..hi).any(|d| sample_bit(side, uu, d)) {
                        clear += 1;
                    }
                }
                if checked > 0 && clear.saturating_mul(100) < checked.saturating_mul(95) {
                    continue;
                }
            }
            // Authored frame vetoes:
            // 1. Non-corner inward-turning leg (interior box/table). Allow the
            //    corner tolerance (`corner_tol`) so thick L-corner outer edges
            //    excluded from `d0_arr` by `clear_gap` still recognize the
            //    physical sheet corner.
            let on_near_corner = u_start <= sur_depth[0] + corner_tol;
            let on_far_corner = u_end + 1 + sur_depth[2] + corner_tol >= w;
            let left_leg = vertical_leg_span(side, u_start, p90_d1 + 1, h / 2);
            let right_leg = vertical_leg_span(side, u_end, p90_d1 + 1, h / 2);
            if (!on_near_corner && left_leg >= inward_turn_depth)
                || (!on_far_corner && right_leg >= inward_turn_depth)
            {
                continue;
            }
            // 2. Symmetric inset 3-sided authored border frame.
            let left_inset = u_start;
            let right_inset = w - 1 - u_end;
            if left_inset >= 2
                && right_inset >= 2
                && left_inset.abs_diff(right_inset) <= edge_tol
                && left_leg >= symmetric_leg_min
                && right_leg >= symmetric_leg_min
            {
                continue;
            }
            if best
                .as_ref()
                .is_none_or(|prev| u_span > prev.u_end - prev.u_start + 1)
            {
                best = Some(CandidateBar {
                    side,
                    u_start,
                    u_end,
                    med_d0,
                    p90_d1,
                    run_u,
                    d0_arr: d0_arr.clone(),
                    d1_arr: d1_arr.clone(),
                });
            }
        }
        candidates[slot] = best;
    }

    // 4-sided closed authored-frame veto: matching inset bars on BOTH top and
    // bottom connected by vertical walls on both sides.
    if let (Some(top), Some(bot)) = (&candidates[0], &candidates[1]) {
        let span_tol = (w / 40).max(8);
        if top.u_start.abs_diff(bot.u_start) <= span_tol
            && top.u_end.abs_diff(bot.u_end) <= span_tol
        {
            let side_wall = |u_center: usize| -> bool {
                let u_lo = u_center.saturating_sub(4);
                let u_hi = (u_center + 5).min(w);
                let y0 = top.p90_d1 + 1;
                let y1 = h.saturating_sub(bot.p90_d1 + 1);
                if y1 <= y0 {
                    return false;
                }
                let hits = (y0..y1)
                    .filter(|&y| (u_lo..u_hi).any(|x| binary.get(x, y)))
                    .count();
                hits.saturating_mul(2) >= y1 - y0
            };
            if side_wall(top.u_start) && side_wall(top.u_end) {
                return (mask, sur_depth);
            }
        }
    }

    for candidate in candidates.into_iter().flatten() {
        if !allowed_sides[candidate.side] {
            continue;
        }
        let mut prev_a = candidate.d0_arr[candidate.u_start].unwrap_or(candidate.med_d0);
        let mut prev_b = candidate.d1_arr[candidate.u_start];
        let mut cursor = 0usize;
        for uu in candidate.u_start..=candidate.u_end {
            let (a, b) = if candidate.run_u.get(cursor) == Some(&uu) {
                cursor += 1;
                let cur_a = candidate.d0_arr[uu].unwrap_or(prev_a);
                prev_a = cur_a;
                prev_b = candidate.d1_arr[uu];
                (cur_a, prev_b)
            } else {
                (prev_a, prev_b)
            };
            for d in a..=b {
                if sample_bit(candidate.side, uu, d) {
                    set_bit(&mut mask, candidate.side, uu, d);
                }
            }
        }
        // Close L-corner bar pixels where an outer vertical scanner line meets
        // the bar end, capped strictly at `p90_d1` so no vertical leg is climbed.
        let close_corner = |mask: &mut BinaryImage, from: usize, to: usize| {
            for uu in from..=to.min(w - 1) {
                for d in candidate.med_d0.saturating_sub(1)..=candidate.p90_d1.min(h - 1) {
                    if sample_bit(candidate.side, uu, d) {
                        set_bit(mask, candidate.side, uu, d);
                    }
                }
            }
        };
        if candidate.u_start <= sur_depth[0] + corner_tol {
            close_corner(
                &mut mask,
                candidate.u_start.saturating_sub(corner_tol),
                candidate.u_start,
            );
        }
        if candidate.u_end + 1 + sur_depth[2] + corner_tol >= w {
            close_corner(
                &mut mask,
                candidate.u_end,
                (candidate.u_end + corner_tol).min(w - 1),
            );
        }
    }

    (mask, sur_depth)
}

/// Detects horizontal scanner-edge / platen-edge bars on padded bilevel scans
/// (where white PDF canvas padding separates the scanned sheet's horizontal
/// edge bar from the raster boundary).
///
/// Requires at least 2 px of pure-white outer canvas padding (`sur_depth >= 2`,
/// immediately sparing flush binary frames such as `06-arabic-edge-frame`), a
/// thin bar spanning at least half the width anchored near a side edge, a
/// sustained clean white margin immediately inboard, and no 3-sided/4-sided
/// authored frame or interior box legs.
pub(crate) fn padded_bilevel_horizontal_bars_from_binary(
    binary: &BinaryImage,
    dpi: f64,
    allowed_sides: [bool; 4],
) -> BinaryImage {
    padded_bilevel_horizontal_bars_with_surround(binary, dpi, allowed_sides).0
}

/// Detects padded bilevel horizontal scanner bars from a raw grayscale plane,
/// returning the bar mask together with the physical sheet's outer horizontal
/// bounds `(left_edge, right_edge)` when a padded horizontal bar positively
/// corroborates the padded sheet boundary.
pub(crate) fn padded_bilevel_sheet_bounds_and_bars(
    raw: &GrayImage,
    dpi: f64,
) -> Option<(BinaryImage, usize, usize)> {
    let (w, h) = (raw.width(), raw.height());
    if w < 32 || h < 32 {
        return None;
    }
    let mut midtones = 0usize;
    let mut interior_hist = [0usize; 256];
    let mut interior_count = 0usize;
    let (pad_x, pad_y) = (w / 20, h / 20);
    for y in 0..h {
        let in_y = y >= pad_y && y < h - pad_y;
        let row = raw.row(y);
        for (x, &v) in row.iter().enumerate() {
            if (21..=234).contains(&v) {
                midtones += 1;
            }
            if in_y && x >= pad_x && x < w - pad_x {
                interior_hist[usize::from(v)] += 1;
                interior_count += 1;
            }
        }
    }
    let target = interior_count.saturating_mul(85) / 100;
    let mut acc = 0usize;
    let mut paper = 250u8;
    for (value, &count) in interior_hist.iter().enumerate() {
        acc += count;
        if acc >= target {
            paper = value as u8;
            break;
        }
    }
    let mid_frac = midtones as f64 / w.saturating_mul(h).max(1) as f64;
    if paper < 245 || mid_frac >= 0.08 {
        return None;
    }
    let dark_cut = 200u8.min(paper.saturating_sub(45));
    let bilevel = threshold_global(raw, dark_cut);
    let (mask, sur_depth) = padded_bilevel_horizontal_bars_with_surround(&bilevel, dpi, [true; 4]);
    if mask.count_black() == 0 {
        return None;
    }
    let left_edge = sur_depth[0];
    let right_edge = w.saturating_sub(1 + sur_depth[2]).max(left_edge);
    Some((mask, left_edge, right_edge))
}

/// Detects acquisition-edge scanner/backing bars along `allowed_sides`
/// (`[left, top, right, bottom]`) of a raw pre-normalization leaf.
///
/// Requires independent physical-sheet boundary evidence (continuous-tone scan
/// with either a flat bright outer surround + corner/sheet-boundary step, or a
/// flush continuous-tone backing bed with shaded penumbra), and vetoes inward-
/// turning authored frames/tabs as well as any pixel protected by
/// `manual_protected`. For bilevel / near-binary scans with flat white canvas
/// padding, delegates horizontal outer platen bars to
/// [`padded_bilevel_horizontal_bars_from_binary`].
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
    // Flush bilevel edge-frame scans (such as 06-arabic-edge-frame) lack both
    // continuous-tone shading and white canvas padding, and remain untouched.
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
    let mid_frac = midtones as f64 / w.saturating_mul(h).max(1) as f64;
    let padded_bilevel = || {
        let dark_cut = 200u8.min(paper.saturating_sub(45));
        let bilevel = threshold_global(raw, dark_cut);
        padded_bilevel_horizontal_bars_from_binary(&bilevel, dpi, allowed_sides)
    };
    if mid_frac < 0.035 {
        let mut mask = if paper >= 245 && (allowed_sides[1] || allowed_sides[3]) {
            padded_bilevel()
        } else {
            BinaryImage::new(w, h)
        };
        if let Some(protected) = manual_protected {
            debug_assert_eq!((protected.width(), protected.height()), (w, h));
            mask = mask.subtract(protected);
        }
        return AcquisitionEdgeVerdict { mask };
    }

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

            // Follow a faint continuation of an accepted inset sheet rail within ±3 px
            // of its anchor depth, requiring flat outer surround and clear inner margin.
            if inset_sheet_rail {
                let tail_gap_limit = (3.0 * px_per_mm).round().max(8.0) as usize;
                let tail_cut = support_cut.max(paper.saturating_sub(14));
                let max_d = depth_max.min(probe_d).saturating_sub(1);
                let trace_tail = |mask: &mut BinaryImage, start_u: usize, dir: isize| {
                    let lo = d0_arr[start_u].unwrap_or(0).saturating_sub(3);
                    let hi = (d1_arr[start_u] + 3).min(max_d);
                    let mut u_cur = start_u as isize + dir;
                    let mut gap = 0usize;
                    while u_cur >= 0 && (u_cur as usize) < span && gap <= tail_gap_limit {
                        let uu = u_cur as usize;
                        if let Some(first_d) =
                            (lo..=hi).find(|&d| sample_strip_pixel(raw, side, uu, d) <= tail_cut)
                        {
                            let mut a = first_d;
                            while a > lo && sample_strip_pixel(raw, side, uu, a - 1) <= tail_cut {
                                a -= 1;
                            }
                            let mut b = first_d;
                            while b < hi && sample_strip_pixel(raw, side, uu, b + 1) <= tail_cut {
                                b += 1;
                            }
                            let outer_clear = a >= 2
                                && (0..a - 1).all(|d| {
                                    sample_strip_pixel(raw, side, uu, d) >= surround_floor
                                });
                            let inner_clear = (b + 1..(b + 1 + min_clear_gap).min(probe_d))
                                .all(|d| sample_strip_pixel(raw, side, uu, d) > core_cut);
                            let detached_dark = gap > 0
                                && (a..=b)
                                    .any(|d| sample_strip_pixel(raw, side, uu, d) <= core_cut);
                            if outer_clear && inner_clear && !detached_dark && b - a < max_bar_thick
                            {
                                for d in a..=b {
                                    set_strip_pixel(mask, side, uu, d);
                                }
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
                trace_tail(&mut mask, u_start, -1);
                trace_tail(&mut mask, u_end, 1);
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

    // Dense 1-bit scans downscaled with area averaging can cross `mid_frac >= 0.035`
    // from antialiased glyph edges while keeping pure-white paper (`>= 248`).
    if paper >= 248 && mid_frac < 0.08 && (allowed_sides[1] || allowed_sides[3]) {
        let padded = padded_bilevel();
        if padded.count_black() > 0 {
            mask = mask.or(&padded);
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
#[inline]
fn propagate_bits_right(mut bits: u32, mask: u32) -> u32 {
    loop {
        let next = bits | ((bits >> 1) & mask);
        if next == bits {
            return bits;
        }
        bits = next;
    }
}

#[inline]
fn propagate_bits_left(mut bits: u32, mask: u32) -> u32 {
    loop {
        let next = bits | ((bits << 1) & mask);
        if next == bits {
            return bits;
        }
        bits = next;
    }
}

/// 8-connected geodesic reconstruction of `marker` inside `mask`, matching the
/// 8-connectivity of [`ComponentMap::from_binary`]. Returns `None` if the
/// pixel-DFS fallback exceeds its bounded work/memory budget so the caller can
/// fall back to compact run-based full-image CCL.
fn reconstruct_binary_8(marker: &BinaryImage, mask: &BinaryImage) -> Option<BinaryImage> {
    const MAX_FALLBACK_STACK_PIXELS: usize = 65_536;
    const MAX_FALLBACK_VISITED: usize = 262_144;
    debug_assert_eq!(
        (marker.width(), marker.height()),
        (mask.width(), mask.height())
    );
    let (width, height) = (marker.width(), marker.height());
    if width == 0 || height == 0 {
        return Some(BinaryImage::new(width, height));
    }
    let wpl = marker.words_per_line();
    let mask_words = mask.words();
    let mut out_words: Vec<u32> = marker
        .words()
        .iter()
        .zip(mask_words)
        .map(|(&a, &b)| a & b)
        .collect();

    let mut changed = false;
    for _ in 0..2 {
        changed = false;
        for y in 0..height {
            let row_off = y * wpl;
            let mut carry_right = 0u32;
            for wx in 0..wpl {
                let idx = row_off + wx;
                let m = mask_words[idx];
                let prev = out_words[idx];
                if m == 0 {
                    carry_right = 0;
                    continue;
                }
                let up8 = if y > 0 {
                    let up_off = (y - 1) * wpl;
                    let u = out_words[up_off + wx];
                    let u_left = (u >> 1)
                        | if wx > 0 {
                            (out_words[up_off + wx - 1] & 1) << 31
                        } else {
                            0
                        };
                    let u_right = (u << 1)
                        | if wx + 1 < wpl {
                            out_words[up_off + wx + 1] >> 31
                        } else {
                            0
                        };
                    u | u_left | u_right
                } else {
                    0
                };
                let seeded = prev | ((up8 | carry_right) & m);
                let next = propagate_bits_right(seeded, m);
                if next != prev {
                    out_words[idx] = next;
                    changed = true;
                }
                carry_right = (next & 1) << 31;
            }
        }
        for y in (0..height).rev() {
            let row_off = y * wpl;
            let mut carry_left = 0u32;
            for wx in (0..wpl).rev() {
                let idx = row_off + wx;
                let m = mask_words[idx];
                let prev = out_words[idx];
                if m == 0 {
                    carry_left = 0;
                    continue;
                }
                let down8 = if y + 1 < height {
                    let down_off = (y + 1) * wpl;
                    let d = out_words[down_off + wx];
                    let d_left = (d >> 1)
                        | if wx > 0 {
                            (out_words[down_off + wx - 1] & 1) << 31
                        } else {
                            0
                        };
                    let d_right = (d << 1)
                        | if wx + 1 < wpl {
                            out_words[down_off + wx + 1] >> 31
                        } else {
                            0
                        };
                    d | d_left | d_right
                } else {
                    0
                };
                let seeded = prev | ((down8 | carry_left) & m);
                let next = propagate_bits_left(seeded, m);
                if next != prev {
                    out_words[idx] = next;
                    changed = true;
                }
                carry_left = next >> 31;
            }
        }
        if !changed {
            break;
        }
    }

    if changed {
        let mut stack: Vec<(usize, usize)> = Vec::new();
        let mut visited = 0usize;
        for y in 0..height {
            let row_off = y * wpl;
            for wx in 0..wpl {
                let idx = row_off + wx;
                let m = mask_words[idx];
                let o = out_words[idx];
                let remaining = m & !o;
                if remaining == 0 {
                    continue;
                }
                let from_left = (o >> 1)
                    | if wx > 0 {
                        (out_words[idx - 1] & 1) << 31
                    } else {
                        0
                    };
                let from_right = (o << 1)
                    | if wx + 1 < wpl {
                        out_words[idx + 1] >> 31
                    } else {
                        0
                    };
                let up8 = if y > 0 {
                    let up_off = (y - 1) * wpl;
                    let u = out_words[up_off + wx];
                    let u_left = (u >> 1)
                        | if wx > 0 {
                            (out_words[up_off + wx - 1] & 1) << 31
                        } else {
                            0
                        };
                    let u_right = (u << 1)
                        | if wx + 1 < wpl {
                            out_words[up_off + wx + 1] >> 31
                        } else {
                            0
                        };
                    u | u_left | u_right
                } else {
                    0
                };
                let down8 = if y + 1 < height {
                    let down_off = (y + 1) * wpl;
                    let d = out_words[down_off + wx];
                    let d_left = (d >> 1)
                        | if wx > 0 {
                            (out_words[down_off + wx - 1] & 1) << 31
                        } else {
                            0
                        };
                    let d_right = (d << 1)
                        | if wx + 1 < wpl {
                            out_words[down_off + wx + 1] >> 31
                        } else {
                            0
                        };
                    d | d_left | d_right
                } else {
                    0
                };
                let mut seeds = remaining & (from_left | from_right | up8 | down8);
                if seeds != 0 {
                    out_words[idx] = o | seeds;
                    let base_x = wx * 32;
                    while seeds != 0 {
                        let bit = seeds.leading_zeros() as usize;
                        seeds &= !(1u32 << (31 - bit));
                        if stack.len() >= MAX_FALLBACK_STACK_PIXELS {
                            return None;
                        }
                        stack.push((base_x + bit, y));
                    }
                }
            }
        }
        while let Some((x, y)) = stack.pop() {
            visited += 1;
            if visited > MAX_FALLBACK_VISITED {
                return None;
            }
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(height - 1);
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(width - 1);
            for ny in y0..=y1 {
                let row_off = ny * wpl;
                for nx in x0..=x1 {
                    let idx = row_off + (nx >> 5);
                    let bit = 1u32 << (31 - (nx & 31));
                    if (mask_words[idx] & bit) != 0 && (out_words[idx] & bit) == 0 {
                        if stack.len() >= MAX_FALLBACK_STACK_PIXELS {
                            return None;
                        }
                        out_words[idx] |= bit;
                        stack.push((nx, ny));
                    }
                }
            }
        }
    }

    Some(BinaryImage::from_row_words(width, height, |y, row| {
        row.copy_from_slice(&out_words[y * wpl..(y + 1) * wpl]);
    }))
}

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
    let seed = binary.and(&footprint);
    if seed.count_black() == 0 {
        return (BinaryImage::new(w, h), footprint);
    }
    let components = match reconstruct_binary_8(&seed, binary) {
        Some(touched) => ComponentMap::from_binary(&touched),
        None => ComponentMap::from_binary(binary),
    };
    let overlap = components.mask_counts_by_component(&footprint);
    let protected_overlap = manual_protected.map(|mask| components.mask_counts_by_component(mask));
    let corridor_x = (w / 10).max(16);
    let corridor_y = (h / 10).max(16);
    let interior_x_end = w.saturating_sub(corridor_x);
    let interior_y_end = h.saturating_sub(corridor_y);
    let has_interior_rect = corridor_x < interior_x_end && corridor_y < interior_y_end;
    let mut any_whole = false;
    let whole_component: Vec<bool> = std::iter::once(false)
        .chain(components.components().iter().map(|component| {
            let label = component.label as usize;
            let in_manual = protected_overlap
                .as_ref()
                .is_some_and(|counts| counts[label] > 0);
            if in_manual || overlap[label] == 0 || overlap[label].saturating_mul(2) < component.area
            {
                return false;
            }
            if has_interior_rect {
                let ix0 = component.left.max(corridor_x);
                let ix1 = component.right.min(interior_x_end - 1);
                let iy0 = component.top.max(corridor_y);
                let iy1 = component.bottom.min(interior_y_end - 1);
                if ix0 <= ix1 && iy0 <= iy1 {
                    for y in iy0..=iy1 {
                        for x in ix0..=ix1 {
                            if components.label_at(x, y) == component.label {
                                return false;
                            }
                        }
                    }
                }
            }
            any_whole = true;
            true
        }))
        .collect();
    let binary_removed = if any_whole {
        seed.or(&components.retain(|c| whole_component[c.label as usize]))
    } else {
        seed
    };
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
    components.for_each_run(|y, start, end, label| {
        let lab = label as usize;
        if acq_counts[lab] == 0 {
            return;
        }
        let raw_row = raw.row(y);
        let acq_words = acq_dilated.row_words(y);
        let mut total = 0usize;
        let mut in_acq = 0usize;
        for (off, &px) in raw_row[start..end].iter().enumerate() {
            if px < threshold {
                total += 1;
                let x = start + off;
                if (acq_words[x >> 5] & (1u32 << (31 - (x & 31)))) != 0 {
                    in_acq += 1;
                }
            }
        }
        dark_total[lab] += total;
        dark_in_acq[lab] += in_acq;
    });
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
#[path = "edge_artifacts_tests.rs"]
mod tests;

#[cfg(test)]
mod remove_bars_parity_tests {
    use super::*;

    fn remove_acquisition_edge_bars_reference(
        binary: &BinaryImage,
        acquisition_mask: &BinaryImage,
        manual_protected: Option<&BinaryImage>,
        dpi: f64,
        canonical_dpi: f64,
    ) -> (BinaryImage, BinaryImage) {
        let (w, h) = (binary.width(), binary.height());
        if acquisition_mask.count_black() == 0 {
            return (BinaryImage::new(w, h), BinaryImage::new(w, h));
        }
        let sample_margin = ((dpi / canonical_dpi.max(1.0)).ceil() as usize).clamp(1, 4);
        let mut footprint = dilate(acquisition_mask, sample_margin, sample_margin);
        if let Some(protected) = manual_protected {
            footprint = footprint.subtract(protected);
        }
        let components = ComponentMap::from_binary(binary);
        let overlap = components.mask_counts_by_component(&footprint);
        let protected_overlap =
            manual_protected.map(|mask| components.mask_counts_by_component(mask));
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

    #[test]
    fn remove_acquisition_edge_bars_matches_full_ccl_including_diagonal_spirals() {
        let (w, h) = (180, 160);
        let mut binary = BinaryImage::new(w, h);
        let mut acq = BinaryImage::new(w, h);
        let mut protected = BinaryImage::new(w, h);

        // Edge bar along left edge with a diagonal 8-connected spur extending out of footprint.
        for y in 10..40 {
            for x in 0..4 {
                binary.set(x, y, true);
                acq.set(x, y, true);
            }
        }
        for step in 0..6 {
            binary.set(4 + step, 25 + step, true);
        }

        // Diagonal snake reaching into interior (must NOT be removed as whole component).
        for step in 0..30 {
            binary.set(1 + step, 60 + step, true);
        }
        acq.set(1, 60, true);
        acq.set(2, 61, true);

        // Component touching manual_protected (must NOT be removed as whole component).
        for y in 110..122 {
            for x in 0..6 {
                binary.set(x, y, true);
            }
            for x in 0..4 {
                acq.set(x, y, true);
            }
        }
        protected.set(5, 115, true);

        // Unrelated interior glyphs.
        for y in 40..120 {
            for x in 50..140 {
                if (x * 7 + y * 11) % 13 == 0 {
                    binary.set(x, y, true);
                }
            }
        }

        for prot in [None, Some(&protected)] {
            let actual = remove_acquisition_edge_bars(&binary, &acq, prot, 300.0, 150.0);
            let expected =
                remove_acquisition_edge_bars_reference(&binary, &acq, prot, 300.0, 150.0);
            assert_eq!(actual, expected);
        }
    }
}
