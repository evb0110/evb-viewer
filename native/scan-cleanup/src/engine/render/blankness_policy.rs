//! Single owner for leaf blankness classification and bilevel-collapse rescue.

use super::*;

pub(super) struct BlanknessPolicyInput<'a> {
    pub canonical_leaf_source: &'a GrayImage,
    pub canonical_routing_dpi: f64,
    pub force_clean_blank: bool,
    pub content_present: bool,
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
        options,
        manual_protected_mask,
        rendered_picture_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        preserve_confirmed_photo_tones,
        half,
    } = input;
    let ink_ownership_mask =
        page_ink_ownership_mask(rendered_text_mask.as_ref(), rendered_picture_mask.as_ref());
    let unowned_ink = ink_ownership_mask
        .as_ref()
        .is_none_or(|mask| mask.count_black() < owned_ink_minimum(mask.width(), mask.height()));
    let pale_tonal_structure =
        !force_clean_blank && has_pale_tonal_structure(canonical_leaf_source);
    let raw_effectively_blank = is_effectively_blank(canonical_leaf_source, canonical_routing_dpi);
    let effectively_blank =
        force_clean_blank || (!pale_tonal_structure && !content_present && raw_effectively_blank);
    // A verso whose only survivor is the fold shadow along the leaf edge is a
    // blank page, and publishing the streak serves nobody. The leaf has to own
    // no text or picture ink and its inset interior must independently remain
    // blank. A pale plate therefore survives even when an edge shadow is also
    // present; only edge-confined unowned residue earns the white page.
    let unowned_edge_residue = !pale_tonal_structure
        && !effectively_blank
        && !content_present
        && unowned_ink
        && leaf_interior_is_blank(canonical_leaf_source, canonical_routing_dpi);
    // A pale reverse-side bleed-through can establish page-scale tonal
    // structure even when the leaf itself has no authored content. Treat that
    // combination as blank only when both ownership masks are below the same
    // minimum and the transformed interior is independently blank. A real
    // faint plate/text block either owns enough pixels or fails the interior
    // blank test, while the fold rail remains safely unowned.
    let pale_blank_leaf = pale_tonal_structure
        && !preserve_confirmed_photo_tones
        && half != PageHalf::Full
        && !content_present
        && unowned_ink
        && rendered_picture_mask
            .as_ref()
            .is_none_or(|mask| mask.count_black() < owned_ink_minimum(mask.width(), mask.height()))
        && leaf_interior_is_blank(canonical_leaf_source, canonical_routing_dpi);
    let fail_closed_blank = force_clean_blank
        || (!pale_tonal_structure
            && !content_present
            && (effectively_blank || unowned_edge_residue))
        || pale_blank_leaf;
    // A sparse false-positive picture mask is common on a blank verso beside
    // a fold shadow. Strict text evidence is the blank-page veto here; normal
    // picture ownership still pins components, while the helper's separate
    // blank-speck branch may remove only isolated sub-glyph marks in the
    // fold corridor.
    let fold_edge_blank_leaf = !content_present
        && rendered_text_mask
            .as_ref()
            .is_none_or(|mask| mask.count_black() < owned_ink_minimum(mask.width(), mask.height()));
    let unowned_fold_edge_blank_leaf = fold_edge_blank_leaf
        && rendered_picture_mask
            .as_ref()
            .is_none_or(|mask| mask.count_black() < owned_ink_minimum(mask.width(), mask.height()));
    // An unowned blank leaf (either no detected content box, or raw pixels
    // that are effectively blank with zero owned text/picture ink) must stay
    // crisp white B&W when binarization cleans its dust specks to zero,
    // instead of falling back to raw gray paper and speckles.
    let manual_content_declared = manual_content_declared(options, half, manual_protected_mask);
    let suppress_bilevel_collapse = effectively_blank
        || (!manual_content_declared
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

pub(super) fn leaf_interior_is_blank(gray: &GrayImage, dpi: f64) -> bool {
    let inset_x = (gray.width() as f64 * LEAF_EDGE_BAND_FRACTION) as usize;
    let inset_y = (gray.height() as f64 * LEAF_EDGE_BAND_FRACTION) as usize;
    let width = gray.width().saturating_sub(inset_x.saturating_mul(2));
    let height = gray.height().saturating_sub(inset_y.saturating_mul(2));
    if width == 0 || height == 0 {
        return false;
    }
    let interior = crop_gray(
        gray,
        Rect::new(inset_x as f64, inset_y as f64, width as f64, height as f64),
    );
    is_effectively_blank(&interior, dpi)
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
    let target = data.len().div_ceil(2).max(1);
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
    let coverage_floor =
        (image.width().saturating_mul(image.height()) as f64 * 0.00002).round() as usize;
    ink <= dpi_floor.max(coverage_floor)
}
