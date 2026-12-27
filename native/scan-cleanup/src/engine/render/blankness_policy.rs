//! Single owner for leaf blankness classification and bilevel-collapse rescue.

use super::*;

pub(super) fn unexplained_mark_on_leaf(source: &GrayImage, dpi: f64) -> bool {
    crate::coherent_edges::has_unexplained_source_mark(source)
        || crate::coherent_edges::has_coherent_edge_structure(
            &build_analysis_level(source, dpi, ANALYSIS_DPI_CEILING).image,
        )
}

// Let the normal blankness policy handle explained residue. A small area
// alone cannot identify dirt: even a solitary pencil dot may be intentional.
fn explained_residue(raw: &GrayImage, dpi: f64, paper: u8, grain: u8, depth: u8) -> bool {
    use scan_primitives::{threshold::threshold_global, ComponentMap};

    if depth > paper / 3 {
        return false;
    }
    let map = ComponentMap::from_binary(&threshold_global(raw, paper - 10));
    let marks = map.components();
    if let [band] = marks {
        // A fold spans much of the sheet and fades on both sides of its core.
        let width = band.right - band.left + 1;
        let height = band.bottom - band.top + 1;
        if width < 3 || height < raw.height() / 2 || height < 100 * width {
            return false;
        }
        let faded = (band.top..=band.bottom)
            .filter(|&y| {
                let row = &raw.row(y)[band.left..=band.right];
                let core = *row.iter().min().unwrap();
                row[0] > core + 8 && row[width - 1] > core + 8
            })
            .count();
        return faded * 10 >= height * 9;
    }
    // On grainy stock, require several weak grains scattered across both
    // axes. Protect rows, columns, strokes and stronger ink on the same leaf.
    if grain < 10 || depth > paper / 5 || marks.len() < 2 {
        return false;
    }
    let mm = dpi / 25.4;
    marks.iter().enumerate().all(|(i, m)| {
        (m.right - m.left + 1).max(m.bottom - m.top + 1) as f64 <= 0.6 * mm
            && marks[..i].iter().all(|other| {
                m.left.abs_diff(other.left) as f64 > 5.0 * mm
                    && m.top.abs_diff(other.top) as f64 > 5.0 * mm
            })
    })
}

/// A sparse leaf is never a reason to discard pixels. The paper estimate
/// controls only the lift to white, never which marks will be printed.
#[derive(Clone, Copy)]
pub(super) enum LeafKind {
    Ordinary,
    Blank,
    Sparse(Option<u8>),
}

pub(super) fn leaf_kind(raw: &GrayImage, dpi: f64, candidate: bool) -> LeafKind {
    // Reject ordinary print cheaply. No sampled decision can discard a leaf.
    let data = raw.data();
    let mut sample: Vec<_> = data
        .iter()
        .step_by((data.len() / 512).max(1))
        .copied()
        .collect();
    sample.sort_unstable();
    let mid = sample[sample.len() / 2];
    if !candidate && (mid < 160 || sample[sample.len() / 50].abs_diff(mid) > 12) {
        return LeafKind::Ordinary;
    }
    let mut histogram = [0usize; 256];
    for &v in data {
        histogram[v as usize] += 1;
    }
    let rank = |n: usize| {
        let mut count = 0;
        histogram
            .iter()
            .position(|&freq| {
                count += freq;
                count > n
            })
            .unwrap_or(255) as u8
    };
    // Dark outliers cannot set the surrounding paper level. Reject uneven
    // illumination instead of flattening faint strokes into an uncertain field.
    let paper = rank(data.len() / 2);
    let uniform = paper >= 160
        && rank(data.len() / 200).abs_diff(paper) <= 10
        && rank(data.len() * 99 / 100).abs_diff(paper) <= 10;
    let low = histogram[..usize::from(paper.saturating_sub(10))]
        .iter()
        .sum::<usize>();
    if uniform && low <= data.len() / 200 {
        // A paper lift clips light strokes regardless of their area. JPEG
        // edges can have bright spikes, but a sustained plateau is evidence
        // even beside dark ink. Require longer runs for weaker contrast.
        let bright = rank(data.len() * 9 / 10).max(paper.saturating_add(5));
        // Keep thin strokes on the pixel grid and probe beyond wider
        // pencil marks at the same physical distances on denser scans.
        let radius = |mm: f64| (mm * dpi / 25.4).round().max(3.) as isize;
        let distances = [3, radius(0.5), radius(1.2)];
        let stroke = |(i, &v): (usize, &u8)| {
            if v <= bright {
                return false;
            }
            let (x, y) = (i % raw.width(), i / raw.width());
            let sample = |dx, dy| {
                let xx = x.wrapping_add_signed(dx);
                let yy = y.wrapping_add_signed(dy);
                (xx < raw.width() && yy < raw.height()).then(|| raw.get(xx, yy))
            };
            let (length, contrast) = if v - paper >= 10 { (3, 10) } else { (7, 6) };
            [(1, 0), (0, 1), (1, 1), (-1, 1)]
                .into_iter()
                .any(|(dx, dy)| {
                    let mut lo = v;
                    let mut hi = v;
                    (0..length).all(|k| {
                        let Some(p) = sample(k * dx, k * dy) else {
                            return false;
                        };
                        lo = lo.min(p);
                        hi = hi.max(p);
                        // A soft scanner gradient can run along an entire edge.
                        // Ink rises above the paper on both sides of the run.
                        lo > bright
                            && hi - lo <= 2
                            && distances.into_iter().any(|r| {
                                [-r, r].into_iter().all(|offset| {
                                    sample(k * dx - offset * dy, k * dy + offset * dx)
                                        .is_some_and(|side| p.saturating_sub(side) >= contrast)
                                })
                            })
                    })
                })
        };
        if rank(data.len() - 1) > bright && data.iter().enumerate().any(stroke) {
            return LeafKind::Sparse(None);
        }
    }
    if uniform && low > 0 && low <= data.len() / 200 {
        // The median may be the interior of a pale plate. Let the existing
        // photo fallback preserve its tones before treating it as paper.
        if has_pale_tonal_structure(raw) {
            return LeafKind::Ordinary;
        }
        let grain = rank(data.len() * 9 / 10) - rank(data.len() / 10);
        if explained_residue(raw, dpi, paper, grain, paper - rank(0)) {
            return if candidate && !unexplained_mark_on_leaf(raw, dpi) {
                LeafKind::Blank
            } else {
                LeafKind::Ordinary
            };
        }
        if !candidate && crate::print_landmarks::has_print_line(raw, paper, dpi) {
            return LeafKind::Ordinary;
        }
        return LeafKind::Sparse(Some(paper));
    }
    if candidate {
        if unexplained_mark_on_leaf(raw, dpi) {
            LeafKind::Sparse(None)
        } else {
            LeafKind::Blank
        }
    } else {
        LeafKind::Ordinary
    }
}

pub(super) struct BlanknessPolicyInput<'a> {
    pub canonical_leaf_source: &'a GrayImage,
    pub canonical_routing_dpi: f64,
    pub force_clean_blank: bool,
    pub content_present: bool,
    pub leaf_manual_override: bool,
    pub options: &'a CleanupOptions,
    pub manual_protected_mask: Option<&'a BinaryImage>,
    pub rendered_picture_mask: Option<BinaryImage>,
    pub rendered_text_mask: Option<BinaryImage>,
    pub rendered_trusted_foreground_mask: Option<BinaryImage>,
    pub preserve_confirmed_photo_tones: bool,
    pub half: PageHalf,
}

pub(super) struct BlanknessPolicyOutput {
    pub rendered_picture_mask: Option<BinaryImage>,
    pub rendered_text_mask: Option<BinaryImage>,
    pub rendered_trusted_foreground_mask: Option<BinaryImage>,
    pub ink_ownership_mask: Option<BinaryImage>,
    pub pale_tonal_structure: bool,
    pub effectively_blank: bool,
    pub fail_closed_blank: bool,
    pub fold_edge_blank_leaf: bool,
    pub unowned_fold_edge_blank_leaf: bool,
    pub suppress_bilevel_collapse: bool,
    pub trusted_selection_applied: bool,
    pub trusted_mrc_background_preserved: bool,
}

pub(super) fn resolve_blankness_policy(input: BlanknessPolicyInput<'_>) -> BlanknessPolicyOutput {
    let BlanknessPolicyInput {
        canonical_leaf_source,
        canonical_routing_dpi,
        force_clean_blank,
        content_present,
        leaf_manual_override,
        options,
        manual_protected_mask,
        rendered_picture_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        preserve_confirmed_photo_tones,
        half,
    } = input;
    let manual_content_declared =
        leaf_manual_override || manual_content_declared(options, half, manual_protected_mask);
    let ink_ownership_mask =
        page_ink_ownership_mask(rendered_text_mask.as_ref(), rendered_picture_mask.as_ref());
    let unowned_ink = ink_ownership_mask
        .as_ref()
        .is_none_or(|mask| mask.count_black() < owned_ink_minimum(mask.width(), mask.height()));
    let raw_pale_tonal_structure = has_pale_tonal_structure(canonical_leaf_source);
    let raw_effectively_blank = is_effectively_blank(canonical_leaf_source, canonical_routing_dpi);
    let raw_fold_edge_blank = !content_present
        && !manual_content_declared
        && rendered_text_mask
            .as_ref()
            .is_none_or(|mask| mask.count_black() < owned_ink_minimum(mask.width(), mask.height()));
    // "Probably blank" only chooses the quick path; before any branch can emit
    // pure white, drop the leaf, or claim a blank fold corridor, any
    // unexplained mark on the source leaf vetoes the blank verdict.
    let blank_candidate = !manual_content_declared
        && (force_clean_blank
            || (!content_present && raw_effectively_blank)
            || raw_fold_edge_blank
            || (!content_present
                && unowned_ink
                && leaf_interior_is_blank(canonical_leaf_source, canonical_routing_dpi)));
    let unexplained_mark =
        blank_candidate && unexplained_mark_on_leaf(canonical_leaf_source, canonical_routing_dpi);
    let force_clean_blank = force_clean_blank && !manual_content_declared && !unexplained_mark;
    let pale_tonal_structure = !force_clean_blank && raw_pale_tonal_structure;
    let effectively_blank = force_clean_blank
        || (!manual_content_declared
            && !pale_tonal_structure
            && !content_present
            && !unexplained_mark
            && raw_effectively_blank);
    // A verso whose only survivor is the fold shadow along the leaf edge is a
    // blank page, and publishing the streak serves nobody. The leaf has to own
    // no text or picture ink and its inset interior must independently remain
    // blank. A pale plate therefore survives even when an edge shadow is also
    // present; only edge-confined unowned residue earns the white page.
    let unowned_edge_residue = !manual_content_declared
        && !pale_tonal_structure
        && !effectively_blank
        && !content_present
        && !unexplained_mark
        && unowned_ink
        && leaf_interior_is_blank(canonical_leaf_source, canonical_routing_dpi);
    // A pale reverse-side bleed-through can establish page-scale tonal
    // structure even when the leaf itself has no authored content. Treat that
    // combination as blank only when both ownership masks are below the same
    // minimum, the transformed interior is independently blank, and no
    // unexplained source mark is present.
    let pale_blank_leaf = !manual_content_declared
        && !unexplained_mark
        && pale_tonal_structure
        && !preserve_confirmed_photo_tones
        && half != PageHalf::Full
        && !content_present
        && unowned_ink
        && rendered_picture_mask
            .as_ref()
            .is_none_or(|mask| mask.count_black() < owned_ink_minimum(mask.width(), mask.height()))
        && leaf_interior_is_blank(canonical_leaf_source, canonical_routing_dpi);
    let fail_closed_blank = force_clean_blank
        || (!manual_content_declared
            && !pale_tonal_structure
            && !content_present
            && !unexplained_mark
            && (effectively_blank || unowned_edge_residue))
        || pale_blank_leaf;
    // A sparse false-positive picture mask is common on a blank verso beside
    // a fold shadow. Strict text evidence and the unexplained-mark veto guard
    // blank-leaf corner rail admission.
    let fold_edge_blank_leaf = raw_fold_edge_blank && !unexplained_mark;
    let unowned_fold_edge_blank_leaf = fold_edge_blank_leaf
        && rendered_picture_mask
            .as_ref()
            .is_none_or(|mask| mask.count_black() < owned_ink_minimum(mask.width(), mask.height()));
    // An unowned blank leaf (either no detected content box, or raw pixels
    // that are effectively blank with zero owned text/picture ink) must stay
    // crisp white B&W when binarization cleans its dust specks to zero,
    // instead of falling back to raw gray paper and speckles.
    let suppress_bilevel_collapse = effectively_blank
        || (!manual_content_declared
            && !unexplained_mark
            && !pale_tonal_structure
            && (unowned_fold_edge_blank_leaf || (unowned_ink && raw_effectively_blank)));
    // Whole-page abstention guarded against the old destructive whitening.
    // Picture zones now preserve continuous tone exactly while everything
    // else is smoothly normalized toward white, so cleanup is always safe and
    // every page keeps the white-paper contract. The flags and metadata fields
    // remain protocol-compatible markers; fresh output never sets them.
    let trusted_selection_applied = rendered_trusted_foreground_mask.is_some();
    let trusted_mrc_background_preserved = false;
    BlanknessPolicyOutput {
        rendered_picture_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        ink_ownership_mask,
        pale_tonal_structure,
        effectively_blank,
        fail_closed_blank,
        fold_edge_blank_leaf,
        unowned_fold_edge_blank_leaf,
        suppress_bilevel_collapse,
        trusted_selection_applied,
        trusted_mrc_background_preserved,
    }
}

/// Conservative necessary condition for [`resolve_blankness_policy`]'s
/// `fail_closed_blank` decision on a full, unrotated leaf with no manual
/// content or zone overrides. Any page that could fail closed via
/// `force_clean_blank` (150-DPI `is_blank_scan_candidate`), whole-leaf
/// `is_effectively_blank`, or `leaf_interior_is_blank` (`unowned_edge_residue`
/// / `pale_blank_leaf`) returns `true`. Passing `None` for RGB into
/// `is_blank_scan_candidate` is a strict superset because chroma only vetoes
/// blankness.
pub(crate) fn may_fail_closed_blank(gray: &GrayImage, dpi: f64) -> bool {
    whole_or_interior_is_blank(gray, dpi)
        || is_blank_scan_candidate(
            &build_analysis_level(gray, dpi, ANALYSIS_DPI_CEILING).image,
            None,
        )
}

#[inline]
fn accumulate_hist_4way(
    slice: &[u8],
    h0: &mut [u32; 256],
    h1: &mut [u32; 256],
    h2: &mut [u32; 256],
    h3: &mut [u32; 256],
) {
    let chunks = slice.chunks_exact(8);
    let remainder = chunks.remainder();
    for chunk in chunks {
        let i0 = chunk[0] as usize;
        let i1 = chunk[1] as usize;
        let i2 = chunk[2] as usize;
        let i3 = chunk[3] as usize;
        h0[i0] = h0[i0].wrapping_add(1);
        h1[i1] = h1[i1].wrapping_add(1);
        h2[i2] = h2[i2].wrapping_add(1);
        h3[i3] = h3[i3].wrapping_add(1);
        let i4 = chunk[4] as usize;
        let i5 = chunk[5] as usize;
        let i6 = chunk[6] as usize;
        let i7 = chunk[7] as usize;
        h0[i4] = h0[i4].wrapping_add(1);
        h1[i5] = h1[i5].wrapping_add(1);
        h2[i6] = h2[i6].wrapping_add(1);
        h3[i7] = h3[i7].wrapping_add(1);
    }
    for &value in remainder {
        let idx = value as usize;
        h0[idx] = h0[idx].wrapping_add(1);
    }
}

/// Evaluates `is_effectively_blank(gray, dpi) || leaf_interior_is_blank(gray, dpi)`
/// in a single 4-way unrolled pass over `gray` with exact bit-identical histograms.
fn whole_or_interior_is_blank(gray: &GrayImage, dpi: f64) -> bool {
    let data = gray.data();
    if data.is_empty() {
        return true;
    }
    let w = gray.width();
    let h = gray.height();
    let stride = gray.stride();
    let inset_x = (w as f64 * LEAF_EDGE_BAND_FRACTION) as usize;
    let inset_y = (h as f64 * LEAF_EDGE_BAND_FRACTION) as usize;
    let inner_w = w.saturating_sub(inset_x.saturating_mul(2));
    let inner_h = h.saturating_sub(inset_y.saturating_mul(2));
    if inner_w == 0 || inner_h == 0 || stride != w {
        return is_effectively_blank(gray, dpi) || leaf_interior_is_blank(gray, dpi);
    }

    let mut ih0 = [0u32; 256];
    let mut ih1 = [0u32; 256];
    let mut ih2 = [0u32; 256];
    let mut ih3 = [0u32; 256];
    let mut bh0 = [0u32; 256];
    let mut bh1 = [0u32; 256];
    let mut bh2 = [0u32; 256];
    let mut bh3 = [0u32; 256];

    let inner_x_end = inset_x + inner_w;
    let inner_y_end = inset_y + inner_h;

    if inset_y > 0 {
        accumulate_hist_4way(&data[..inset_y * w], &mut bh0, &mut bh1, &mut bh2, &mut bh3);
    }
    for y in inset_y..inner_y_end {
        let row = &data[y * w..(y + 1) * w];
        accumulate_hist_4way(&row[..inset_x], &mut bh0, &mut bh1, &mut bh2, &mut bh3);
        accumulate_hist_4way(
            &row[inset_x..inner_x_end],
            &mut ih0,
            &mut ih1,
            &mut ih2,
            &mut ih3,
        );
        accumulate_hist_4way(&row[inner_x_end..], &mut bh0, &mut bh1, &mut bh2, &mut bh3);
    }
    if inner_y_end < h {
        accumulate_hist_4way(
            &data[inner_y_end * w..h * w],
            &mut bh0,
            &mut bh1,
            &mut bh2,
            &mut bh3,
        );
    }
    if h * w < data.len() {
        accumulate_hist_4way(&data[h * w..], &mut bh0, &mut bh1, &mut bh2, &mut bh3);
    }

    let mut interior_hist = [0usize; 256];
    let mut total_hist = [0usize; 256];
    for i in 0..256 {
        let ic = ih0[i] as usize + ih1[i] as usize + ih2[i] as usize + ih3[i] as usize;
        let bc = bh0[i] as usize + bh1[i] as usize + bh2[i] as usize + bh3[i] as usize;
        interior_hist[i] = ic;
        total_hist[i] = ic + bc;
    }
    let total_area = w.saturating_mul(h);
    let inner_area = inner_w.saturating_mul(inner_h);
    histogram_is_effectively_blank(&total_hist, data.len(), total_area, dpi)
        || histogram_is_effectively_blank(&interior_hist, inner_area, inner_area, dpi)
}

pub(super) fn leaf_interior_is_blank(gray: &GrayImage, dpi: f64) -> bool {
    let inset_x = (gray.width() as f64 * LEAF_EDGE_BAND_FRACTION) as usize;
    let inset_y = (gray.height() as f64 * LEAF_EDGE_BAND_FRACTION) as usize;
    let width = gray.width().saturating_sub(inset_x.saturating_mul(2));
    let height = gray.height().saturating_sub(inset_y.saturating_mul(2));
    if width == 0 || height == 0 {
        return false;
    }
    let mut histogram = [0usize; 256];
    for y in inset_y..inset_y + height {
        for &value in &gray.row(y)[inset_x..inset_x + width] {
            histogram[usize::from(value)] += 1;
        }
    }
    let area = width.saturating_mul(height);
    histogram_is_effectively_blank(&histogram, area, area, dpi)
}

pub(super) fn pale_bilevel_collapse(binary: &BinaryImage, pale_tonal_structure: bool) -> bool {
    let area = binary.width().saturating_mul(binary.height());
    let ink_fraction = if pale_tonal_structure {
        PALE_TONAL_BILEVEL_COLLAPSE_INK_FRACTION
    } else {
        PALE_BILEVEL_COLLAPSE_INK_FRACTION
    };
    (binary.count_black() as f64) < area as f64 * ink_fraction
}

/// Maximum ink fraction and physical component size for isolated scanner dust
/// specks on an unowned blank leaf (no owned text or picture ink and no pale
/// tonal structure). A single printed page number or faint pencil note spans
/// several millimeters and is therefore never cleared as dust.
const UNOWNED_BLANK_SPECK_INK_FRACTION: f64 = 0.000_2;
const UNOWNED_BLANK_SPECK_MAX_EXTENT_MM: f64 = 1.2;
const UNOWNED_BLANK_SPECK_MAX_AREA_MM2: f64 = 1.2;
const UNOWNED_BLANK_SPECK_MAX_COMPONENTS: usize = 8;

/// Only fall back from B&W/Mixed to grayscale when the leaf actually carries
/// corroborated structure (a pale tonal plate, detected content, or owned
/// text/picture ink). An unowned blank leaf whose dust specks binarization
/// cleaned to zero must stay pure-white B&W instead of re-emitting raw gray
/// paper and speckles.
pub(super) fn should_fallback_bilevel_collapse(
    binary: &BinaryImage,
    suppress_bilevel_collapse: bool,
    pale_tonal_structure: bool,
) -> bool {
    !suppress_bilevel_collapse && pale_bilevel_collapse(binary, pale_tonal_structure)
}

pub(super) fn manual_content_declared(
    options: &CleanupOptions,
    half: PageHalf,
    manual_protected: Option<&BinaryImage>,
) -> bool {
    manual_protected.is_some()
        || match half {
            PageHalf::Full => options.manual_content_boxes.full.is_some(),
            PageHalf::Left => options.manual_content_boxes.left.is_some(),
            PageHalf::Right => options.manual_content_boxes.right.is_some(),
        }
}

/// Clears tiny isolated dust specks that survive binarization or despeckle
/// fallback on an unowned blank leaf with no tonal structure, keeping B&W
/// blank pages clean white while preserving single folio numerals and notes.
pub(super) fn finalize_bilevel_or_clear_specks(
    binary: BinaryImage,
    effectively_blank: bool,
    suppress_bilevel_collapse: bool,
    options: &CleanupOptions,
) -> CleanupRaster {
    if should_clear_unowned_blank_specks(
        &binary,
        effectively_blank,
        suppress_bilevel_collapse,
        options.despeckle,
        options.dpi,
    ) {
        CleanupRaster::Bilevel(BinaryImage::new(binary.width(), binary.height()))
    } else {
        CleanupRaster::Bilevel(binary)
    }
}

fn should_clear_unowned_blank_specks(
    binary: &BinaryImage,
    effectively_blank: bool,
    suppress_bilevel_collapse: bool,
    despeckle_enabled: bool,
    dpi: f64,
) -> bool {
    let area = binary.width().saturating_mul(binary.height());
    if effectively_blank
        || !suppress_bilevel_collapse
        || !despeckle_enabled
        || area == 0
        || binary.count_black() == 0
        || (binary.count_black() as f64) >= area as f64 * UNOWNED_BLANK_SPECK_INK_FRACTION
    {
        return false;
    }
    let dpi = dpi.max(72.0);
    let max_extent_px = (dpi * UNOWNED_BLANK_SPECK_MAX_EXTENT_MM / 25.4)
        .round()
        .max(4.0) as usize;
    let max_area_px = (UNOWNED_BLANK_SPECK_MAX_AREA_MM2 * (dpi / 25.4).powi(2))
        .round()
        .max(16.0) as usize;
    let map = ComponentMap::from_binary(binary);
    let components = map.components();
    !components.is_empty()
        && components.len() <= UNOWNED_BLANK_SPECK_MAX_COMPONENTS
        && components.iter().all(|component| {
            let width = component.right - component.left + 1;
            let height = component.bottom - component.top + 1;
            width <= max_extent_px && height <= max_extent_px && component.area <= max_area_px
        })
}

/// Measures whether a raw leaf raster is effectively blank relative to its own
/// median paper luminance (`paper_p50 - 20`, capped at `224`), so warm or
/// slightly shaded scanned book paper (~220-235 with grain) is not misread as
/// ink while faint folio numerals (~20-30 levels below paper) and dark text on
/// gray or white paper are preserved.
pub(super) fn is_effectively_blank(image: &GrayImage, dpi: f64) -> bool {
    let data = image.data();
    if data.is_empty() {
        return true;
    }
    let mut histogram = [0usize; 256];
    for &value in data {
        histogram[usize::from(value)] += 1;
    }
    histogram_is_effectively_blank(
        &histogram,
        data.len(),
        image.width().saturating_mul(image.height()),
        dpi,
    )
}

fn histogram_is_effectively_blank(
    histogram: &[usize; 256],
    sample_count: usize,
    area: usize,
    dpi: f64,
) -> bool {
    if sample_count == 0 {
        return true;
    }
    let target = sample_count.div_ceil(2).max(1);
    let mut seen = 0usize;
    let mut paper_p50 = 255u8;
    for (level, &count) in histogram.iter().enumerate() {
        seen += count;
        if seen >= target {
            paper_p50 = level as u8;
            break;
        }
    }
    if paper_p50 < 128 {
        return false;
    }
    let cutoff = paper_p50.saturating_sub(20).min(224);
    let ink: usize = histogram[..usize::from(cutoff)].iter().sum();
    let dpi_floor = (24.0 * (dpi / 300.0).powi(2)).round().max(6.0) as usize;
    let coverage_floor = (area as f64 * 0.00002).round() as usize;
    ink <= dpi_floor.max(coverage_floor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed_text_page(width: usize, height: usize) -> GrayImage {
        let mut page = GrayImage::new(width, height, 245);
        for line in 0..18 {
            let top = height / 8 + line * (height / 24);
            for y in top..(top + 10).min(height - 20) {
                for x in (width / 8..width * 7 / 8).step_by(9) {
                    for dx in 0..5 {
                        if x + dx < width {
                            page.set(x + dx, y, 25);
                        }
                    }
                }
            }
        }
        page
    }

    #[test]
    fn leaf_interior_is_blank_matches_cropped_histogram_parity() {
        let mut strided = GrayImage::with_stride(200, 300, 224, 12);
        for y in 0..strided.height() {
            strided.row_mut(y).fill(242);
            for x in 0..8 {
                strided.set(x, y, 20);
            }
        }
        let mut left_edge_40 = GrayImage::new(1200, 1600, 240);
        for y in 0..left_edge_40.height() {
            left_edge_40.row_mut(y)[..40].fill(0);
        }
        let cases = [
            ("blank-white", GrayImage::new(600, 800, 255), 300.0),
            ("uniform-110", GrayImage::new(1200, 1600, 110), 300.0),
            ("left-edge-40-black-cols", left_edge_40, 300.0),
            ("strided-edge-shadow", strided, 150.0),
            ("printed-text", printed_text_page(600, 800), 300.0),
        ];
        for (label, gray, dpi) in cases {
            let inset_x = (gray.width() as f64 * LEAF_EDGE_BAND_FRACTION) as usize;
            let inset_y = (gray.height() as f64 * LEAF_EDGE_BAND_FRACTION) as usize;
            let width = gray.width().saturating_sub(inset_x.saturating_mul(2));
            let height = gray.height().saturating_sub(inset_y.saturating_mul(2));
            let cropped = crop_gray(
                &gray,
                Rect::new(inset_x as f64, inset_y as f64, width as f64, height as f64),
            );
            assert_eq!(
                leaf_interior_is_blank(&gray, dpi),
                is_effectively_blank(&cropped, dpi),
                "in-place interior histogram diverged for {label}"
            );
        }
    }

    #[test]
    fn fail_closed_blank_implies_may_fail_closed_blank_across_all_routes() {
        let options = CleanupOptions::default();

        // 1. Blank white leaf.
        let blank_white = GrayImage::new(600, 800, 255);
        // 2. Warm grainy paper blank leaf.
        let mut warm_grain = GrayImage::new(600, 800, 228);
        for y in 0..warm_grain.height() {
            for x in 0..warm_grain.width() {
                let delta = ((x * 13 + y * 29) % 7) as u8;
                warm_grain.set(x, y, 225 + delta);
            }
        }
        // 3. Verso with fold shadow along the left edge.
        let mut fold_verso = GrayImage::new(600, 800, 248);
        for y in 0..fold_verso.height() {
            for x in 0..24 {
                fold_verso.set(x, y, (30 + x * 6) as u8);
            }
        }
        // 4. Sol R2 regression 1: 1200x1600 uniform-110 page.
        let uniform_110 = GrayImage::new(1200, 1600, 110);
        // 5. Sol R2 regression 2: 1200x1600 uniform-240 with 40 black columns at left edge.
        let mut left_edge_40 = GrayImage::new(1200, 1600, 240);
        for y in 0..left_edge_40.height() {
            left_edge_40.row_mut(y)[..40].fill(0);
        }
        // 6. Pale reverse-side bleed-through on a spread half (`pale_blank_leaf` route).
        let mut pale_verso = GrayImage::new(600, 800, 244);
        for y in 0..pale_verso.height() {
            for x in 0..16 {
                pale_verso.set(x, y, 140);
            }
        }
        // 7. Normal printed text page (must NOT fail closed or trigger may_fail_closed_blank).
        let printed = printed_text_page(600, 800);

        let cases = [
            ("blank-white", blank_white, 300.0, PageHalf::Full, true),
            ("warm-grain", warm_grain, 300.0, PageHalf::Full, true),
            ("fold-verso", fold_verso, 150.0, PageHalf::Full, true),
            ("uniform-110", uniform_110, 300.0, PageHalf::Full, true),
            (
                "left-edge-40-black-cols",
                left_edge_40,
                300.0,
                PageHalf::Full,
                true,
            ),
            ("pale-verso-half", pale_verso, 300.0, PageHalf::Left, true),
            ("printed-text", printed, 300.0, PageHalf::Full, false),
        ];

        for (label, gray, dpi, half, expect_may_fail_closed) in cases {
            let analysis_level = build_analysis_level(&gray, dpi, ANALYSIS_DPI_CEILING);
            let force_clean_blank = is_blank_scan_candidate(&analysis_level.image, None);
            let policy = resolve_blankness_policy(BlanknessPolicyInput {
                canonical_leaf_source: &gray,
                canonical_routing_dpi: dpi,
                force_clean_blank,
                content_present: !expect_may_fail_closed,
                leaf_manual_override: false,
                options: &options,
                manual_protected_mask: None,
                rendered_picture_mask: None,
                rendered_text_mask: None,
                rendered_trusted_foreground_mask: None,
                preserve_confirmed_photo_tones: false,
                half,
            });
            let may_blank = may_fail_closed_blank(&gray, dpi);
            if policy.fail_closed_blank {
                assert!(
                    may_blank,
                    "fail_closed_blank => may_fail_closed_blank violated for {label}"
                );
            }
            assert_eq!(
                may_blank, expect_may_fail_closed,
                "unexpected may_fail_closed_blank result for {label}"
            );
            if label == "uniform-110" {
                assert!(!is_effectively_blank(&gray, dpi));
                assert!(force_clean_blank);
                assert!(policy.fail_closed_blank);
            }
            if label == "left-edge-40-black-cols" {
                assert!(!is_effectively_blank(&gray, dpi));
                assert!(leaf_interior_is_blank(&gray, dpi));
                assert!(policy.fail_closed_blank);
            }
        }
    }
}
