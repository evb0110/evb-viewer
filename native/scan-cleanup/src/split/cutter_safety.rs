//! Source-space cutter safety. Two separate questions are answered here.
//!
//! [`GutterProfile`] is the conservative occupancy reading the split policy
//! uses to classify a sheet and to suggest a kept half: it budgets specks and
//! tolerates acquisition-shaped strokes, because a decision about whether a
//! leaf holds a page body should not hinge on one fleck.
//!
//! [`ProtectedSupport`] is the cutter veto. It projects every protected
//! structure of the actual source onto columns, minus only what is positively
//! owned as acquisition ink, and certifies the real rounded cut and the fold
//! interval it discards. It has no speck budget and no shape exemptions: a
//! cut may never run through a glyph, between the strokes of a word, through
//! a plate or its caption.

use super::{
    column_counts, KeepHalfSuggestion, LeafSide, CROSSING_COLUMN_SHARE, SPLIT_ANALYSIS_DPI,
};
use crate::domain::source_geometry::CutterCertification;
use crate::edge_artifacts::border_artifact_mask_from_binary;
use scan_primitives::{BinaryImage, Component, ComponentMap, GrayImage};

/// A cut keeps this share of the sheet width clear of protected content on
/// both sides.
const SAFE_CUT_CLEARANCE_FRACTION: f64 = 0.01;
/// Leaf occupancy ignores the outer acquisition strip and the seam zone, where
/// scanner edges and binding marks live.
const LEAF_OUTER_STRIP_FRACTION: f64 = 0.05;
const LEAF_SEAM_ZONE_FRACTION: f64 = 0.04;

/// Protected material per column of a sheet, for deciding where, if anywhere,
/// a cut can run without touching it. Unlike the shadow-cleaned plane this
/// keeps solid pictures, which must never be cut, and drops only what cannot
/// be a page's content: specks, tall narrow seam or fold lines, and bars
/// along the top or bottom acquisition edge.
pub(super) struct GutterProfile {
    content: BinaryImage,
    columns: Vec<usize>,
    /// Columns any protected content other than an acquisition mark spans.
    marked_columns: Vec<bool>,
    clean_limit: usize,
    quiet_limit: usize,
    clearance: usize,
    dpi: f64,
}

pub(super) enum GutterProbe {
    /// A cut in a clean run, as far from protected content as the corridor
    /// allows, with each leaf's occupancy outside the seam zone and the leaf
    /// to keep when the other half is empty paper.
    Cut {
        x: f64,
        left_occupied: bool,
        right_occupied: bool,
        keep_half: Option<KeepHalfSuggestion>,
    },
    /// Protected content fills the corridor: one page.
    Crossing,
    /// No cut could be verified, and the content in the way is not decisive.
    Blocked { sparse_content: bool },
}

impl GutterProfile {
    /// The profile of a sheet its cohort expects to be a spread, whose
    /// [`sheet_edge_frame`] says nothing about the gutter.
    pub(super) fn measure_without_frame(binary: &BinaryImage, dpi: f64) -> Self {
        Self::measure(&binary.subtract(&sheet_edge_frame(binary)), dpi)
    }

    pub(super) fn measure(binary: &BinaryImage, dpi: f64) -> Self {
        let width = binary.width() as f64;
        let height = binary.height() as f64;
        let min_area = ((dpi / SPLIT_ANALYSIS_DPI).powi(2) * 6.0).round().max(3.0) as usize;
        let extent = |component: &Component| {
            (
                (component.right - component.left + 1) as f64,
                (component.bottom - component.top + 1) as f64,
            )
        };
        let protected = |component: &Component| {
            let (component_width, component_height) = extent(component);
            let seam_line = component_height >= height * 0.35 && component_width <= width * 0.04;
            let edge_bar = (component.top == 0 || component.bottom + 1 >= binary.height())
                && component_height <= height * 0.08;
            component.area >= min_area && !seam_line && !edge_bar
        };
        let map = ComponentMap::from_binary(binary);
        let content = map.retain(protected);
        let columns = column_counts(&content);
        // A tall, slender stroke is a scanner's acquisition mark; a folio or
        // a marginal note is never that tall.
        let mut marked_columns = vec![false; binary.width()];
        for component in map.components().iter().filter(|component| {
            let (component_width, component_height) = extent(component);
            protected(component)
                && !(component_height >= height * 0.08 && component_width * 4.0 <= component_height)
        }) {
            marked_columns[component.left..=component.right].fill(true);
        }
        Self {
            marked_columns,
            clean_limit: (height * 0.002).round().max(1.0) as usize,
            quiet_limit: (height * 0.012).ceil() as usize,
            clearance: (width * SAFE_CUT_CLEARANCE_FRACTION).round().max(4.0) as usize,
            content,
            columns,
            dpi,
        }
    }

    pub(super) fn width(&self) -> usize {
        self.content.width()
    }

    /// The cut nearest `expected` inside `[low, high]` that keeps the
    /// clearance from every protected column. Each clean run is a maximal run
    /// of columns at most `clean_limit` deep; `end` is exclusive, so content
    /// sits at `start - 1` and at `end`.
    fn safe_cut(&self, low: f64, high: f64, expected: f64) -> Option<f64> {
        let clearance = self.clearance as f64;
        let mut best: Option<f64> = None;
        let mut start = None;
        for x in 0..=self.columns.len() {
            let clean = x < self.columns.len() && self.columns[x] <= self.clean_limit;
            match (clean, start) {
                (true, None) => start = Some(x),
                (false, Some(run_start)) => {
                    start = None;
                    // A run touching the raster edge has no content on that
                    // side to keep clear of.
                    let first = if run_start == 0 {
                        0.0
                    } else {
                        run_start as f64 + clearance
                    };
                    let last = if x == self.columns.len() {
                        x as f64
                    } else {
                        x as f64 - clearance
                    };
                    let (from, to) = (first.max(low), last.min(high));
                    if from <= to {
                        let cut = expected.clamp(from, to);
                        if best.is_none_or(|current| {
                            (cut - expected).abs() < (current - expected).abs()
                        }) {
                            best = Some(cut);
                        }
                    }
                }
                _ => {}
            }
        }
        best
    }

    /// No protected column between `left` and `right`.
    pub(super) fn clean(&self, left: f64, right: f64) -> bool {
        let left = left.max(0.0).floor() as usize;
        let right = (right.ceil() as usize).min(self.width());
        self.columns[left.min(right)..right]
            .iter()
            .all(|&count| count <= self.clean_limit)
    }

    fn occupied(&self, left: f64, right: f64) -> bool {
        let left = left.max(0.0).round() as usize;
        let right = (right.round() as usize).min(self.width());
        if left >= right {
            return false;
        }
        let ink = self.columns[left..right].iter().sum::<usize>();
        let area = (right - left) * self.content.height();
        let speck_budget = (16.0 * (self.dpi / SPLIT_ANALYSIS_DPI).powi(2)).round() as usize;
        ink > speck_budget.max((area as f64 * 0.0002).round() as usize)
    }

    pub(super) fn probe(&self, low: f64, high: f64, expected: f64) -> GutterProbe {
        let width = self.width() as f64;
        if let Some(x) = self.safe_cut(low, high, expected) {
            let outer = width * LEAF_OUTER_STRIP_FRACTION;
            let seam = width * LEAF_SEAM_ZONE_FRACTION;
            let left_occupied = self.occupied(outer, x - seam);
            let right_occupied = self.occupied(x + seam, width - outer);
            // The inset occupancy finds page bodies; the half a suggestion
            // discards goes whole, outer margin included, so a folio or a
            // marginal note anywhere in it withholds the suggestion. Sparse
            // ink never makes one either.
            let unmarked = |from: f64, to: f64| {
                let from = (from.max(0.0).floor() as usize).min(self.marked_columns.len());
                let to = (to.ceil() as usize).clamp(from, self.marked_columns.len());
                !self.marked_columns[from..to].contains(&true)
            };
            let side = match (left_occupied, right_occupied) {
                (true, false) if unmarked(x, width) => Some(LeafSide::Left),
                (false, true) if unmarked(0.0, x) => Some(LeafSide::Right),
                _ => None,
            };
            return GutterProbe::Cut {
                x,
                left_occupied,
                right_occupied,
                keep_half: side.map(|side| KeepHalfSuggestion {
                    side,
                    cutter_ratio: x / width.max(1.0),
                }),
            };
        }
        let from = low.max(0.0).floor() as usize;
        let to = (high.ceil() as usize).min(self.width());
        let corridor = &self.columns[from.min(to)..to];
        let inked = corridor
            .iter()
            .filter(|&&count| count > self.quiet_limit)
            .count();
        if !corridor.is_empty() && inked as f64 >= corridor.len() as f64 * CROSSING_COLUMN_SHARE {
            GutterProbe::Crossing
        } else {
            GutterProbe::Blocked {
                sparse_content: corridor.iter().any(|&count| count > self.clean_limit),
            }
        }
    }
}

/// Largest component extent used as evidence of a compact glyph.
const MAX_COMPACT_GLYPH_MM: f64 = 10.0;
/// Search half-width of a local repair, as a share of the sheet width.
pub(crate) const LOCAL_REPAIR_REACH_FRACTION: f64 = 0.075;
/// The central band a local repair may move a cut within.
pub(crate) const LOCAL_REPAIR_DOMAIN: (f64, f64) = (0.28, 0.72);

/// A printed stroke must stand out both from nearby paper and from
/// the shadow in its own column. The shadow itself is continuous down the page.
pub(crate) fn fold_ink(
    raw: &GrayImage,
    local: &BinaryImage,
    range: std::ops::Range<usize>,
) -> BinaryImage {
    let mut ink = BinaryImage::new(raw.width(), raw.height());
    for (x, profile) in range.clone().zip(super::gutter_column_profiles(raw, range)) {
        for y in 0..raw.height() {
            if local.get(x, y) && f64::from(raw.get(x, y)) < profile.bright - 12.0 {
                ink.set(x, y, true);
            }
        }
    }
    ink
}

/// Adds tonal shadow support inside a measured fold. A repeatable, gradual
/// cross-fold luminance profile is evidence of paper shading. Darker taps
/// that depart from that profile remain available to protect authored ink.
pub(crate) fn own_tonal_fold(
    owned: &mut BinaryImage,
    raw: &GrayImage,
    (left, right): (usize, usize),
    dpi: f64,
) {
    let profile: Vec<f64> = super::gutter_column_profiles(raw, left..right)
        .into_iter()
        .map(|column| column.bright)
        .collect();
    let mut paper = profile.clone();
    let slope = (12.0 * SPLIT_ANALYSIS_DPI / dpi.max(1.0)).clamp(6.0, 24.0);
    // Sharp dips in the bright profile are potential print. Bridge them
    // from both sides with the steepest slope allowed for gradual shading.
    for x in 1..paper.len() {
        paper[x] = paper[x].max(paper[x - 1] - slope);
    }
    for x in (1..paper.len()).rev() {
        paper[x - 1] = paper[x - 1].max(paper[x] - slope);
    }
    let Some((base, &trough)) = paper
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
    else {
        return;
    };
    let gradual = |from: usize, to: usize, direction: f64| {
        profile[from..=to]
            .windows(2)
            .filter(|pair| (2.0..=slope).contains(&((pair[1] - pair[0]) * direction)))
            .take(3)
            .count()
            == 3
    };
    if trough < 64.0 || !gradual(0, base, -1.0) || !gradual(base, paper.len() - 1, 1.0) {
        return;
    }
    for (offset, &expected) in paper.iter().enumerate() {
        let x = left + offset;
        for y in 0..raw.height() {
            let value = f64::from(raw.get(x, y));
            if (value - expected).abs() <= 12.0 {
                owned.set(x, y, true);
            }
        }
    }
}

/// The scanner's own edge on a scan placed on a slightly larger page: one
/// connected part that runs at least half the sheet and lies mostly in its
/// outer fortieth, wherever in that strip it starts. Only its pixels in the
/// strip belong to it, so whatever it touches further in stays protected.
fn sheet_edge_frame(binary: &BinaryImage) -> BinaryImage {
    let (width, height) = (binary.width(), binary.height());
    let (zone_x, zone_y) = (width.div_ceil(40), height.div_ceil(40));
    let in_strip = |image: &BinaryImage| image.clip_to_border_bands(zone_x, zone_x, zone_y, zone_y);
    let map = ComponentMap::from_binary(binary);
    let strip_pixels = map.mask_counts_by_component(&in_strip(binary));
    in_strip(&map.retain(|component| {
        ((component.right + 1 - component.left) * 2 >= width
            || (component.bottom + 1 - component.top) * 2 >= height)
            && strip_pixels[component.label as usize] * 2 > component.area
    }))
}

/// Evidence for the cutter when the first pass is blocked by a scanner frame.
/// On a sheet a strong cohort expects to be a spread, the frame includes its
/// [`sheet_edge_frame`].
pub(crate) fn scanner_frame_support(
    raw: &GrayImage,
    binary: &BinaryImage,
    expected_spread: bool,
) -> BinaryImage {
    let mut frame = border_artifact_mask_from_binary(raw, binary);
    if expected_spread {
        frame = frame.or(&sheet_edge_frame(binary));
    }
    if frame.count_black() == 0 {
        return frame;
    }
    // A vertical part of the backing can start at the physical head or tail
    // inside the raster surround. Peel off the edge strip before labelling it,
    // so a horizontal connection does not make the whole frame one object.
    let interior = binary.subtract(&frame);
    let (width, height) = (interior.width(), interior.height());
    let edge_zone = height.div_ceil(24);
    let backing = ComponentMap::from_binary(&interior).retain(|component| {
        let thickness = component.right + 1 - component.left;
        let length = component.bottom + 1 - component.top;
        (component.top < edge_zone || component.bottom + edge_zone >= height)
            && thickness * 12 <= width
            && length * 3 >= height
            && length >= thickness * 5
            && component.area * 2 >= length * thickness
    });
    frame.or(&backing)
}

/// Protected source support projected onto columns of the analysis plane.
pub(crate) struct ProtectedSupport {
    blocked: Vec<bool>,
    preferred_padding: usize,
    minimum_padding: usize,
}

/// The inputs a page's protected support is measured from, all on one
/// upright analysis grid.
pub(crate) struct SupportInput<'a> {
    /// Ink of the layout plane at its global threshold.
    pub binary: &'a BinaryImage,
    /// Ink against local paper, which keeps faint strokes.
    pub faint: &'a BinaryImage,
    /// Positively owned acquisition marks.
    pub owned: Option<&'a BinaryImage>,
    pub dpi: f64,
    pub x_height_px: Option<f64>,
}

/// A certified cut, in analysis columns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CertifiedCut {
    pub x: f64,
    pub certification: CutterCertification,
}

impl ProtectedSupport {
    pub(crate) fn measure(input: SupportInput<'_>) -> Self {
        let SupportInput {
            binary,
            faint,
            owned,
            dpi,
            x_height_px,
        } = input;
        let (width, height) = (binary.width(), binary.height());
        let px_per_mm = dpi.max(1.0) / 25.4;
        let x_height = x_height_px
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(2.0 * px_per_mm);
        let glyph_limit = MAX_COMPACT_GLYPH_MM * px_per_mm;
        let compact = |component: &Component| {
            ((component.right + 1 - component.left) as f64) <= glyph_limit
                && ((component.bottom + 1 - component.top) as f64) <= glyph_limit
        };
        let faint_glyphs = ComponentMap::from_binary(faint).retain(compact);
        let mut support = binary.or(&faint_glyphs);
        if let Some(owned) = owned {
            support = support.subtract(owned);
        }
        let map = ComponentMap::from_binary(&support);
        let speck_area = ((dpi / SPLIT_ANALYSIS_DPI).powi(2) * 2.0).round().max(2.0) as usize;
        let glyph_floor = (x_height * 0.3).max(2.0);
        let glyph_sized = |component: &Component| {
            ((component.bottom + 1 - component.top) as f64) >= glyph_floor
                || ((component.right + 1 - component.left) as f64) >= glyph_floor
                || component.area > speck_area
        };
        // A nearby compact glyph can corroborate tiny punctuation or accents.
        // Large structures protect their own extent without qualifying nearby specks.
        let reach = (x_height * 2.0).ceil() as usize;
        let glyphs: Vec<&Component> = map
            .components()
            .iter()
            .filter(|component| compact(component) && glyph_sized(component))
            .collect();
        let max_glyph_span = glyphs
            .iter()
            .map(|glyph| (glyph.right - glyph.left).max(glyph.bottom - glyph.top))
            .max()
            .unwrap_or(0);
        let cell = reach
            .max(max_glyph_span)
            .max(width / 128)
            .max(height / 128)
            .max(1);
        let grid_cols = width.div_ceil(cell).max(1);
        let grid_rows = height.div_ceil(cell).max(1);
        let grid_cells = grid_cols * grid_rows;
        let mut cell_offsets = vec![0usize; grid_cells + 1];
        for glyph in &glyphs {
            let cell_index = (glyph.top / cell) * grid_cols + (glyph.left / cell);
            cell_offsets[cell_index + 1] += 1;
        }
        for i in 1..cell_offsets.len() {
            cell_offsets[i] += cell_offsets[i - 1];
        }
        let mut cell_cursor = cell_offsets[..grid_cells].to_vec();
        let mut cell_glyphs = vec![0usize; glyphs.len()];
        for (glyph_index, glyph) in glyphs.iter().enumerate() {
            let cell_index = (glyph.top / cell) * grid_cols + (glyph.left / cell);
            cell_glyphs[cell_cursor[cell_index]] = glyph_index;
            cell_cursor[cell_index] += 1;
        }
        let glyph_pad = max_glyph_span.saturating_add(reach);
        let mut blocked = vec![false; width];
        let mut block = |left: usize, right: usize| {
            for flag in &mut blocked[left.min(width)..(right + 1).min(width)] {
                *flag = true;
            }
        };
        let mut kept = vec![false; map.components().len() + 1];
        for component in map.components() {
            let protected = glyph_sized(component)
                || (!glyphs.is_empty() && {
                    let gx_min =
                        (component.left.saturating_sub(glyph_pad) / cell).min(grid_cols - 1);
                    let gx_max = (component.right.saturating_add(reach) / cell).min(grid_cols - 1);
                    let gy_min =
                        (component.top.saturating_sub(glyph_pad) / cell).min(grid_rows - 1);
                    let gy_max = (component.bottom.saturating_add(reach) / cell).min(grid_rows - 1);
                    'grid: {
                        for gy in gy_min..=gy_max {
                            let row_base = gy * grid_cols;
                            for gx in gx_min..=gx_max {
                                let cell_index = row_base + gx;
                                for &glyph_index in &cell_glyphs
                                    [cell_offsets[cell_index]..cell_offsets[cell_index + 1]]
                                {
                                    let glyph = glyphs[glyph_index];
                                    if glyph.bottom + reach >= component.top
                                        && glyph.top <= component.bottom + reach
                                        && glyph.right + reach >= component.left
                                        && glyph.left <= component.right + reach
                                    {
                                        break 'grid true;
                                    }
                                }
                            }
                        }
                        false
                    }
                });
            if protected {
                // The bounding interval closes a glyph's interior holes.
                block(component.left, component.right);
                kept[component.label as usize] = true;
            }
        }
        // Word continuations: the narrow gaps between strokes of one row.
        // Traverse stored runs directly in ascending column order per row instead
        // of querying `label_at` on every pixel.
        let word_gap = (x_height * 0.45).ceil().max(2.0) as usize;
        let mut current_row = usize::MAX;
        let mut previous_end: Option<usize> = None;
        map.for_each_run(|y, start, end, label| {
            if !kept[label as usize] {
                return;
            }
            if y != current_row {
                current_row = y;
                previous_end = None;
            }
            if let Some(last) = previous_end {
                if start > last + 1
                    && start - last <= word_gap
                    && !owned.is_some_and(|m| (last + 1..start).all(|x| m.get(x, y)))
                {
                    block(last, start);
                }
            }
            previous_end = Some(end - 1);
        });
        Self {
            blocked,
            preferred_padding: px_per_mm.ceil().max(2.0) as usize,
            minimum_padding: (0.5 * px_per_mm).ceil().max(2.0) as usize,
        }
    }

    /// No protected column in `[from, to]`.
    pub(crate) fn clean(&self, from: usize, to: usize) -> bool {
        let to = to.min(self.blocked.len().saturating_sub(1));
        from > to || !self.blocked[from..=to].iter().any(|&flag| flag)
    }

    /// Distance from `x` to the nearest protected column, capped at `cap`.
    fn clearance(&self, x: usize, cap: usize) -> usize {
        (0..=cap)
            .find(|&distance| {
                x.checked_sub(distance)
                    .is_some_and(|column| self.blocked.get(column).copied().unwrap_or(false))
                    || self.blocked.get(x + distance).copied().unwrap_or(false)
            })
            .unwrap_or(cap + 1)
    }

    /// Checks the cut with one column of rounding allowance.
    pub(crate) fn cut_clear(&self, cut: f64) -> bool {
        self.clean(
            (cut.floor() as usize).saturating_sub(1),
            cut.ceil() as usize + 1,
        )
    }

    /// Certifies the rounded cut and the fold interval it discards, both
    /// with one column of rounding allowance, then repairs an unsafe cut to
    /// the nearest certified column of `corridor`. `expected` breaks ties.
    pub(crate) fn certify(
        &self,
        cut: f64,
        fold: (f64, f64),
        corridor: (f64, f64),
        expected: f64,
    ) -> Option<CertifiedCut> {
        let column = |value: f64| value.max(0.0) as usize;
        if self.cut_clear(cut) {
            let fold_clean = self.clean(
                column(fold.0.min(cut).floor()).saturating_sub(1),
                column(fold.1.max(cut).ceil()) + 1,
            );
            return Some(CertifiedCut {
                x: cut,
                certification: if fold_clean || fold.1 - fold.0 <= 0.5 {
                    CutterCertification::Kept
                } else {
                    CutterCertification::FoldCollapsed
                },
            });
        }
        self.repair(corridor, cut, expected).map(|x| CertifiedCut {
            x,
            certification: CutterCertification::Repaired,
        })
    }

    /// The nearest safe column inside `corridor`, trying 1 mm of clear paper
    /// on each side before accepting a narrower gutter.
    fn repair(&self, (low, high): (f64, f64), original: f64, expected: f64) -> Option<f64> {
        let width = self.blocked.len();
        if width == 0 {
            return None;
        }
        let low = low.ceil().max(1.0) as usize;
        let high = (high.floor().max(0.0) as usize).min(width - 1);
        let cap = self.preferred_padding * 8;
        let nearest = |padding: usize| {
            (low..=high)
                .filter(|&x| self.clean(x.saturating_sub(padding), x + padding))
                .map(|x| {
                    let position = x as f64;
                    (
                        (position - original).abs(),
                        std::cmp::Reverse(self.clearance(x, cap)),
                        (position - expected).abs(),
                        x,
                    )
                })
                .min_by(|a, b| {
                    a.0.total_cmp(&b.0)
                        .then(a.1.cmp(&b.1))
                        .then(a.2.total_cmp(&b.2))
                        .then(a.3.cmp(&b.3))
                })
                .map(|candidate| candidate.3 as f64)
        };
        nearest(self.preferred_padding).or_else(|| nearest(self.minimum_padding))
    }
}

#[cfg(test)]
#[path = "cutter_safety_tests.rs"]
mod tests;
