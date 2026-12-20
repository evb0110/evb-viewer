//! Source-space ownership of vertical acquisition tracks: binding rails with
//! their head and tail flares, and outer scan or leaf-edge lines and dashes.
//!
//! The analysis reads the raw upright analysis plane before deskew, tone
//! changes, cropping or splitting, so a rail crossing a cutter is one track
//! with one ownership decision. The split detector's provisional spine,
//! whitespace and declared geometry are search hints only. A track is owned
//! only with physical corroboration, and authored geometry vetoes it first:
//! transverse branches, boxes, adjacent tone and any glyph near the envelope.
//! The verdict is a few narrow ribbons in the bounded wire record; every
//! consumer rasterizes the same decoded ribbons.

use crate::domain::source_geometry::{
    encode_ribbon, quantize_left, quantize_right, quantize_row, rasterize_ribbons,
    ribbon_columns_at, Knot, OwnershipRibbon, MAX_OWNERSHIP_RIBBONS, MAX_RIBBON_KNOTS,
};
use crate::edge_artifacts::padded_bilevel_sheet_bounds_and_bars;
use scan_primitives::{
    morphology::{close, reconstruct_binary},
    BinaryImage, ComponentMap, GrayImage, RgbImage,
};

const PAPER_TILE_MM: f64 = 6.0;
const PAPER_PERCENTILE: usize = 90;
const SEED_CONTRAST: f64 = 35.0;
const HARD_INK_SEED: u8 = 64;
const GROW_CONTRAST: f64 = 14.0;
const SHOULDER_CONTRAST: f64 = 8.0;
/// An isolated appendage as dark as the trunk can be a printed mark.
/// Lighter edge coverage is a shoulder of the acquisition stroke.
const APPENDAGE_CORE_TOLERANCE: u8 = 24;
const BINDING_CORRIDOR_MM: f64 = 8.0;
const BINDING_CORRIDOR_FRACTION: f64 = 0.035;
const OUTER_CORRIDOR_MM: f64 = 8.0;
/// A solid bilevel binding band, or a bundle of parallel leaf-edge strokes,
/// runs past the 3 mm starting value along its whole height; 5 mm keeps outer
/// edge bundles one track, while a certified book-binding gutter shadow can
/// span up to 10 mm.
const MAX_TRUNK_RUN_MM: f64 = 5.0;
const MAX_BINDING_RUN_MM: f64 = 10.0;
/// Parallel strokes of one acquisition edge closer than this are one bundle.
const BUNDLE_GAP_MM: f64 = 1.0;
const LINK_RESIDUAL_MM: f64 = 0.6;
const MAX_SLOPE: f64 = 0.08;
const MAX_GAP_MM: f64 = 4.0;
const FIT_BIN_MM: f64 = 3.0;
const BINDING_MIN_SPAN_MM: f64 = 15.0;
const BINDING_MIN_SPAN_FRACTION: f64 = 0.10;
const SEAM_SPAN_FRACTION: f64 = 0.35;
const OUTER_MIN_SPAN_FRACTION: f64 = 0.25;
const MIN_HIT_SHARE: f64 = 0.65;
const MIN_CLEAR_SHARE: f64 = 0.80;
const CLEARANCE_MM: f64 = 1.0;
const CONTACT_MM: f64 = 3.0;
const FLARE_ZONE_FRACTION: f64 = 0.10;
const FLARE_LATERAL_MM: f64 = 8.0;
const COLLINEAR_MM: f64 = 0.8;
const BRANCH_MM: f64 = 2.0;
const CORNER_GAP_MM: f64 = 0.5;
const TONE_STRIP_SHARE: f64 = 0.60;
const TONE_RUN_MM: f64 = 4.0;
const TONED_TRACK_SHARE: f64 = 0.25;
const MIN_RIBBON_MM: f64 = 3.0;
/// A ribbon piece may be as short as a detached cap.
const MIN_RIBBON_PIECE_MM: f64 = 1.0;
const DEFAULT_X_HEIGHT_MM: f64 = 2.0;
/// The shortest piece of a dash chain, absolutely and in x-heights.
const MIN_DASH_MM: f64 = 4.0;
const DASH_X_HEIGHTS: f64 = 2.5;
/// Outer-edge punch-hole and fused comb-binding corridor limits.
const OUTER_PUNCH_CORRIDOR_MM: f64 = 13.0;
const OUTER_FUSED_BAND_MAX_MM: f64 = 15.0;
const PUNCH_MIN_WIDTH_MM: f64 = 1.8;
const PUNCH_MAX_WIDTH_MM: f64 = 10.0;
const PUNCH_MIN_HEIGHT_MM: f64 = 2.5;
const PUNCH_MAX_HEIGHT_MM: f64 = 14.0;
const PUNCH_MIN_PITCH_MM: f64 = 5.0;
const PUNCH_MAX_PITCH_MM: f64 = 45.0;
const PUNCH_MIN_COUNT: usize = 4;
const PUNCH_ALIGN_TOLERANCE_MM: f64 = 2.5;
const PUNCH_INBOARD_CLEARANCE_MM: f64 = 2.0;
const PUNCH_TEXTUAL_REACH_MM: f64 = 4.0;
const FUSED_BAND_MIN_SPAN_FRACTION: f64 = 0.55;
const FUSED_BAND_MIN_P90_MM: f64 = 2.5;
const FUSED_BAND_MIN_MODULATION_MM: f64 = 1.5;
const FUSED_BAND_EDGE_ATTACH_MM: f64 = 5.5;
const FUSED_BAND_MAX_GAP_MM: f64 = 12.0;
const FUSED_BAND_INBOARD_CLEARANCE_MM: f64 = 2.5;
const PADDED_EDGE_MIN_SPAN_FRACTION: f64 = 0.06;
/// Maximum vertical white gap bridged inside one ribbon for explicitly chained
/// outer dash/punch tracks. `fit_knots` still verifies every bridged row
/// against authored and chromatic ink.
const MAX_CHAINED_RIBBON_GAP_MM: f64 = 65.0;

/// Paper luminance from the 90th percentile of fixed tiles, interpolated
/// between tile centres.
pub(crate) struct PaperField {
    tile: usize,
    columns: usize,
    rows: usize,
    values: Vec<f64>,
    sheet_paper: f64,
}

impl PaperField {
    fn measure(raw: &GrayImage, dpi: f64) -> Self {
        let tile = (PAPER_TILE_MM * dpi / 25.4).round().max(8.0) as usize;
        let columns = raw.width().div_ceil(tile).max(1);
        let rows = raw.height().div_ceil(tile).max(1);
        let mut values = Vec::with_capacity(columns * rows);
        for tile_y in 0..rows {
            for tile_x in 0..columns {
                let mut histogram = [0u32; 256];
                let mut count = 0u32;
                for y in tile_y * tile..((tile_y + 1) * tile).min(raw.height()) {
                    let row = raw.row(y);
                    for &value in &row[tile_x * tile..((tile_x + 1) * tile).min(raw.width())] {
                        histogram[usize::from(value)] += 1;
                        count += 1;
                    }
                }
                let target = (count as usize * PAPER_PERCENTILE).div_ceil(100) as u32;
                let mut seen = 0;
                let mut level = 255;
                for (value, &frequency) in histogram.iter().enumerate() {
                    seen += frequency;
                    if seen >= target.max(1) {
                        level = value;
                        break;
                    }
                }
                values.push(level as f64);
            }
        }
        let mut paper_tiles: Vec<f64> = values
            .iter()
            .copied()
            .filter(|&v| (180.0..=251.0).contains(&v))
            .collect();
        let sheet_paper = if !paper_tiles.is_empty() && paper_tiles.len() * 10 >= values.len() {
            paper_tiles.sort_by(|a, b| a.total_cmp(b));
            paper_tiles[paper_tiles.len() / 2]
        } else {
            255.0
        };
        Self {
            tile,
            columns,
            rows,
            values,
            sheet_paper,
        }
    }

    pub(crate) fn at(&self, x: usize, y: usize) -> f64 {
        let position = |coordinate: usize, count: usize| {
            let centre = (coordinate as f64 + 0.5) / self.tile as f64 - 0.5;
            let clamped = centre.clamp(0.0, (count - 1) as f64);
            let low = clamped.floor() as usize;
            let high = (low + 1).min(count - 1);
            (low, high, clamped - low as f64)
        };
        let (x0, x1, fx) = position(x, self.columns);
        let (y0, y1, fy) = position(y, self.rows);
        let value = |column: usize, row: usize| self.values[row * self.columns + column];
        let top = value(x0, y0) * (1.0 - fx) + value(x1, y0) * fx;
        let bottom = value(x0, y1) * (1.0 - fx) + value(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    }
}

/// Ink measured against local paper: hard seeds grown through connected
/// pixels that are still clearly darker than their paper.
pub(crate) struct LocalInk {
    pub(crate) paper: PaperField,
    pub(crate) ink: BinaryImage,
    /// The same ink with horizontal gaps below a millimetre bridged, so the
    /// parallel strokes of one binding band or leaf edge track as one run.
    /// Authored-geometry tests keep the original connectivity.
    bundled: BinaryImage,
}

pub(crate) fn local_ink(raw: &GrayImage, dpi: f64) -> LocalInk {
    let paper = PaperField::measure(raw, dpi);
    let (width, height) = (raw.width(), raw.height());
    let mut x_lut = Vec::with_capacity(width);
    for x in 0..width {
        let centre = (x as f64 + 0.5) / paper.tile as f64 - 0.5;
        let clamped = centre.clamp(0.0, (paper.columns - 1) as f64);
        let low = clamped.floor() as usize;
        let high = (low + 1).min(paper.columns - 1);
        x_lut.push((low, high, clamped - low as f64));
    }
    let wpl = width.div_ceil(32);
    let mut seed_buf = vec![0u32; height * wpl];
    let sheet_paper = paper.sheet_paper;
    let grow = BinaryImage::from_row_words(width, height, |y, g_row| {
        let centre_y = (y as f64 + 0.5) / paper.tile as f64 - 0.5;
        let clamped_y = centre_y.clamp(0.0, (paper.rows - 1) as f64);
        let y0 = clamped_y.floor() as usize;
        let y1 = (y0 + 1).min(paper.rows - 1);
        let fy = clamped_y - y0 as f64;
        let row0 = &paper.values[y0 * paper.columns..(y0 + 1) * paper.columns];
        let row1 = &paper.values[y1 * paper.columns..(y1 + 1) * paper.columns];
        let src_row = raw.row(y);
        let s_row = &mut seed_buf[y * wpl..(y + 1) * wpl];
        for wx in 0..wpl {
            let x_base = wx * 32;
            let x_end = (x_base + 32).min(width);
            let mut gw = 0u32;
            let mut sw = 0u32;
            for x in x_base..x_end {
                let (x0, x1, fx) = x_lut[x];
                let top = row0[x0] * (1.0 - fx) + row0[x1] * fx;
                let bot = row1[x0] * (1.0 - fx) + row1[x1] * fx;
                let p = (top * (1.0 - fy) + bot * fy).min(sheet_paper);
                let value = src_row[x];
                let v = f64::from(value);
                if v <= p - GROW_CONTRAST {
                    let bit = 1u32 << (31 - (x - x_base));
                    gw |= bit;
                    if value <= HARD_INK_SEED || v <= p - SEED_CONTRAST {
                        sw |= bit;
                    }
                }
            }
            g_row[wx] = gw;
            s_row[wx] = sw;
        }
    });
    let seed = BinaryImage::from_row_words(width, height, |y, s_row| {
        s_row.copy_from_slice(&seed_buf[y * wpl..(y + 1) * wpl]);
    });
    let ink = reconstruct_binary(&seed, &grow);
    let radius = ((BUNDLE_GAP_MM * dpi / 25.4) / 2.0).round().max(1.0) as usize;
    let bundled = close(&ink, radius, 0);
    LocalInk {
        paper,
        ink,
        bundled,
    }
}

/// Where the track search looks, and what may not be owned.
pub(crate) struct TrackSearch<'a> {
    pub raw: &'a GrayImage,
    pub color: Option<&'a RgbImage>,
    pub ink: &'a LocalInk,
    pub dpi: f64,
    /// Candidate binding axes in analysis pixels: provisional spine,
    /// whitespace or declared middle.
    pub binding_hints: &'a [f64],
    /// The page's spread classification rests on an independently
    /// supported seam, which corroborates a long displaced track along it.
    pub seam_supported: bool,
    /// Outer physical sides `[left, right]` this page may own marks on.
    pub outer_sides: [bool; 2],
    pub manual_protected: Option<&'a BinaryImage>,
    pub x_height_px: Option<f64>,
}

/// Page-relative chromaticity model for protecting colored rules/annotations
/// without falsely treating warm/aged parchment paper and its gutter shadows
/// as chromatic ink.
pub(crate) struct PaperColorModel {
    paper: [f64; 3],
    direction: [f64; 3],
    direction_len_sq: f64,
    paper_chroma: [f64; 3],
    paper_tint: f64,
}

impl PaperColorModel {
    pub(crate) fn estimate(raw: &GrayImage, color: &RgbImage) -> Self {
        let (width, height) = (
            raw.width().min(color.width()),
            raw.height().min(color.height()),
        );
        let mut luma_hist = [0u32; 256];
        let mut total = 0u64;
        for y in (0..height).step_by(2) {
            let row = raw.row(y);
            for x in (0..width).step_by(2) {
                luma_hist[usize::from(row[x])] += 1;
                total += 1;
            }
        }
        let percentile = |hist: &[u32; 256], count: u64, num: u64, den: u64| -> u8 {
            if count == 0 {
                return 0;
            }
            let target = (count * num) / den.max(1);
            let mut acc = 0u64;
            for (v, &c) in hist.iter().enumerate() {
                acc += u64::from(c);
                if acc >= target {
                    return v as u8;
                }
            }
            255
        };
        let bright_cutoff = percentile(&luma_hist, total, 70, 100);
        let dark_cutoff = percentile(&luma_hist, total, 5, 100);
        let mut bright_ch = [[0u32; 256]; 3];
        let mut bright_count = 0u64;
        let mut dark_ch = [[0u32; 256]; 3];
        let mut dark_count = 0u64;
        let collect_dark = bright_cutoff.saturating_sub(dark_cutoff) >= 32;
        for y in (0..height).step_by(2) {
            let row = raw.row(y);
            for x in (0..width).step_by(2) {
                let luma = row[x];
                if luma >= bright_cutoff {
                    let [r, g, b] = color.get(x, y);
                    bright_ch[0][usize::from(r)] += 1;
                    bright_ch[1][usize::from(g)] += 1;
                    bright_ch[2][usize::from(b)] += 1;
                    bright_count += 1;
                } else if collect_dark && luma <= dark_cutoff {
                    let [r, g, b] = color.get(x, y);
                    dark_ch[0][usize::from(r)] += 1;
                    dark_ch[1][usize::from(g)] += 1;
                    dark_ch[2][usize::from(b)] += 1;
                    dark_count += 1;
                }
            }
        }
        let paper = if bright_count > 0 {
            [
                f64::from(percentile(&bright_ch[0], bright_count, 1, 2)),
                f64::from(percentile(&bright_ch[1], bright_count, 1, 2)),
                f64::from(percentile(&bright_ch[2], bright_count, 1, 2)),
            ]
        } else {
            [255.0; 3]
        };
        let dark = if dark_count >= 16 {
            [
                f64::from(percentile(&dark_ch[0], dark_count, 1, 2)),
                f64::from(percentile(&dark_ch[1], dark_count, 1, 2)),
                f64::from(percentile(&dark_ch[2], dark_count, 1, 2)),
            ]
        } else {
            [0.0; 3]
        };
        let direction = [dark[0] - paper[0], dark[1] - paper[1], dark[2] - paper[2]];
        let direction_len_sq =
            direction[0] * direction[0] + direction[1] * direction[1] + direction[2] * direction[2];
        let paper_mean = (paper[0] + paper[1] + paper[2]) / 3.0;
        let paper_chroma = [
            paper[0] - paper_mean,
            paper[1] - paper_mean,
            paper[2] - paper_mean,
        ];
        let paper_tint = (paper_chroma[0] * paper_chroma[0]
            + paper_chroma[1] * paper_chroma[1]
            + paper_chroma[2] * paper_chroma[2])
            .sqrt();
        Self {
            paper,
            direction,
            direction_len_sq,
            paper_chroma,
            paper_tint,
        }
    }

    pub(crate) fn is_chromatic(&self, pixel: [u8; 3]) -> bool {
        if !is_raw_chromatic(pixel) {
            return false;
        }
        // On white or near-neutral paper, raw chromaticity already separates
        // colored rules from neutral shadows.
        if self.paper_tint < 8.0 {
            return true;
        }
        let p = [
            f64::from(pixel[0]),
            f64::from(pixel[1]),
            f64::from(pixel[2]),
        ];
        if self.direction_len_sq > 1.0 {
            let off = [
                p[0] - self.paper[0],
                p[1] - self.paper[1],
                p[2] - self.paper[2],
            ];
            let proj = (off[0] * self.direction[0]
                + off[1] * self.direction[1]
                + off[2] * self.direction[2])
                / self.direction_len_sq;
            if (-0.15..=1.20).contains(&proj) {
                let rx = off[0] - proj * self.direction[0];
                let ry = off[1] - proj * self.direction[1];
                let rz = off[2] - proj * self.direction[2];
                if rx * rx + ry * ry + rz * rz <= 24.0 * 24.0 {
                    return false;
                }
            }
        }
        // Aged/warm paper shadows deepen along the sheet's own paper hue while
        // genuine colored rules (red rubrics, blue/green rules) deviate in hue
        // or carry much stronger chroma than paper shading.
        let mean = (p[0] + p[1] + p[2]) / 3.0;
        let c = [p[0] - mean, p[1] - mean, p[2] - mean];
        let tint = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt();
        if tint > f64::EPSILON {
            let cos = (c[0] * self.paper_chroma[0]
                + c[1] * self.paper_chroma[1]
                + c[2] * self.paper_chroma[2])
                / (tint * self.paper_tint);
            if cos >= 0.92 && tint <= self.paper_tint * 2.2 {
                return false;
            }
        }
        true
    }
}

fn is_raw_chromatic([r, g, b]: [u8; 3]) -> bool {
    let high = r.max(g).max(b);
    let chroma = high - r.min(g).min(b);
    // Ignore small channel differences from warm paper or the scanner.
    chroma >= 24 && u16::from(chroma) * 5 >= u16::from(high)
}

fn has_seed_ink(search: &TrackSearch<'_>, y: usize, from: usize, to: usize) -> bool {
    let row = search.raw.row(y);
    let sheet_paper = search.ink.paper.sheet_paper;
    let end = to.min(row.len());
    for (x, &value) in row.iter().enumerate().take(end).skip(from.min(end)) {
        if value <= HARD_INK_SEED {
            return true;
        }
        let paper = search.ink.paper.at(x, y).min(sheet_paper);
        if f64::from(value) <= paper - SEED_CONTRAST {
            return true;
        }
    }
    false
}

/// The ownership verdict: decoded ribbons, identical to their wire form,
/// and on the measuring pass the qualified tracks' own runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct VerticalOwnership {
    pub(crate) ribbons: Vec<Vec<Knot>>,
    /// Rows `(y, left, right_exclusive)` of every qualified track, including
    /// rows where removal abstains beside a disjoint glyph, but never a row a
    /// glyph joins. A cut through them crosses acquisition ink only.
    track_support: Vec<(usize, usize, usize)>,
}

impl VerticalOwnership {
    pub(crate) fn from_ribbons(ribbons: Vec<Vec<Knot>>) -> Self {
        Self {
            ribbons,
            track_support: Vec::new(),
        }
    }

    /// Owned support for the cutter veto: the removal envelope plus the
    /// qualified tracks' own unambiguous runs.
    pub(crate) fn cutter_support_mask(&self, width: usize, height: usize) -> BinaryImage {
        let mut mask = self.mask(width, height);
        for &(y, left, right) in &self.track_support {
            if y < height {
                for x in left.min(width)..right.min(width) {
                    mask.set(x, y, true);
                }
            }
        }
        mask
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ribbons.is_empty()
    }

    pub(crate) fn mask(&self, width: usize, height: usize) -> BinaryImage {
        rasterize_ribbons(&self.ribbons, width, height)
    }

    pub(crate) fn encoded(&self) -> Vec<OwnershipRibbon> {
        self.ribbons
            .iter()
            .map(|knots| encode_ribbon(knots))
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TrackKind {
    Binding,
    OuterLeft,
    OuterRight,
}

#[derive(Clone, Copy, Debug)]
struct RowRun {
    y: usize,
    left: usize,
    /// Inclusive.
    right: usize,
}

impl RowRun {
    fn center(self) -> f64 {
        (self.left + self.right) as f64 * 0.5
    }

    fn width(self) -> usize {
        self.right + 1 - self.left
    }
}

#[derive(Clone, Debug)]
struct Track {
    kind: TrackKind,
    runs: Vec<RowRun>,
    /// Collinear pieces joined into this track, as `(top, bottom)`.
    segments: Vec<(usize, usize)>,
}

impl Track {
    fn top(&self) -> usize {
        self.runs.first().map_or(0, |run| run.y)
    }

    fn bottom(&self) -> usize {
        self.runs.last().map_or(0, |run| run.y)
    }

    fn span(&self) -> usize {
        self.bottom() + 1 - self.top()
    }

    /// Rows the pieces span together; a dash chain's gaps do not count.
    fn combined_span(&self) -> usize {
        if self.segments.is_empty() {
            return self.span();
        }
        self.segments
            .iter()
            .map(|(top, bottom)| bottom + 1 - top)
            .sum()
    }

    fn hit_share(&self) -> f64 {
        self.runs.len() as f64 / self.combined_span().max(1) as f64
    }
}

struct Scale {
    px_per_mm: f64,
}

impl Scale {
    fn mm(&self, millimetres: f64) -> f64 {
        millimetres * self.px_per_mm
    }

    fn px(&self, millimetres: f64) -> usize {
        self.mm(millimetres).round().max(1.0) as usize
    }
}

/// Runs a full ownership analysis. Empty is a measured verdict.
pub(crate) fn detect_vertical_tracks(search: &TrackSearch<'_>) -> VerticalOwnership {
    let (width, height) = (search.raw.width(), search.raw.height());
    if width < 32 || height < 32 {
        return VerticalOwnership::default();
    }
    let scale = Scale {
        px_per_mm: search.dpi.max(1.0) / 25.4,
    };
    let padded_bilevel = padded_bilevel_sheet_bounds_and_bars(search.raw, search.dpi);
    let padded_sheet_bounds = padded_bilevel
        .as_ref()
        .map(|&(_, left, right)| (left, right));
    let corridors = corridors(search, &scale, padded_sheet_bounds);
    if corridors.is_empty() {
        return VerticalOwnership::default();
    }
    // When a padded bilevel horizontal scanner platen bar is positively
    // detected, peel it out before connected-component labelling so it does
    // not weld separate outer edges or punch holes into one U-shaped object.
    let detached_ink = padded_bilevel
        .as_ref()
        .map(|(bars, _, _)| search.ink.ink.subtract(bars));
    let components = ComponentMap::from_binary(detached_ink.as_ref().unwrap_or(&search.ink.ink));
    let mut tracks = Vec::new();
    for &(start, end, kind) in &corridors {
        tracks.extend(link_tracks(search, &scale, start, end, kind));
    }
    let x_height = search
        .x_height_px
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or_else(|| scale.mm(DEFAULT_X_HEIGHT_MM));
    let color_model = search
        .color
        .map(|color| PaperColorModel::estimate(search.raw, color));
    let tracks = chain_collinear(tracks, &scale, height, x_height);
    let mut accepted: Vec<OwnedTrack> = tracks
        .into_iter()
        .filter_map(|track| {
            qualify(
                search,
                &scale,
                &components,
                track,
                x_height,
                padded_sheet_bounds,
            )
        })
        .collect();
    accepted.extend(detect_outer_punch_holes(
        search,
        color_model.as_ref(),
        &scale,
        &components,
        x_height,
    ));
    accepted.extend(detect_fused_outer_binding_bands(
        search,
        color_model.as_ref(),
        &scale,
        &components,
        x_height,
    ));
    accepted.sort_by(|a, b| b.priority.total_cmp(&a.priority));
    deduplicate(&mut accepted, &scale);
    let mut ribbons: Vec<(f64, Vec<Knot>)> = Vec::new();
    let mut track_support = Vec::new();
    for track in &accepted {
        let Protection {
            rows,
            authored,
            unambiguous,
        } = protect_rows(
            search,
            color_model.as_ref(),
            &scale,
            &components,
            track,
            x_height,
        );
        track_support.extend(unambiguous);
        let max_ribbon_gap_mm = if track.bridge_chained_gaps {
            MAX_CHAINED_RIBBON_GAP_MM
        } else {
            MAX_GAP_MM
        };
        let mut pending = split_ribbons(&rows, &scale, max_ribbon_gap_mm);
        // A ribbon whose decoded envelope would touch authored ink splits
        // there and abstains over that row's neighbourhood.
        let pad = x_height.ceil() as usize;
        let mut attempts = 0usize;
        while let Some(ribbon_rows) = pending.pop() {
            match fit_knots(
                search,
                color_model.as_ref(),
                &components,
                &authored,
                &ribbon_rows,
            ) {
                Ok(knots) => ribbons.push((track.priority * ribbon_rows.len() as f64, knots)),
                Err(row) if attempts < 64 => {
                    attempts += 1;
                    let above: Vec<RowInterval> = ribbon_rows
                        .iter()
                        .filter(|entry| entry.0 + pad < row)
                        .map(|&(y, left, right)| (y, Some((left, right))))
                        .collect();
                    let below: Vec<RowInterval> = ribbon_rows
                        .iter()
                        .filter(|entry| entry.0 > row + pad)
                        .map(|&(y, left, right)| (y, Some((left, right))))
                        .collect();
                    pending.extend(split_ribbons(&above, &scale, max_ribbon_gap_mm));
                    pending.extend(split_ribbons(&below, &scale, max_ribbon_gap_mm));
                }
                Err(_) => {}
            }
        }
    }
    ribbons.sort_by(|a, b| b.0.total_cmp(&a.0));
    ribbons.truncate(MAX_OWNERSHIP_RIBBONS);
    let mut ribbons: Vec<Vec<Knot>> = ribbons.into_iter().map(|(_, knots)| knots).collect();
    ribbons.sort_by_key(|knots| (knots[0].y, knots[0].left));
    VerticalOwnership {
        ribbons,
        track_support,
    }
}

fn corridors(
    search: &TrackSearch<'_>,
    scale: &Scale,
    padded_sheet_bounds: Option<(usize, usize)>,
) -> Vec<(usize, usize, TrackKind)> {
    let width = search.raw.width();
    let half = scale
        .mm(BINDING_CORRIDOR_MM)
        .max(BINDING_CORRIDOR_FRACTION * width as f64);
    let mut binding: Vec<(usize, usize)> = search
        .binding_hints
        .iter()
        .filter(|hint| hint.is_finite() && **hint > 0.0 && **hint < width as f64)
        .map(|&hint| {
            (
                (hint - half).floor().max(0.0) as usize,
                ((hint + half).ceil() as usize).min(width),
            )
        })
        .collect();
    binding.sort_unstable();
    let mut merged: Vec<(usize, usize, TrackKind)> = Vec::new();
    for (start, end) in binding {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end, TrackKind::Binding)),
        }
    }
    let outer = scale.px(OUTER_CORRIDOR_MM).min(width / 4);
    if search.outer_sides[0] {
        merged.push((0, outer, TrackKind::OuterLeft));
        if let Some((sheet_left, _)) = padded_sheet_bounds.filter(|&(left, _)| left >= 2) {
            let start = sheet_left.saturating_sub(2);
            let end = (sheet_left + outer).min(width / 4);
            if start < end {
                merged.push((start, end, TrackKind::OuterLeft));
            }
        }
    }
    if search.outer_sides[1] {
        merged.push((width - outer, width, TrackKind::OuterRight));
        if let Some((_, sheet_right)) = padded_sheet_bounds.filter(|&(_, right)| right + 2 < width)
        {
            let start = (sheet_right + 1).saturating_sub(outer).max(width * 3 / 4);
            let end = (sheet_right + 3).min(width);
            if start < end {
                merged.push((start, end, TrackKind::OuterRight));
            }
        }
    }
    merged
}

/// Maximal ink runs of row `y` whose centre lies in `[start, end)` and that
/// are narrow enough for a trunk.
fn narrow_runs(
    ink: &BinaryImage,
    y: usize,
    start: usize,
    end: usize,
    max_width: usize,
) -> Vec<RowRun> {
    let mut runs = Vec::new();
    let mut x = start;
    // Extend a run entering the corridor back to its true left end.
    while x > 0 && ink.get(x, y) && ink.get(x - 1, y) {
        x -= 1;
    }
    let width = ink.width();
    while x < end {
        if !ink.get(x, y) {
            x += 1;
            continue;
        }
        let left = x;
        while x + 1 < width && ink.get(x + 1, y) {
            x += 1;
        }
        let run = RowRun { y, left, right: x };
        let centre = run.center();
        if run.width() <= max_width && centre >= start as f64 && centre < end as f64 {
            runs.push(run);
        }
        x += 1;
    }
    runs
}

/// The full ink run of row `y` containing column `x`, if any.
fn run_at(ink: &BinaryImage, y: usize, x: usize) -> Option<RowRun> {
    if x >= ink.width() || !ink.get(x, y) {
        return None;
    }
    let mut left = x;
    while left > 0 && ink.get(left - 1, y) {
        left -= 1;
    }
    let mut right = x;
    while right + 1 < ink.width() && ink.get(right + 1, y) {
        right += 1;
    }
    Some(RowRun { y, left, right })
}

fn predicted_center(track: &Track, y: usize, scale: &Scale) -> (f64, f64) {
    let last = *track.runs.last().expect("a live track has runs");
    let window = scale.mm(FIT_BIN_MM);
    let earlier = track
        .runs
        .iter()
        .rev()
        .find(|run| (last.y - run.y) as f64 >= window)
        .or_else(|| track.runs.first())
        .copied()
        .unwrap_or(last);
    let slope = if last.y > earlier.y {
        ((last.center() - earlier.center()) / (last.y - earlier.y) as f64)
            .clamp(-MAX_SLOPE, MAX_SLOPE)
    } else {
        0.0
    };
    (last.center() + slope * (y - last.y) as f64, slope)
}

fn link_tracks(
    search: &TrackSearch<'_>,
    scale: &Scale,
    start: usize,
    end: usize,
    kind: TrackKind,
) -> Vec<Track> {
    let ink = &search.ink.bundled;
    let max_run = scale.px(if kind == TrackKind::Binding && search.seam_supported {
        MAX_BINDING_RUN_MM
    } else {
        MAX_TRUNK_RUN_MM
    });
    let max_gap = scale.px(MAX_GAP_MM);
    let residual = scale.mm(LINK_RESIDUAL_MM);
    let keep_floor = scale.px(MIN_RIBBON_MM);
    let mut active: Vec<Track> = Vec::new();
    let mut finished: Vec<Track> = Vec::new();
    for y in 0..ink.height() {
        let runs = narrow_runs(ink, y, start, end, max_run);
        let (live, done): (Vec<Track>, Vec<Track>) = active
            .into_iter()
            .partition(|track| y - track.bottom() <= max_gap);
        finished.extend(done.into_iter().filter(|track| track.span() >= keep_floor));
        active = live;
        let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
        for (track_index, track) in active.iter().enumerate() {
            let last = *track.runs.last().expect("a live track has runs");
            let (predicted, _) = predicted_center(track, y, scale);
            for (run_index, run) in runs.iter().enumerate() {
                let overlaps =
                    y == last.y + 1 && run.left <= last.right + 1 && last.left <= run.right + 1;
                let distance = (run.center() - predicted).abs();
                let drift = (run.center() - last.center()).abs();
                let slope_ok = drift <= MAX_SLOPE * (y - last.y) as f64 + residual;
                if overlaps || (distance <= residual && slope_ok) {
                    pairs.push((distance, track_index, run_index));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut track_taken = vec![false; active.len()];
        let mut run_taken = vec![false; runs.len()];
        for (_, track_index, run_index) in pairs {
            if track_taken[track_index] || run_taken[run_index] {
                continue;
            }
            track_taken[track_index] = true;
            run_taken[run_index] = true;
            active[track_index].runs.push(runs[run_index]);
        }
        for (run_index, run) in runs.into_iter().enumerate() {
            if !run_taken[run_index] {
                active.push(Track {
                    kind,
                    runs: vec![run],
                    segments: Vec::new(),
                });
            }
        }
    }
    finished.extend(
        active
            .into_iter()
            .filter(|track| track.span() >= keep_floor),
    );
    for track in &mut finished {
        track.segments = vec![(track.top(), track.bottom())];
    }
    finished
}

/// The fitted centre at row `y`: medians of run centres in fixed Y bins,
/// linearly interpolated between supported bins.
fn fitted_center(track: &Track, y: usize, scale: &Scale) -> f64 {
    let bin = scale.px(FIT_BIN_MM);
    let mut centres: Vec<(f64, f64)> = Vec::new();
    let mut index = 0;
    while index < track.runs.len() {
        let bin_start = track.runs[index].y / bin;
        let mut values = Vec::new();
        let mut rows = Vec::new();
        while index < track.runs.len() && track.runs[index].y / bin == bin_start {
            values.push(track.runs[index].center());
            rows.push(track.runs[index].y as f64);
            index += 1;
        }
        values.sort_by(f64::total_cmp);
        rows.sort_by(f64::total_cmp);
        centres.push((rows[rows.len() / 2], values[values.len() / 2]));
    }
    if centres.len() == 1 || (y as f64) <= centres[0].0 {
        return centres[0].1;
    }
    let y = y as f64;
    for pair in centres.windows(2) {
        if y <= pair[1].0 {
            let fraction = (y - pair[0].0) / (pair[1].0 - pair[0].0).max(1.0);
            return pair[0].1 + (pair[1].1 - pair[0].1) * fraction;
        }
    }
    centres.last().map_or(0.0, |centre| centre.1)
}

/// Joins collinear fragments on one trajectory: dashes of an outer line, or
/// a trunk's segment continuing toward an edge. A piece no taller than a
/// glyph never joins: aligned strokes of a text column are not dashes.
fn chain_collinear(
    mut tracks: Vec<Track>,
    scale: &Scale,
    height: usize,
    x_height: f64,
) -> Vec<Track> {
    tracks.sort_by_key(|track| (track.kind as u8, track.top()));
    let tolerance = scale.mm(COLLINEAR_MM);
    let dash = scale.mm(MIN_DASH_MM).max(DASH_X_HEIGHTS * x_height);
    let minimum = (scale.mm(BINDING_MIN_SPAN_MM)).min(height as f64 * 0.05);
    let mut chained: Vec<Track> = Vec::new();
    for track in tracks {
        let dash_scale = |piece: &Track| piece.span() as f64 >= dash;
        let joined = chained.iter_mut().rev().find(|previous| {
            previous.kind == track.kind
                && dash_scale(previous)
                && dash_scale(&track)
                && previous.bottom() <= track.top() + 2
                && previous.top() < track.top()
                && previous.span() as f64 >= minimum.min(track.span() as f64)
                && {
                    let predicted = fitted_center(previous, track.top(), scale);
                    let back = fitted_center(&track, previous.bottom(), scale);
                    (predicted - track.runs[0].center()).abs() <= tolerance
                        && (back - previous.runs.last().map_or(0.0, |run| run.center())).abs()
                            <= tolerance * 2.0
                }
        });
        match joined {
            Some(previous) => {
                let last_row = previous.bottom();
                previous.segments.extend(track.segments);
                previous
                    .runs
                    .extend(track.runs.into_iter().filter(|run| run.y > last_row));
            }
            _ => chained.push(track),
        }
    }
    chained
}

struct OwnedTrack {
    track: Track,
    /// Flare rows traced from the trunk toward a physical edge.
    flare: Vec<RowRun>,
    priority: f64,
    /// True for verified outer punch-hole columns and fused comb-binding bands
    /// whose hole/tooth widths are already vetted inboard-clean and non-textual.
    preserve_widths: bool,
    /// True when collinear multi-segment gaps may bridge within one ribbon
    /// (still verified pixel-by-pixel by `fit_knots`).
    bridge_chained_gaps: bool,
}

fn clear_strip(ink: &BinaryImage, y: usize, from: isize, to: isize) -> bool {
    let from = from.max(0) as usize;
    let to = (to.max(0) as usize).min(ink.width());
    (from..to).all(|x| !ink.get(x, y))
}

/// The share of an adjacent 1 mm strip that carries continuing tone.
fn toned_strip(search: &TrackSearch<'_>, y: usize, from: isize, to: isize) -> bool {
    let from = from.max(0) as usize;
    let to = (to.max(0) as usize).min(search.raw.width());
    if from >= to {
        return false;
    }
    let sheet_paper = search.ink.paper.sheet_paper;
    let toned = (from..to)
        .filter(|&x| {
            let reference = search.ink.paper.at(x, y).min(sheet_paper);
            f64::from(search.raw.get(x, y)) <= reference - GROW_CONTRAST
        })
        .count();
    toned as f64 >= (to - from) as f64 * TONE_STRIP_SHARE
}

fn qualify(
    search: &TrackSearch<'_>,
    scale: &Scale,
    components: &ComponentMap,
    track: Track,
    x_height: f64,
    padded_sheet_bounds: Option<(usize, usize)>,
) -> Option<OwnedTrack> {
    let (width, height) = (search.raw.width(), search.raw.height());
    let ink = &search.ink.bundled;
    let span = track.combined_span() as f64;
    let sheet = sheet_vertical_bounds(search.raw);
    let contact = scale.px(CONTACT_MM);
    let on_proved_padded_edge = padded_sheet_bounds.is_some_and(|(sheet_left, sheet_right)| {
        let edge_tol = scale.mm(2.5);
        let thin_limit = scale.mm(1.5).max(3.0);
        let mut widths: Vec<usize> = track.runs.iter().map(|run| run.width()).collect();
        widths.sort_unstable();
        let med_width = widths[widths.len() / 2] as f64;
        if med_width > thin_limit {
            return false;
        }
        let anchored = track.top() <= sheet.0 + contact || track.bottom() + contact >= sheet.1;
        if !anchored {
            return false;
        }
        let mut centers: Vec<f64> = track.runs.iter().map(|run| run.center()).collect();
        centers.sort_by(f64::total_cmp);
        let med_x = centers[centers.len() / 2];
        match track.kind {
            TrackKind::OuterLeft => (med_x - sheet_left as f64).abs() <= edge_tol,
            TrackKind::OuterRight => (med_x - sheet_right as f64).abs() <= edge_tol,
            TrackKind::Binding => false,
        }
    });
    let minimum_span = match track.kind {
        TrackKind::Binding => scale
            .mm(BINDING_MIN_SPAN_MM)
            .max(BINDING_MIN_SPAN_FRACTION * height as f64),
        TrackKind::OuterLeft | TrackKind::OuterRight => {
            if on_proved_padded_edge {
                PADDED_EDGE_MIN_SPAN_FRACTION * height as f64
            } else {
                OUTER_MIN_SPAN_FRACTION * height as f64
            }
        }
    };
    // Dimensions and supported rows first; structure checks are dearer.
    if span < minimum_span || track.hit_share() < MIN_HIT_SHARE {
        return None;
    }
    let clearance = scale.px(CLEARANCE_MM) as isize;
    let mut bilateral = 0usize;
    let mut inboard = 0usize;
    let mut outboard = 0usize;
    for run in &track.runs {
        let left_clear = clear_strip(
            ink,
            run.y,
            run.left as isize - 1 - clearance,
            run.left as isize - 1,
        );
        let right_clear = clear_strip(
            ink,
            run.y,
            run.right as isize + 2,
            run.right as isize + 2 + clearance,
        );
        bilateral += usize::from(left_clear && right_clear);
        match track.kind {
            TrackKind::Binding => {}
            TrackKind::OuterLeft => {
                inboard += usize::from(right_clear);
                outboard += usize::from(outboard_clean(ink, run.y, 0, run.left));
            }
            TrackKind::OuterRight => {
                inboard += usize::from(left_clear);
                outboard += usize::from(outboard_clean(ink, run.y, run.right + 1, width));
            }
        }
    }
    let hits = track.runs.len() as f64;
    let clear_enough = |count: usize| count as f64 >= hits * MIN_CLEAR_SHARE;
    match track.kind {
        TrackKind::Binding if !clear_enough(bilateral) => return None,
        TrackKind::OuterLeft | TrackKind::OuterRight
            if !clear_enough(inboard) || !clear_enough(outboard) =>
        {
            return None
        }
        _ => {}
    }
    // Glyph-scale strokes standing on textual rows are a text column, however
    // well its strokes align.
    if textual_share(components, &track, scale, x_height) >= 0.5 {
        return None;
    }
    // Adjacent tone on either side marks a picture or frame boundary.
    let tone_rows = toned_rows(search, scale, &track);
    if tone_rows.len() as f64 >= hits * TONED_TRACK_SHARE {
        return None;
    }
    if has_endpoint_branch(search, scale, &track) || has_junction_rule(search, scale, &track) {
        return None;
    }
    let (mut top_flare, mut top_contact) = trace_flare(search, scale, &track, true, sheet);
    let (mut bottom_flare, mut bottom_contact) = trace_flare(search, scale, &track, false, sheet);
    if !top_contact {
        if let Some(cap) = detached_cap(scale, components, &track, true, sheet) {
            top_flare.extend(cap);
            top_contact = true;
        }
    }
    if !bottom_contact {
        if let Some(cap) = detached_cap(scale, components, &track, false, sheet) {
            bottom_flare.extend(cap);
            bottom_contact = true;
        }
    }
    let touches_head = top_contact || track.top() <= sheet.0 + contact;
    let touches_tail = bottom_contact || track.bottom() + contact >= sheet.1;
    let corroborated = match track.kind {
        TrackKind::Binding => {
            touches_head
                || touches_tail
                || track.segments.len() >= 2
                || (search.seam_supported && span >= SEAM_SPAN_FRACTION * height as f64)
        }
        TrackKind::OuterLeft | TrackKind::OuterRight => true,
    };
    if !corroborated {
        return None;
    }
    if paired_border(search, components, &track, scale) {
        return None;
    }
    let mut flare = top_flare;
    flare.extend(bottom_flare);
    flare.extend(zone_gap_flare(search, scale, &track, sheet));
    let priority = span
        * track.hit_share()
        * if track.kind == TrackKind::Binding {
            2.0
        } else {
            1.0
        };
    let bridge_chained_gaps =
        track.segments.len() >= 2 && (track.kind != TrackKind::Binding || search.seam_supported);
    Some(OwnedTrack {
        track,
        flare,
        priority,
        preserve_widths: false,
        bridge_chained_gaps,
    })
}

/// Detects periodic outer-edge comb-binding / spiral-binding punch-hole
/// columns on `OuterLeft` and `OuterRight`.
///
/// Each hole must be a solid, dark, inboard-clean, non-textual, non-chromatic
/// block inside the outer binding corridor; at least four uniform-die holes
/// aligned along one vertical axis with a consistent binding pitch and spanning
/// at least a quarter of the page height are required.
fn detect_outer_punch_holes(
    search: &TrackSearch<'_>,
    color_model: Option<&PaperColorModel>,
    scale: &Scale,
    components: &ComponentMap,
    x_height: f64,
) -> Vec<OwnedTrack> {
    let (width, height) = (search.raw.width(), search.raw.height());
    let ink = &search.ink.ink;
    let corridor = scale.px(OUTER_PUNCH_CORRIDOR_MM).min(width / 10);
    if corridor < 4 || height < 32 {
        return Vec::new();
    }
    let min_w = scale.mm(PUNCH_MIN_WIDTH_MM).max(3.0);
    let max_w = scale.mm(PUNCH_MAX_WIDTH_MM).min(corridor as f64);
    let min_h = scale.mm(PUNCH_MIN_HEIGHT_MM).max(4.0);
    let max_h = scale.mm(PUNCH_MAX_HEIGHT_MM);
    let min_pitch = scale.mm(PUNCH_MIN_PITCH_MM);
    let max_pitch = scale.mm(PUNCH_MAX_PITCH_MM);
    let align_tol = scale.mm(PUNCH_ALIGN_TOLERANCE_MM);
    let inboard_clear = scale.px(PUNCH_INBOARD_CLEARANCE_MM) as isize;
    let textual_reach = scale
        .px(PUNCH_TEXTUAL_REACH_MM)
        .max((3.0 * x_height).ceil() as usize);
    let glyph_floor = (x_height * 0.3).max(2.0);
    let min_span = OUTER_MIN_SPAN_FRACTION * height as f64;
    let mut results = Vec::new();

    for (side_idx, kind) in [
        (0usize, TrackKind::OuterLeft),
        (1usize, TrackKind::OuterRight),
    ] {
        if !search.outer_sides[side_idx] {
            continue;
        }
        let is_left = kind == TrackKind::OuterLeft;
        let mut candidates: Vec<&scan_primitives::Component> = components
            .components()
            .iter()
            .filter(|component| {
                let comp_w = component.right + 1 - component.left;
                let comp_h = component.bottom + 1 - component.top;
                let in_corridor = if is_left {
                    component.right < corridor
                } else {
                    component.left + corridor >= width
                };
                if !in_corridor {
                    return false;
                }
                let wf = comp_w as f64;
                let hf = comp_h as f64;
                if wf < min_w || wf > max_w || hf < min_h || hf > max_h || hf < wf * 0.65 {
                    return false;
                }
                // Solid punch slots fill most of their bounding box; hollow
                // letters and open digits do not.
                if component.area.saturating_mul(100)
                    < comp_w.saturating_mul(comp_h).saturating_mul(65)
                {
                    return false;
                }
                if let Some(manual) = search.manual_protected {
                    let hit_manual = (component.top..=component.bottom).any(|y| {
                        (component.left..=component.right).any(|x| {
                            components.label_at(x, y) == component.label && manual.get(x, y)
                        })
                    });
                    if hit_manual {
                        return false;
                    }
                }
                if let (Some(color), Some(model)) = (search.color, color_model) {
                    let chromatic = (component.top..=component.bottom).any(|y| {
                        (component.left..=component.right).any(|x| {
                            components.label_at(x, y) == component.label
                                && model.is_chromatic(color.get(x, y))
                        })
                    });
                    if chromatic {
                        return false;
                    }
                }
                // Outboard must hold no detached interior ink; inboard must
                // have a clean margin separating the slot from page content.
                let mut inboard_ok = 0usize;
                let mut outboard_ok = 0usize;
                for y in component.top..=component.bottom {
                    if is_left {
                        inboard_ok += usize::from(clear_strip(
                            ink,
                            y,
                            component.right as isize + 2,
                            component.right as isize + 2 + inboard_clear,
                        ));
                        outboard_ok += usize::from(outboard_clean(ink, y, 0, component.left));
                    } else {
                        inboard_ok += usize::from(clear_strip(
                            ink,
                            y,
                            component.left as isize - 1 - inboard_clear,
                            component.left as isize - 1,
                        ));
                        outboard_ok +=
                            usize::from(outboard_clean(ink, y, component.right + 1, width));
                    }
                }
                inboard_ok.saturating_mul(100) >= comp_h.saturating_mul(85)
                    && outboard_ok.saturating_mul(100) >= comp_h.saturating_mul(85)
            })
            .collect();
        if candidates.len() < PUNCH_MIN_COUNT {
            continue;
        }
        // Reject any candidate sitting on a textual row beside nearby
        // non-candidate glyph-scale marks (protects marginal verse/line numbers).
        // Ultra-thin vertical paper-tear slivers immediately next to a punch
        // slot (`w <= 0.8 mm`, aspect >= 3.5) do not constitute text.
        let mut cand_labels: Vec<u32> = candidates.iter().map(|c| c.label).collect();
        cand_labels.sort_unstable();
        let max_sliver_w = scale.mm(0.8).max(2.0);
        let sliver_gap = scale.px(2.0);
        candidates.retain(|component| {
            !components.components().iter().any(|other| {
                if other.label == component.label
                    || cand_labels.binary_search(&other.label).is_ok()
                    || other.bottom < component.top
                    || other.top > component.bottom
                {
                    return false;
                }
                let ow = (other.right + 1 - other.left) as f64;
                let oh = (other.bottom + 1 - other.top) as f64;
                let glyph_sized = oh >= glyph_floor || ow >= glyph_floor;
                if !glyph_sized {
                    return false;
                }
                let near_inboard = if is_left {
                    other.left > component.right && other.left <= component.right + textual_reach
                } else {
                    other.right < component.left && other.right + textual_reach >= component.left
                };
                if !near_inboard {
                    return false;
                }
                let dist = if is_left {
                    other.left.saturating_sub(component.right)
                } else {
                    component.left.saturating_sub(other.right)
                };
                let is_tear_sliver = ow <= max_sliver_w && oh >= ow * 3.5 && dist <= sliver_gap;
                !is_tear_sliver
            })
        });
        if candidates.len() < PUNCH_MIN_COUNT {
            continue;
        }
        candidates.sort_by_key(|c| (c.top, c.left));

        // Find the largest collinear vertical group (up to MAX_SLOPE tilt).
        let center_of = |c: &scan_primitives::Component| {
            (
                (c.left + c.right) as f64 * 0.5,
                (c.top + c.bottom) as f64 * 0.5,
            )
        };
        let mut best_group: Vec<usize> = Vec::new();
        for i in 0..candidates.len() {
            let (x0, y0) = center_of(candidates[i]);
            for j in (i + 1)..candidates.len() {
                let (x1, y1) = center_of(candidates[j]);
                let dy = y1 - y0;
                if dy < min_pitch {
                    continue;
                }
                let slope = (x1 - x0) / dy;
                if slope.abs() > MAX_SLOPE {
                    continue;
                }
                let group: Vec<usize> = (0..candidates.len())
                    .filter(|&k| {
                        let (xk, yk) = center_of(candidates[k]);
                        let expected_x = x0 + slope * (yk - y0);
                        (xk - expected_x).abs() <= align_tol
                    })
                    .collect();
                if group.len() > best_group.len() {
                    best_group = group;
                }
            }
        }
        if best_group.len() < PUNCH_MIN_COUNT {
            continue;
        }
        let mut group: Vec<&scan_primitives::Component> =
            best_group.into_iter().map(|idx| candidates[idx]).collect();
        group.sort_by_key(|c| c.top);
        // Uniform punch-die dimensions: keep inliers matching the group's median
        // slot width and height.
        let mut ws: Vec<usize> = group.iter().map(|c| c.right + 1 - c.left).collect();
        let mut hs: Vec<usize> = group.iter().map(|c| c.bottom + 1 - c.top).collect();
        ws.sort_unstable();
        hs.sort_unstable();
        let med_w = ws[ws.len() / 2] as f64;
        let med_h = hs[hs.len() / 2] as f64;
        group.retain(|c| {
            let cw = (c.right + 1 - c.left) as f64;
            let ch = (c.bottom + 1 - c.top) as f64;
            (0.50 * med_w..=1.65 * med_w).contains(&cw)
                && (0.60 * med_h..=1.50 * med_h).contains(&ch)
        });
        if group.len() < PUNCH_MIN_COUNT {
            continue;
        }
        let full_span = (group.last().unwrap().bottom + 1 - group[0].top) as f64;
        if full_span < min_span {
            continue;
        }
        // Verify periodic binding pitch across consecutive holes (tolerating
        // 1..=4 missing slots, e.g. a gap near the foot of a comb binding).
        let mut spacings: Vec<f64> = group
            .windows(2)
            .map(|pair| center_of(pair[1]).1 - center_of(pair[0]).1)
            .filter(|&dy| dy >= min_pitch * 0.7)
            .collect();
        if spacings.len() < PUNCH_MIN_COUNT - 1 {
            continue;
        }
        let mut sorted_spacings = spacings.clone();
        sorted_spacings.sort_by(f64::total_cmp);
        let lower_len = (sorted_spacings.len() * 3 / 5).max(1);
        let pitch = sorted_spacings[lower_len / 2];
        if !(min_pitch..=max_pitch).contains(&pitch) {
            continue;
        }
        let periodic_hits = spacings
            .drain(..)
            .filter(|&dy| (1..=4).any(|mult| (dy - pitch * mult as f64).abs() <= 0.28 * pitch))
            .count();
        if periodic_hits.saturating_mul(100) < (group.len() - 1).saturating_mul(60) {
            continue;
        }

        // Collect per-row runs for every hole in the verified column, plus any
        // fused punch-hole runs sitting strictly along the verified column axis
        // (e.g. 2-3 adjacent punch slots connected by a tear).
        let mut runs: Vec<RowRun> = Vec::new();
        let mut segments: Vec<(usize, usize)> = Vec::with_capacity(group.len());
        let mut covered = vec![false; height];
        for component in &group {
            segments.push((component.top, component.bottom));
            for (y, covered_slot) in covered
                .iter_mut()
                .enumerate()
                .take(component.bottom + 1)
                .skip(component.top)
            {
                let mut row_left = None;
                let mut row_right = 0usize;
                for x in component.left..=component.right {
                    if components.label_at(x, y) == component.label {
                        row_left.get_or_insert(x);
                        row_right = x;
                    }
                }
                if let Some(left) = row_left {
                    *covered_slot = true;
                    runs.push(RowRun {
                        y,
                        left,
                        right: row_right,
                    });
                }
            }
        }
        let (first_x, first_y) = center_of(group[0]);
        let (last_x, last_y) = center_of(group[group.len() - 1]);
        let col_slope = if last_y > first_y {
            ((last_x - first_x) / (last_y - first_y)).clamp(-MAX_SLOPE, MAX_SLOPE)
        } else {
            0.0
        };
        let axis_pad = (med_w * 0.85 + scale.mm(1.5)).max(4.0);
        let mut extra_runs: Vec<RowRun> = Vec::new();
        for (y, &is_covered) in covered.iter().enumerate().take(height) {
            if is_covered {
                continue;
            }
            let expected_x = first_x + col_slope * (y as f64 - first_y);
            let lo = (expected_x - axis_pad).floor().max(0.0) as usize;
            let hi = ((expected_x + axis_pad).ceil() as usize).min(width - 1);
            let corr_ok = if is_left {
                hi < corridor
            } else {
                lo + corridor >= width
            };
            if !corr_ok {
                continue;
            }
            let mut row_left = None;
            let mut row_right = 0usize;
            for x in lo..=hi {
                if ink.get(x, y) {
                    row_left.get_or_insert(x);
                    row_right = x;
                }
            }
            let Some(l) = row_left else {
                continue;
            };
            // Ensure the run does not bleed outside the verified column window
            // (e.g. into a horizontal bar or text).
            if (l > 0 && l == lo && ink.get(l - 1, y))
                || (row_right == hi && row_right + 1 < width && ink.get(row_right + 1, y))
            {
                continue;
            }
            extra_runs.push(RowRun {
                y,
                left: l,
                right: row_right,
            });
        }
        let mut slice_start = 0usize;
        for idx in 1..=extra_runs.len() {
            let split_here =
                idx == extra_runs.len() || extra_runs[idx].y > extra_runs[idx - 1].y + 3;
            if !split_here {
                continue;
            }
            let slice = &extra_runs[slice_start..idx];
            slice_start = idx;
            let slice_top = slice[0].y;
            let slice_bot = slice[slice.len() - 1].y;
            if ((slice_bot + 1 - slice_top) as f64) < min_h {
                continue;
            }
            let manual_hit = search.manual_protected.is_some_and(|manual| {
                slice
                    .iter()
                    .any(|r| (r.left..=r.right).any(|x| manual.get(x, r.y)))
            });
            let chromatic_hit = search.color.zip(color_model).is_some_and(|(color, model)| {
                slice
                    .iter()
                    .any(|r| (r.left..=r.right).any(|x| model.is_chromatic(color.get(x, r.y))))
            });
            if manual_hit || chromatic_hit {
                continue;
            }
            let mut in_ok = 0usize;
            let mut out_ok = 0usize;
            for r in slice {
                if is_left {
                    in_ok += usize::from(clear_strip(
                        ink,
                        r.y,
                        r.right as isize + 2,
                        r.right as isize + 2 + inboard_clear,
                    ));
                    out_ok += usize::from(outboard_clean(ink, r.y, 0, r.left));
                } else {
                    in_ok += usize::from(clear_strip(
                        ink,
                        r.y,
                        r.left as isize - 1 - inboard_clear,
                        r.left as isize - 1,
                    ));
                    out_ok += usize::from(outboard_clean(ink, r.y, r.right + 1, width));
                }
            }
            if in_ok.saturating_mul(100) >= slice.len().saturating_mul(85)
                && out_ok.saturating_mul(100) >= slice.len().saturating_mul(85)
            {
                segments.push((slice_top, slice_bot));
                runs.extend_from_slice(slice);
            }
        }
        runs.sort_by_key(|run| run.y);
        runs.dedup_by_key(|run| run.y);
        segments.sort_by_key(|&(top, _)| top);
        if runs.len() < 8 {
            continue;
        }
        // Absorb any raster-edge-touching bed shadow strictly outboard of the
        // verified punch column (already proved non-authored by `outboard_clean`).
        for run in &mut runs {
            if is_left {
                if run.left > 0 && ink.get(0, run.y) {
                    run.left = 0;
                }
            } else if run.right + 1 < width && ink.get(width - 1, run.y) {
                run.right = width - 1;
            }
        }
        let track_span = (runs.last().unwrap().y + 1 - runs[0].y) as f64;
        let track = Track {
            kind,
            runs,
            segments,
        };
        let tone_rows = toned_rows(search, scale, &track);
        if tone_rows.len() as f64 >= track.runs.len() as f64 * TONED_TRACK_SHARE {
            continue;
        }
        if paired_border(search, components, &track, scale) {
            continue;
        }
        results.push(OwnedTrack {
            track,
            flare: Vec::new(),
            priority: track_span.max(full_span) * 1.5,
            preserve_widths: true,
            bridge_chained_gaps: true,
        });
    }
    results
}

/// Detects an outer-edge solid binding band whose comb-binding teeth fused
/// along the outer binding corridor into a continuous jagged strip (up to
/// `OUTER_FUSED_BAND_MAX_MM`).
///
/// Requires outer-corridor attachment, outboard cleanliness, significant
/// comb/jagged width modulation (`p90 >= 2.5 mm`, `p90 - p10 >= 1.5 mm`,
/// `p90 >= 1.6 * p10` — immediately rejecting uniform-width authored frames
/// such as `06-arabic-edge-frame`), sustained inboard white margin with no
/// adjacent text, and absence of inward-extending frame rules or tone.
fn detect_fused_outer_binding_bands(
    search: &TrackSearch<'_>,
    color_model: Option<&PaperColorModel>,
    scale: &Scale,
    components: &ComponentMap,
    x_height: f64,
) -> Vec<OwnedTrack> {
    let (width, height) = (search.raw.width(), search.raw.height());
    let ink = &search.ink.bundled;
    let raw_ink = &search.ink.ink;
    let max_reach = scale.px(OUTER_FUSED_BAND_MAX_MM).min(width / 12);
    let edge_attach = scale.px(FUSED_BAND_EDGE_ATTACH_MM).min(max_reach / 2);
    let min_span = (FUSED_BAND_MIN_SPAN_FRACTION * height as f64).round() as usize;
    let max_gap = scale.px(FUSED_BAND_MAX_GAP_MM);
    let inboard_clear = scale.px(FUSED_BAND_INBOARD_CLEARANCE_MM) as isize;
    let textual_reach = scale
        .px(PUNCH_TEXTUAL_REACH_MM)
        .max((2.5 * x_height).ceil() as usize);
    let glyph_floor = (x_height * 0.3).max(2.0);
    let min_p90_width = scale.mm(FUSED_BAND_MIN_P90_MM);
    let min_modulation = scale.mm(FUSED_BAND_MIN_MODULATION_MM);
    let hole_bridge = scale
        .px(3.5)
        .max((inboard_clear as usize).saturating_add(1));
    let max_sliver_w = scale.mm(0.8).max(2.0);
    let branch_reach = scale.px(BRANCH_MM);
    let mut results = Vec::new();

    for (side_idx, kind) in [
        (0usize, TrackKind::OuterLeft),
        (1usize, TrackKind::OuterRight),
    ] {
        if !search.outer_sides[side_idx] {
            continue;
        }
        let is_left = kind == TrackKind::OuterLeft;
        // Collect per-row runs starting within `edge_attach` of the outer edge
        // and ending strictly inside `max_reach`. Skip a 1-2 px border hairline
        // at the raster boundary when the main comb band starts just behind it,
        // and bridge hollow punch-hole cutouts strictly narrower than
        // `inboard_clear` inside `max_reach`.
        let mut all_runs: Vec<RowRun> = Vec::new();
        for y in 0..height {
            let run = if is_left {
                let mut candidates: Vec<(usize, usize)> = Vec::new();
                let mut x = 0usize;
                while x <= edge_attach.min(width - 1) {
                    if !ink.get(x, y) {
                        x += 1;
                        continue;
                    }
                    let start = x;
                    while x + 1 < width && ink.get(x + 1, y) {
                        x += 1;
                    }
                    let end = x;
                    if end < max_reach {
                        candidates.push((start, end));
                    }
                    x += 1;
                }
                let picked = if candidates.len() >= 2
                    && candidates[0].0 <= 1
                    && candidates[0].1 - candidates[0].0 <= 1
                {
                    candidates[1..]
                        .iter()
                        .copied()
                        .max_by_key(|&(s, e)| e + 1 - s)
                } else {
                    candidates.first().copied()
                };
                picked.and_then(|(start, mut end)| {
                    // Bridge internal white punch cutouts / ragged-edge gaps
                    // narrower than `inboard_clear` as long as ink stays
                    // strictly inside `max_reach`. If ink reaches `max_reach`
                    // (e.g. a horizontal bar or text), drop this row.
                    loop {
                        let scan_hi = (end + hole_bridge).min(width - 1);
                        let next_start = (end + 1..=scan_hi).find(|&nx| ink.get(nx, y));
                        let Some(ns) = next_start else { break };
                        let mut ne = ns;
                        while ne + 1 < width && ink.get(ne + 1, y) {
                            ne += 1;
                        }
                        if ne >= max_reach {
                            return None;
                        }
                        end = ne;
                    }
                    (end < max_reach && end + 1 - start >= 2).then_some(RowRun {
                        y,
                        left: start,
                        right: end,
                    })
                })
            } else {
                let min_attach = width.saturating_sub(edge_attach + 1);
                let limit = width.saturating_sub(max_reach);
                let mut candidates: Vec<(usize, usize)> = Vec::new();
                let mut x = width - 1;
                loop {
                    if ink.get(x, y) {
                        let end = x;
                        while x > 0 && ink.get(x - 1, y) {
                            x -= 1;
                        }
                        let start = x;
                        if start >= limit {
                            candidates.push((start, end));
                        }
                    }
                    if x <= min_attach || x == 0 {
                        break;
                    }
                    x -= 1;
                }
                let picked = if candidates.len() >= 2
                    && candidates[0].1 + 2 >= width
                    && candidates[0].1 - candidates[0].0 <= 1
                {
                    candidates[1..]
                        .iter()
                        .copied()
                        .max_by_key(|&(s, e)| e + 1 - s)
                } else {
                    candidates.first().copied()
                };
                picked.and_then(|(mut start, end)| {
                    loop {
                        let scan_lo = start.saturating_sub(hole_bridge);
                        let next_end = (scan_lo..start).rev().find(|&nx| ink.get(nx, y));
                        let Some(ne) = next_end else { break };
                        let mut ns = ne;
                        while ns > 0 && ink.get(ns - 1, y) {
                            ns -= 1;
                        }
                        if ns < limit {
                            return None;
                        }
                        start = ns;
                    }
                    (start >= limit && end + 1 - start >= 2).then_some(RowRun {
                        y,
                        left: start,
                        right: end,
                    })
                })
            };
            if let Some(run) = run {
                all_runs.push(run);
            }
        }
        if all_runs.len() < min_span {
            continue;
        }
        // Keep the longest vertically continuous group (bridging gaps <= max_gap).
        let mut best_slice: &[RowRun] = &[];
        let mut start = 0usize;
        for idx in 1..=all_runs.len() {
            let break_here =
                idx == all_runs.len() || all_runs[idx].y > all_runs[idx - 1].y + max_gap;
            if break_here {
                let slice = &all_runs[start..idx];
                if slice.len() > best_slice.len() {
                    best_slice = slice;
                }
                start = idx;
            }
        }
        if best_slice.len() < min_span {
            continue;
        }
        let span = best_slice.last().unwrap().y + 1 - best_slice[0].y;
        if span < min_span || best_slice.len().saturating_mul(100) < span.saturating_mul(70) {
            continue;
        }
        // Require significant comb/jagged width modulation (uniform frame walls
        // have near-zero modulation and `p90 / p10 ~ 1.0`).
        let mut widths: Vec<usize> = best_slice.iter().map(|run| run.width()).collect();
        widths.sort_unstable();
        let p10 = widths[widths.len() / 10] as f64;
        let p90 = widths[(widths.len() * 9) / 10] as f64;
        if p90 < min_p90_width || p90 - p10 < min_modulation || p90 < p10 * 1.6 {
            continue;
        }
        // Require sustained clean inboard margin and outboard cleanliness.
        let mut inboard_ok = 0usize;
        let mut outboard_ok = 0usize;
        for run in best_slice {
            if is_left {
                inboard_ok += usize::from(clear_strip(
                    raw_ink,
                    run.y,
                    run.right as isize + 2,
                    run.right as isize + 2 + inboard_clear,
                ));
                outboard_ok += usize::from(outboard_clean(raw_ink, run.y, 0, run.left));
            } else {
                inboard_ok += usize::from(clear_strip(
                    raw_ink,
                    run.y,
                    run.left as isize - 1 - inboard_clear,
                    run.left as isize - 1,
                ));
                outboard_ok += usize::from(outboard_clean(raw_ink, run.y, run.right + 1, width));
            }
        }
        if inboard_ok.saturating_mul(100) < best_slice.len().saturating_mul(90)
            || outboard_ok.saturating_mul(100) < best_slice.len().saturating_mul(85)
        {
            continue;
        }
        // Reject manual-protected or chromatic bands.
        if let Some(manual) = search.manual_protected {
            let protected_rows = best_slice
                .iter()
                .filter(|run| (run.left..=run.right).any(|x| manual.get(x, run.y)))
                .count();
            if protected_rows.saturating_mul(20) >= best_slice.len() {
                continue;
            }
        }
        if let (Some(color), Some(model)) = (search.color, color_model) {
            let chromatic_rows = best_slice
                .iter()
                .filter(|run| {
                    (run.left..=run.right).any(|x| model.is_chromatic(color.get(x, run.y)))
                })
                .count();
            if chromatic_rows.saturating_mul(20) >= best_slice.len() {
                continue;
            }
        }
        // Reject if an authored horizontal rule extends inboard past the
        // binding strip outside the top/bottom 5% scanner-bar zone.
        let edge_bar_zone = (height / 20).max(8);
        let has_inboard_frame_rule = best_slice.iter().any(|run| {
            if run.y < edge_bar_zone || run.y + edge_bar_zone >= height {
                return false;
            }
            let Some(raw_run) = run_at(raw_ink, run.y, (run.left + run.right) / 2) else {
                return false;
            };
            if is_left {
                raw_run.right >= max_reach + branch_reach
            } else {
                raw_run.left + max_reach + branch_reach < width
            }
        });
        if has_inboard_frame_rule {
            continue;
        }
        // Reject if non-sliver glyph-scale marks sit immediately inboard of the
        // band (e.g. a paragraph touching an edge shadow). Ultra-thin vertical
        // paper-tear slivers right off the comb edge do not veto the binding.
        let mut band_labels: Vec<u32> = Vec::new();
        let mut row_edge = vec![None::<usize>; height];
        for run in best_slice {
            row_edge[run.y] = Some(if is_left { run.right } else { run.left });
            for x in run.left..=run.right {
                let label = components.label_at(x, run.y);
                if label != 0 {
                    band_labels.push(label);
                }
            }
        }
        band_labels.sort_unstable();
        band_labels.dedup();
        let inboard_glyphs: Vec<&scan_primitives::Component> = components
            .components()
            .iter()
            .filter(|other| {
                if band_labels.binary_search(&other.label).is_ok() {
                    return false;
                }
                let ow = (other.right + 1 - other.left) as f64;
                let oh = (other.bottom + 1 - other.top) as f64;
                if oh < glyph_floor && ow < glyph_floor {
                    return false;
                }
                if ow <= max_sliver_w && oh >= ow * 3.5 {
                    return false;
                }
                (other.top..=other.bottom).any(|y| {
                    row_edge[y].is_some_and(|edge| {
                        if is_left {
                            other.left > edge && other.left <= edge + textual_reach
                        } else {
                            other.right < edge && other.right + textual_reach >= edge
                        }
                    })
                })
            })
            .collect();
        if inboard_glyphs.len() >= 3 {
            continue;
        }
        let mut runs = best_slice.to_vec();
        for run in &mut runs {
            if is_left {
                if run.left > 0 && raw_ink.get(0, run.y) {
                    run.left = 0;
                }
            } else if run.right + 1 < width && raw_ink.get(width - 1, run.y) {
                run.right = width - 1;
            }
        }
        let top = runs[0].y;
        let bottom = runs.last().unwrap().y;
        let track = Track {
            kind,
            runs,
            segments: vec![(top, bottom)],
        };
        let tone_rows = toned_rows(search, scale, &track);
        if tone_rows.len() as f64 >= track.runs.len() as f64 * TONED_TRACK_SHARE {
            continue;
        }
        if paired_border(search, components, &track, scale) {
            continue;
        }
        results.push(OwnedTrack {
            track,
            flare: Vec::new(),
            priority: span as f64 * 1.5,
            preserve_widths: true,
            bridge_chained_gaps: true,
        });
    }
    results
}

/// The share of a track's rows carried by glyph-scale components that sit on
/// a textual row: another glyph-scale component overlapping their rows a few
/// x-heights to either side.
fn textual_share(components: &ComponentMap, track: &Track, scale: &Scale, x_height: f64) -> f64 {
    let dash = scale.mm(MIN_DASH_MM).max(DASH_X_HEIGHTS * x_height);
    let reach = (3.0 * x_height).ceil() as usize;
    let glyph_scale = |component: &scan_primitives::Component| {
        ((component.bottom + 1 - component.top) as f64) < dash
            && ((component.right + 1 - component.left) as f64) < dash
    };
    let mut labels: Vec<u32> = track
        .runs
        .iter()
        .map(|run| components.label_at(run.left, run.y))
        .filter(|&label| label != 0)
        .collect();
    labels.sort_unstable();
    labels.dedup();
    let textual_rows: usize = labels
        .iter()
        .map(|&label| &components.components()[label as usize - 1])
        .filter(|&component| glyph_scale(component))
        .filter(|&component| {
            components.components().iter().any(|other| {
                other.label != component.label
                    && labels.binary_search(&other.label).is_err()
                    && glyph_scale(other)
                    && other.bottom >= component.top
                    && other.top <= component.bottom
                    && other.right + reach >= component.left
                    && other.left <= component.right + reach
            })
        })
        .map(|component| component.bottom + 1 - component.top)
        .sum();
    textual_rows as f64 / track.runs.len().max(1) as f64
}

/// No authored ink between an outer track and its sheet edge: whatever ink
/// lies there runs to the edge itself, as a bed or transport edge does.
fn outboard_clean(ink: &BinaryImage, y: usize, from: usize, to: usize) -> bool {
    let width = ink.width();
    let mut x = from;
    while x < to {
        if ink.get(x, y) {
            let start = x;
            while x < to && ink.get(x, y) {
                x += 1;
            }
            let touches_edge = start == 0 || x >= width;
            if !touches_edge {
                return false;
            }
        } else {
            x += 1;
        }
    }
    true
}

/// Rows where either adjacent strip carries tone for a sustained stretch.
fn toned_rows(search: &TrackSearch<'_>, scale: &Scale, track: &Track) -> Vec<usize> {
    let strip = scale.px(CLEARANCE_MM) as isize;
    let flags: Vec<(usize, bool)> = track
        .runs
        .iter()
        .map(|run| {
            let left = toned_strip(search, run.y, run.left as isize - strip, run.left as isize);
            let right = toned_strip(
                search,
                run.y,
                run.right as isize + 1,
                run.right as isize + 1 + strip,
            );
            (run.y, left || right)
        })
        .collect();
    let minimum = scale.px(TONE_RUN_MM);
    let mut rows = Vec::new();
    let mut index = 0;
    while index < flags.len() {
        if !flags[index].1 {
            index += 1;
            continue;
        }
        let start = index;
        while index < flags.len() && flags[index].1 {
            index += 1;
        }
        if flags[index - 1].0 + 1 - flags[start].0 >= minimum {
            rows.extend(flags[start..index].iter().map(|(y, _)| *y));
        }
    }
    rows
}

/// A transverse rule or a box corner at an interior endpoint, including a
/// corner broken by a small gap.
fn has_endpoint_branch(search: &TrackSearch<'_>, scale: &Scale, track: &Track) -> bool {
    let ink = &search.ink.ink;
    let height = ink.height();
    let (sheet_top, sheet_bottom) = sheet_vertical_bounds(search.raw);
    let sheet_height = (sheet_bottom + 1 - sheet_top) as f64;
    let contact = scale.px(CONTACT_MM);
    let reach = scale.px(CORNER_GAP_MM) + 1;
    let branch = scale.mm(BRANCH_MM);
    let ends = [
        (track.runs[0], true),
        (*track.runs.last().expect("tracks have runs"), false),
    ];
    for (run, upward) in ends {
        let at_edge = if upward {
            run.y <= sheet_top + contact
        } else {
            run.y + contact >= sheet_bottom
        };
        // Flares toward the edge are traced separately.
        let in_flare_zone = if upward {
            (run.y as f64) <= sheet_top as f64 + sheet_height * FLARE_ZONE_FRACTION
        } else {
            (run.y as f64) >= sheet_top as f64 + sheet_height * (1.0 - FLARE_ZONE_FRACTION)
        };
        if at_edge || in_flare_zone {
            continue;
        }
        for step in 0..=reach {
            let y = if upward {
                match run.y.checked_sub(step) {
                    Some(y) => y,
                    None => break,
                }
            } else {
                run.y + step
            };
            if y >= height {
                break;
            }
            for x in run.left.saturating_sub(reach)..=(run.right + reach).min(ink.width() - 1) {
                if let Some(wide) = run_at(ink, y, x) {
                    let outside_left = run.left as f64 - wide.left as f64;
                    let outside_right = wide.right as f64 - run.right as f64;
                    if outside_left >= branch || outside_right >= branch {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// A thin crossing rule inside the trunk, including one whose row fits
/// within the track linker's maximum run width.
fn has_junction_rule(search: &TrackSearch<'_>, scale: &Scale, track: &Track) -> bool {
    let ink = &search.ink.ink;
    let branch = scale.mm(BRANCH_MM);
    let thin = scale.mm(1.0);
    let (sheet_top, sheet_bottom) = sheet_vertical_bounds(search.raw);
    let zone = ((sheet_bottom + 1 - sheet_top) as f64 * FLARE_ZONE_FRACTION).round() as usize;
    let branch_has_seed_ink = |y: usize, orig: RowRun, left: f64, right: f64| -> bool {
        let env_left = left.round().max(0.0) as usize;
        let env_right = right.round().max(0.0) as usize;
        let left_branch =
            left - orig.left as f64 >= branch * 0.5 && has_seed_ink(search, y, orig.left, env_left);
        let right_branch = orig.right as f64 - right >= branch * 0.5
            && has_seed_ink(search, y, env_right + 1, orig.right + 1);
        left_branch || right_branch
    };
    for pair in track.runs.windows(2) {
        // Widening inside the head or tail zone is a flare's, traced and
        // bounded separately.
        if pair[1].y <= pair[0].y + 1
            || pair[1].y <= sheet_top + zone
            || pair[0].y + zone >= sheet_bottom + 1
        {
            continue;
        }
        let mut wide_rows = 0usize;
        let mut ink_branch = false;
        for y in pair[0].y + 1..pair[1].y {
            let fraction = (y - pair[0].y) as f64 / (pair[1].y - pair[0].y) as f64;
            let interpolate = |a: usize, b: usize| a as f64 + (b as f64 - a as f64) * fraction;
            let left = interpolate(pair[0].left, pair[1].left);
            let right = interpolate(pair[0].right, pair[1].right);
            let centre = (left + right) * 0.5;
            if let Some(wide) = run_at(ink, y, centre.round().max(0.0) as usize)
                .filter(|&wide| branch_span(wide, left, right) >= branch)
            {
                wide_rows += 1;
                ink_branch |= branch_has_seed_ink(y, wide, left, right);
            }
        }
        if wide_rows > 0 && (wide_rows as f64) <= thin && ink_branch {
            return true;
        }
    }
    // A short rule crossing the trunk leaves its row narrow enough to stay a
    // supported trunk run, so supported rows are read the same way, against
    // the trunk's local envelope on the original ink.
    let envelope = trunk_envelope(track, scale);
    let mut wide = Vec::new();
    let mut wide_ink = Vec::new();
    for (run, (left, right)) in track.runs.iter().zip(envelope) {
        if run.y <= sheet_top + zone || run.y + zone >= sheet_bottom + 1 {
            continue;
        }
        let centre = ((left + right) * 0.5).round() as usize;
        if let Some(original) = run_at(ink, run.y, centre)
            .filter(|&original| branch_span(original, left, right) >= branch)
        {
            wide.push(run.y);
            wide_ink.push(branch_has_seed_ink(run.y, original, left, right));
        }
    }
    row_groups(&wide, 1).into_iter().any(|(top, bottom)| {
        ((bottom + 1 - top) as f64) <= thin
            && wide
                .iter()
                .zip(&wide_ink)
                .any(|(&y, &has_ink)| has_ink && (top..=bottom).contains(&y))
    })
}

fn branch_span(run: RowRun, left: f64, right: f64) -> f64 {
    (left - run.left as f64).max(0.0) + (run.right as f64 - right).max(0.0)
}

/// Quantile trunk envelope at each run over ±`window` rows: `(1, 2)` is the
/// median envelope and `(1, 4)` is the inner-quartile (75th left / 25th right)
/// envelope used for joined-glyph detection on tonal shadows.
fn trunk_quantile_envelope(
    track: &Track,
    window: usize,
    inner_num: usize,
    inner_den: usize,
) -> Vec<(f64, f64)> {
    let runs = &track.runs;
    let mut start = 0usize;
    let mut end = 0usize;
    let mut envelope = Vec::with_capacity(runs.len());
    for run in runs {
        while runs[start].y + window < run.y {
            start += 1;
        }
        while end < runs.len() && runs[end].y <= run.y + window {
            end += 1;
        }
        let mut lefts: Vec<usize> = runs[start..end].iter().map(|run| run.left).collect();
        let mut rights: Vec<usize> = runs[start..end].iter().map(|run| run.right).collect();
        lefts.sort_unstable();
        rights.sort_unstable();
        let n = lefts.len();
        let left_idx = (n * (inner_den - inner_num) / inner_den).min(n - 1);
        let right_idx = (n * inner_num / inner_den).min(n - 1);
        let (left, right) = if lefts[left_idx] <= rights[right_idx] {
            (lefts[left_idx], rights[right_idx])
        } else {
            (lefts[n / 2], rights[n / 2])
        };
        envelope.push((left as f64, right as f64));
    }
    envelope
}

fn trunk_envelope(track: &Track, scale: &Scale) -> Vec<(f64, f64)> {
    trunk_quantile_envelope(track, scale.px(FIT_BIN_MM), 1, 2)
}

/// Sorted rows grouped where neighbours are at most `gap` rows apart, as
/// inclusive `(top, bottom)`.
fn row_groups(rows: &[usize], gap: usize) -> Vec<(usize, usize)> {
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for &y in rows {
        match groups.last_mut() {
            Some(last) if y <= last.1 + gap => last.1 = last.1.max(y),
            _ => groups.push((y, y)),
        }
    }
    groups
}

/// Two parallel vertical strokes joined into one component: a box, frame or
/// plate outline. A flare widens a trunk only near the head and tail, so a
/// parallel stroke must accompany at least half the trunk's sampled rows.
///
/// On a certified spread (`TrackKind::Binding` with `seam_supported`), the
/// physical spine crease often joins the book's outer scanner-bed perimeter at
/// the head or tail edge; ignore far strokes that belong only to that outer
/// sheet perimeter.
fn paired_border(
    search: &TrackSearch<'_>,
    components: &ComponentMap,
    track: &Track,
    scale: &Scale,
) -> bool {
    let separation = scale.mm(10.0);
    let step = scale.px(FIT_BIN_MM);
    let (sheet_top, sheet_bottom) = sheet_vertical_bounds(search.raw);
    let (sheet_left, sheet_right) = sheet_horizontal_bounds(search.raw);
    let sheet_height = (sheet_bottom + 1 - sheet_top) as f64;
    let outer_corridor = scale.px(OUTER_CORRIDOR_MM);
    let mut sampled = 0usize;
    let mut paired = 0usize;
    for run in track.runs.iter().step_by(step.max(1)) {
        let label = components.label_at(run.left, run.y);
        if label == 0 {
            continue;
        }
        sampled += 1;
        let component = &components.components()[label as usize - 1];
        let centre = run.center();
        let binding_perimeter = track.kind == TrackKind::Binding
            && search.seam_supported
            && (component.bottom + 1 - component.top) as f64 >= 0.80 * sheet_height
            && (component.left <= sheet_left + outer_corridor
                || component.right + outer_corridor >= sheet_right);
        let far = (component.left..=component.right).any(|x| {
            if (x as f64 - centre).abs() < separation || components.label_at(x, run.y) != label {
                return false;
            }
            if binding_perimeter
                && (x <= sheet_left + outer_corridor || x + outer_corridor >= sheet_right)
            {
                return false;
            }
            true
        });
        paired += usize::from(far);
    }
    sampled > 0 && paired * 2 >= sampled
}

/// Traces the connected widening run from a trunk end toward the head or
/// tail edge. Returns the flare rows and whether they reach the edge.
fn trace_flare(
    search: &TrackSearch<'_>,
    scale: &Scale,
    track: &Track,
    upward: bool,
    sheet: (usize, usize),
) -> (Vec<RowRun>, bool) {
    let ink = &search.ink.ink;
    let height = ink.height();
    let (sheet_top, sheet_bottom) = sheet;
    let zone = ((sheet_bottom + 1 - sheet_top) as f64 * FLARE_ZONE_FRACTION).round() as usize;
    let contact = scale.px(CONTACT_MM);
    let lateral = scale.mm(FLARE_LATERAL_MM);
    let mut previous = if upward {
        track.runs[0]
    } else {
        *track.runs.last().expect("tracks have runs")
    };
    let starts_in_zone = if upward {
        previous.y <= sheet_top + zone
    } else {
        previous.y + zone >= sheet_bottom + 1
    };
    if !starts_in_zone {
        return (Vec::new(), false);
    }
    let mut rows = Vec::new();
    loop {
        let reached = if upward {
            previous.y <= sheet_top + contact
        } else {
            previous.y + contact >= sheet_bottom
        };
        let next_y = if upward {
            match previous.y.checked_sub(1) {
                Some(y) => y,
                None => return (rows, true),
            }
        } else if previous.y + 1 < height {
            previous.y + 1
        } else {
            return (rows, true);
        };
        let predicted = fitted_center(track, next_y, scale);
        let mut merged: Option<RowRun> = None;
        let mut x = previous.left.saturating_sub(1);
        while x <= (previous.right + 1).min(ink.width() - 1) {
            if let Some(run) = run_at(ink, next_y, x) {
                merged = Some(match merged {
                    Some(current) => RowRun {
                        y: next_y,
                        left: current.left.min(run.left),
                        right: current.right.max(run.right),
                    },
                    None => run,
                });
                x = run.right + 1;
            } else {
                x += 1;
            }
        }
        let Some(run) = merged else {
            return (rows, reached);
        };
        let within =
            (run.left as f64) >= predicted - lateral && (run.right as f64) <= predicted + lateral;
        // A flare widens toward its edge. An abrupt narrowing after a bump
        // is a glyph that touched it, not more of the wedge.
        let narrowing = run.width() + 3 < previous.width()
            && (run.width() as f64) < previous.width() as f64 * 0.7;
        if !within || narrowing {
            // A run widening past the flare's lateral bound is the sheet's
            // own edge band once the edge is reached; otherwise stop.
            return (rows, reached);
        }
        rows.push(run);
        previous = run;
    }
}

/// The widening runs inside the head and tail zones that interrupt the
/// trunk itself, such as a wedge too wide for a trunk run: each must connect
/// to the previous row's run and stay inside the flare's lateral bound.
fn zone_gap_flare(
    search: &TrackSearch<'_>,
    scale: &Scale,
    track: &Track,
    sheet: (usize, usize),
) -> Vec<RowRun> {
    let ink = &search.ink.ink;
    let (sheet_top, sheet_bottom) = sheet;
    let zone = ((sheet_bottom + 1 - sheet_top) as f64 * FLARE_ZONE_FRACTION).round() as usize;
    let lateral = scale.mm(FLARE_LATERAL_MM);
    let mut rows = Vec::new();
    for pair in track.runs.windows(2) {
        let in_zone = pair[1].y <= sheet_top + zone || pair[0].y + zone >= sheet_bottom + 1;
        if !in_zone || pair[1].y <= pair[0].y + 1 {
            continue;
        }
        let mut previous = pair[0];
        for y in pair[0].y + 1..pair[1].y {
            let predicted = fitted_center(track, y, scale);
            let mut merged: Option<RowRun> = None;
            let mut x = previous.left.saturating_sub(1);
            while x <= (previous.right + 1).min(ink.width() - 1) {
                if let Some(run) = run_at(ink, y, x) {
                    merged = Some(merged.map_or(run, |current| RowRun {
                        y,
                        left: current.left.min(run.left),
                        right: current.right.max(run.right),
                    }));
                    x = run.right + 1;
                } else {
                    x += 1;
                }
            }
            let Some(run) = merged.filter(|run| {
                (run.left as f64) >= predicted - lateral
                    && (run.right as f64) <= predicted + lateral
            }) else {
                break;
            };
            rows.push(run);
            previous = run;
        }
    }
    rows
}

/// A cap detached from its trunk: one component touching the head or tail
/// edge, inside the flare zone and lateral bound, whose rows straddle the
/// trunk's predicted centre within the collinear tolerance. Its measured rows
/// join the track; nothing else in its corridor does.
fn detached_cap(
    scale: &Scale,
    components: &ComponentMap,
    track: &Track,
    upward: bool,
    sheet: (usize, usize),
) -> Option<Vec<RowRun>> {
    let (sheet_top, sheet_bottom) = sheet;
    let zone = ((sheet_bottom + 1 - sheet_top) as f64 * FLARE_ZONE_FRACTION).round() as usize;
    let contact = scale.px(CONTACT_MM);
    let lateral = scale.mm(FLARE_LATERAL_MM);
    let tolerance = scale.mm(COLLINEAR_MM);
    let end = if upward { track.top() } else { track.bottom() };
    let candidate = components.components().iter().find(|component| {
        let at_edge = if upward {
            component.top <= sheet_top + contact
                && component.bottom < end
                && component.bottom <= sheet_top + zone
        } else {
            component.bottom + contact >= sheet_bottom
                && component.top > end
                && component.top + zone >= sheet_bottom + 1
        };
        if !at_edge {
            return false;
        }
        let middle = (component.top + component.bottom) / 2;
        let predicted = fitted_center(track, middle, scale);
        (component.left as f64) >= predicted - lateral
            && (component.right as f64) <= predicted + lateral
            && (component.left as f64) <= predicted + tolerance
            && (component.right as f64) >= predicted - tolerance
    })?;
    let mut rows = Vec::new();
    for y in candidate.top..=candidate.bottom {
        let mut left = None;
        let mut right = 0;
        for x in candidate.left..=candidate.right {
            if components.label_at(x, y) == candidate.label {
                left.get_or_insert(x);
                right = x;
            }
        }
        if let Some(left) = left {
            rows.push(RowRun { y, left, right });
        }
    }
    Some(rows)
}

/// Removes tracks whose support repeats a higher-priority track.
fn deduplicate(accepted: &mut Vec<OwnedTrack>, scale: &Scale) {
    let tolerance = scale.mm(1.0);
    let mut kept: Vec<OwnedTrack> = Vec::new();
    for candidate in accepted.drain(..) {
        let duplicate = kept.iter().any(|owner| {
            let overlap_top = owner.track.top().max(candidate.track.top());
            let overlap_bottom = owner.track.bottom().min(candidate.track.bottom());
            if overlap_bottom <= overlap_top
                || ((overlap_bottom - overlap_top) as f64) < candidate.track.span() as f64 * 0.5
            {
                return false;
            }
            let middle = (overlap_top + overlap_bottom) / 2;
            if (fitted_center(&owner.track, middle, scale)
                - fitted_center(&candidate.track, middle, scale))
            .abs()
                <= tolerance
            {
                return true;
            }
            // A verified outer punch-hole column or fused comb-binding band
            // subsumes narrower partial outer tracks inside its horizontal span.
            if owner.preserve_widths && owner.track.kind == candidate.track.kind {
                let owner_left = owner.track.runs.iter().map(|r| r.left).min().unwrap_or(0);
                let owner_right = owner.track.runs.iter().map(|r| r.right).max().unwrap_or(0);
                let cand_center = fitted_center(&candidate.track, middle, scale);
                return cand_center >= owner_left as f64 - tolerance
                    && cand_center <= owner_right as f64 + tolerance;
            }
            false
        });
        if !duplicate {
            kept.push(candidate);
        }
    }
    *accepted = kept;
}

/// A row interval the ribbon may own, or `None` for a protected row.
type RowInterval = (usize, Option<(usize, usize)>);

struct Protection {
    rows: Vec<RowInterval>,
    /// Per component label: authored ink the envelope may never cover.
    authored: Vec<bool>,
    /// The track's own runs, `(y, left, right_exclusive)`, on rows no glyph
    /// joins.
    unambiguous: Vec<(usize, usize, usize)>,
}

/// Per-row owned intervals of a track, with the proved antialiased shoulder,
/// and protected rows marked: glyphs and marks near the envelope, joined
/// ambiguous components, adjacent tone and manual protection.
fn protect_rows(
    search: &TrackSearch<'_>,
    color_model: Option<&PaperColorModel>,
    scale: &Scale,
    components: &ComponentMap,
    owned: &OwnedTrack,
    x_height: f64,
) -> Protection {
    let raw = search.raw;
    let ink = &search.ink.ink;
    let height = raw.height();
    let mut runs: Vec<RowRun> = owned.track.runs.clone();
    runs.extend(owned.flare.iter().copied());
    runs.sort_by_key(|run| run.y);
    runs.dedup_by_key(|run| run.y);
    let mut widths: Vec<usize> = owned.track.runs.iter().map(|run| run.width()).collect();
    widths.sort_unstable();
    let typical = widths[widths.len() / 2];
    let joined_excess = scale.px(0.5).max(2);
    let shoulder = |run: RowRun| {
        let mut left = run.left;
        if left > 0
            && f64::from(raw.get(left - 1, run.y))
                <= search.ink.paper.at(left - 1, run.y) - SHOULDER_CONTRAST
        {
            left -= 1;
        }
        let mut right = run.right + 1;
        if right < raw.width()
            && f64::from(raw.get(right, run.y))
                <= search.ink.paper.at(right, run.y) - SHOULDER_CONTRAST
        {
            right += 1;
        }
        (left, right)
    };
    // The track's own ink: each run's leading stroke, any parallel stroke of
    // the bundle tall enough to be an edge, and any component whose whole
    // bounding box sits inside the trunk's local envelope (unless a nearby
    // glyph-scale component outside the envelope places it on a textual row).
    let local_window = scale.px(FIT_BIN_MM).max((x_height * 2.0).ceil() as usize);
    let envelope = trunk_quantile_envelope(&owned.track, local_window, 1, 2);
    let inner_envelope = trunk_quantile_envelope(&owned.track, local_window, 1, 4);
    let interpolate_envelope = |env: &[(f64, f64)], y: usize| -> Option<(f64, f64)> {
        let trunk_runs = &owned.track.runs;
        if trunk_runs.is_empty() || y < trunk_runs[0].y || y > trunk_runs[trunk_runs.len() - 1].y {
            return None;
        }
        match trunk_runs.binary_search_by_key(&y, |run| run.y) {
            Ok(idx) => Some(env[idx]),
            Err(idx) => {
                let prev = idx.saturating_sub(1);
                let next = idx.min(trunk_runs.len() - 1);
                let (l0, r0) = env[prev];
                let (l1, r1) = env[next];
                let span = trunk_runs[next].y.saturating_sub(trunk_runs[prev].y);
                if span == 0 {
                    Some((l0, r0))
                } else {
                    let frac = (y - trunk_runs[prev].y) as f64 / span as f64;
                    Some((l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac))
                }
            }
        }
    };
    let envelope_at = |y: usize| interpolate_envelope(&envelope, y);
    let inner_envelope_at = |y: usize| interpolate_envelope(&inner_envelope, y);
    let tall_stroke = scale.mm(MIN_RIBBON_MM);
    let dash = scale.mm(MIN_DASH_MM).max(DASH_X_HEIGHTS * x_height);
    let textual_reach = (3.0 * x_height).ceil() as usize;
    let glyph_floor = (x_height * 0.3).max(2.0);
    let glyph_scale_check = |component: &scan_primitives::Component| {
        let h = (component.bottom + 1 - component.top) as f64;
        let w = (component.right + 1 - component.left) as f64;
        (h >= glyph_floor || w >= glyph_floor) && h < dash && w < dash
    };
    let enclosed_in_envelope = |component: &scan_primitives::Component| -> bool {
        let inside = (component.top..=component.bottom).all(|y| {
            envelope_at(y).is_some_and(|(el, er)| {
                (component.left as f64) >= el - 1.0 && (component.right as f64) <= er + 1.0
            })
        });
        if !inside {
            return false;
        }
        // Keep a component authored if a glyph-scale neighbour outside the
        // envelope shares its textual row.
        let on_textual_row = components.components().iter().any(|other| {
            other.label != component.label
                && glyph_scale_check(other)
                && other.bottom >= component.top
                && other.top <= component.bottom
                && other.right + textual_reach >= component.left
                && other.left <= component.right + textual_reach
                && envelope_at((other.top + other.bottom) / 2).is_none_or(|(el, er)| {
                    (other.left as f64) < el - 1.0 || (other.right as f64) > er + 1.0
                })
        });
        !on_textual_row
    };
    let mut is_track_label = vec![false; components.components().len() + 1];
    let mut candidate_labels: Vec<u32> = Vec::new();
    for run in &runs {
        for x in run.left..=run.right {
            let label = components.label_at(x, run.y);
            if label == 0 || is_track_label[label as usize] {
                continue;
            }
            if x == run.left || owned.preserve_widths {
                is_track_label[label as usize] = true;
            } else {
                candidate_labels.push(label);
            }
        }
    }
    candidate_labels.sort_unstable();
    candidate_labels.dedup();
    for label in candidate_labels {
        if is_track_label[label as usize] {
            continue;
        }
        let component = &components.components()[label as usize - 1];
        if (component.bottom + 1 - component.top) as f64 >= tall_stroke
            || enclosed_in_envelope(component)
        {
            is_track_label[label as usize] = true;
        }
    }
    let mut protected = vec![false; height];
    let mut joined = vec![false; height];
    // Ambiguous rows abstain a glyph's reach either way; beside a disjoint
    // mark only the resampling halo separates the envelope from it.
    let glyph_pad = x_height.ceil() as usize;
    let halo_pad = 2usize;
    let mut protect = |top: usize, bottom: usize, pad: usize| {
        for flag in &mut protected[top.saturating_sub(pad)..=(bottom + pad).min(height - 1)] {
            *flag = true;
        }
    };
    // A trunk row protruding sharply beyond its local trunk envelope is a
    // glyph joined to it, and so is a protruding run in a bridged gap. The
    // wedge a flare widens through toward its physical edge is the flare
    // itself. Measuring against the local envelope lets curved book-binding
    // shadows vary smoothly in width along the page without triggering false
    // glyph protections, while requiring dark core ink inside the protrusion
    // separates real joined glyphs from pale tonal shadow shoulders.
    let sheet = sheet_vertical_bounds(search.raw);
    let wedge = edge_wedge_rows(&runs, sheet, scale.px(CONTACT_MM), typical + joined_excess);
    // A one-pixel appendage can share the trunk's original 8-connected
    // label even when its own row contains no other part of the trunk.
    // Require a stable trunk on both sides of the junction. Raster stair
    // steps and edge chatter repeat across nearby rows; treating every
    // one-pixel difference as a mark would fragment real acquisition rails.
    let trunk = &owned.track.runs;
    let stable = scale.px(1.0);
    let has_stable_trunk = |rows: &[RowRun], anchor: RowRun| {
        rows.len() == stable
            && rows.last().unwrap().y + 1 - rows[0].y == stable
            && rows
                .iter()
                .all(|run| run.left == anchor.left && run.right == anchor.right)
    };
    for (index, before) in trunk.iter().enumerate().skip(stable - 1) {
        let y = before.y + 1;
        let after = trunk[index + 1..]
            .iter()
            .take(2)
            .position(|run| run.y == y + 1)
            .map(|offset| index + 1 + offset);
        let Some(after_index) = after else {
            continue;
        };
        let after = trunk[after_index];
        if before.width() != typical
            || typical > scale.px(1.0)
            || wedge.contains(&y)
            || !has_stable_trunk(&trunk[index + 1 - stable..=index], *before)
            || !trunk
                .get(after_index..after_index + stable)
                .is_some_and(|rows| has_stable_trunk(rows, *before))
        {
            continue;
        }
        let label = components.label_at(before.left, before.y);
        let darkest_trunk = (before.left..=before.right)
            .flat_map(|x| [raw.get(x, before.y), raw.get(x, after.y)])
            .min()
            .unwrap_or(0);
        if label != 0
            && label == components.label_at(after.left, after.y)
            && [before.left.checked_sub(1), Some(before.right + 1)]
                .into_iter()
                .flatten()
                .filter(|&x| x < raw.width())
                .any(|x| {
                    raw.get(x, y) <= darkest_trunk.saturating_add(APPENDAGE_CORE_TOLERANCE)
                        && components.label_at(x, y) == label
                        && components.label_at(x, before.y) != label
                        && components.label_at(x, after.y) != label
                })
        {
            protect(y, y, halo_pad);
            joined[y] = true;
        }
    }
    // A glyph joined to the trunk widens it over a glyph's height.
    // - On solid dark rails (`!track_is_tonal`, median gray < 160), keep the
    //   global typical-width rule (`width > typical + joined_excess`) so both
    //   ragged dark edges and densely set text crossing a thin rail stay
    //   identical to solid-rail baseline.
    // - On pale tonal binding shadows (`track_is_tonal`, median gray >= 160),
    //   a curved shadow swells gradually in width, so measure protrusion
    //   against the local inner-quantile envelope and require dark core ink
    //   (`<= 160`) per row before grouping so pale shadow shoulders and
    //   isolated stray specks do not split ownership ribbons.
    let mut trunk_hist = [0u32; 256];
    let mut trunk_pixel_count = 0u64;
    for run in &owned.track.runs {
        let raw_row = raw.row(run.y);
        let from = run.left.min(raw.width());
        let to = (run.right + 1).min(raw.width());
        for &v in &raw_row[from..to] {
            trunk_hist[usize::from(v)] += 1;
            trunk_pixel_count += 1;
        }
    }
    let trunk_median = {
        let target = trunk_pixel_count / 2;
        let mut seen = 0u64;
        let mut median = 0u8;
        for (gray, &count) in trunk_hist.iter().enumerate() {
            seen += u64::from(count);
            if seen > target {
                median = gray as u8;
                break;
            }
        }
        median
    };
    let dark_core_cutoff = ((search.ink.paper.sheet_paper - 95.0).round() as u8).clamp(80, 160);
    let track_is_tonal = trunk_median >= dark_core_cutoff;
    let excess = joined_excess as f64;
    // A tonal binding shadow can carry a dashed hairline fold crease along its
    // outer edge (1..=joined_excess px dark core with pale paper immediately
    // inboard). Require >= BINDING_MIN_SPAN_MM rows on that side before
    // exempting outer hairlines, so isolated thin glyphs stay protected.
    let has_edge_hairline = |y: usize, from: usize, to: usize, gap_on_right: bool| -> bool {
        let raw_row = raw.row(y);
        let end = to.min(raw.width());
        let mut bounds: Option<(usize, usize)> = None;
        for (offset, &v) in raw_row[from.min(end)..end].iter().enumerate() {
            if v <= dark_core_cutoff {
                let x = from + offset;
                bounds = Some(bounds.map_or((x, x), |(first, _)| (first, x)));
            }
        }
        let Some((first, last)) = bounds else {
            return false;
        };
        let has_inboard_gap = if gap_on_right {
            last + 1 < end && raw_row[last + 1] > dark_core_cutoff
        } else {
            first > from && raw_row[first - 1] > dark_core_cutoff
        };
        last + 1 - first <= joined_excess && has_inboard_gap
    };
    let min_crease_rows = scale.px(BINDING_MIN_SPAN_MM);
    let (left_has_crease, right_has_crease) =
        if track_is_tonal && owned.track.kind == TrackKind::Binding {
            let probe = joined_excess + 3;
            let (mut lc, mut rc) = (0usize, 0usize);
            for run in &owned.track.runs {
                lc += usize::from(has_edge_hairline(
                    run.y,
                    run.left,
                    (run.left + probe).min(run.right + 1),
                    true,
                ));
                rc += usize::from(has_edge_hairline(
                    run.y,
                    run.right.saturating_sub(probe - 1).max(run.left),
                    run.right + 1,
                    false,
                ));
            }
            (lc >= min_crease_rows, rc >= min_crease_rows)
        } else {
            (false, false)
        };
    let tonal_dark_protrusion = |y: usize, run: RowRun, el: f64, er: f64| -> bool {
        let raw_row = raw.row(y);
        let env_left = el.round().max(0.0) as usize;
        let env_right = er.round().max(0.0) as usize;
        let side_protrudes = |dist: f64, from: usize, to: usize, crease: bool, right_gap: bool| {
            dist > excess
                && from < to
                && raw_row[from..to.min(raw.width())]
                    .iter()
                    .any(|&v| v <= dark_core_cutoff)
                && !(crease && has_edge_hairline(y, from, to, right_gap))
        };
        side_protrudes(
            el - run.left as f64,
            run.left,
            env_left,
            left_has_crease,
            true,
        ) || side_protrudes(
            run.right as f64 - er,
            env_right + 1,
            run.right + 1,
            right_has_crease,
            false,
        )
    };
    // Even on a dark rail, a widening composed purely of pale GROW_CONTRAST
    // paper shading (where the seed-ink core itself stays within typical width)
    // is a soft gutter penumbra, not a joined printed glyph.
    let seed_span_exceeds = |y: usize, run: RowRun| -> bool {
        let row = raw.row(y);
        let sheet_paper = search.ink.paper.sheet_paper;
        let end = (run.right + 1).min(row.len());
        let mut first = None;
        let mut last = 0usize;
        for (x, &value) in row.iter().enumerate().take(end).skip(run.left.min(end)) {
            if value <= HARD_INK_SEED
                || f64::from(value) <= search.ink.paper.at(x, y).min(sheet_paper) - SEED_CONTRAST
            {
                first.get_or_insert(x);
                last = x;
            }
        }
        first.is_some_and(|start| last + 1 - start > typical + joined_excess)
    };
    let mut widened: Vec<usize> = if owned.preserve_widths {
        Vec::new()
    } else if track_is_tonal {
        owned
            .track
            .runs
            .iter()
            .zip(&inner_envelope)
            .filter_map(|(run, &(el, er))| {
                (!wedge.contains(&run.y) && tonal_dark_protrusion(run.y, *run, el, er))
                    .then_some(run.y)
            })
            .collect()
    } else {
        owned
            .track
            .runs
            .iter()
            .filter(|run| {
                run.width() > typical + joined_excess
                    && !wedge.contains(&run.y)
                    && seed_span_exceeds(run.y, **run)
            })
            .map(|run| run.y)
            .collect()
    };
    if !owned.preserve_widths {
        for pair in owned.track.runs.windows(2) {
            for y in pair[0].y + 1..pair[1].y {
                if wedge.contains(&y) {
                    continue;
                }
                let fraction = (y - pair[0].y) as f64 / (pair[1].y - pair[0].y) as f64;
                let centre = pair[0].center() + (pair[1].center() - pair[0].center()) * fraction;
                let column = centre.round().max(0.0) as usize;
                let mut gap_runs =
                    (column.saturating_sub(1)..=column + 1).filter_map(|x| run_at(ink, y, x));
                let (el, er) = inner_envelope_at(y).unwrap_or((
                    pair[0].left as f64 + (pair[1].left as f64 - pair[0].left as f64) * fraction,
                    pair[0].right as f64 + (pair[1].right as f64 - pair[0].right as f64) * fraction,
                ));
                let widened_gap = if track_is_tonal {
                    gap_runs.any(|run| tonal_dark_protrusion(y, run, el, er))
                } else {
                    gap_runs.any(|run| {
                        run.width() > typical + joined_excess && seed_span_exceeds(y, run)
                    })
                };
                if widened_gap {
                    widened.push(y);
                }
            }
        }
    }
    widened.sort_unstable();
    let sustained = ((x_height * 0.5).ceil() as usize).max(3);
    for (top, bottom) in row_groups(&widened, 2) {
        if bottom + 1 - top >= sustained {
            protect(top, bottom, glyph_pad);
            for flag in &mut joined[top..=bottom] {
                *flag = true;
            }
        }
    }
    for y in toned_rows(search, scale, &owned.track) {
        protect(y, y, glyph_pad);
        joined[y] = true;
    }
    let halo = scale.px(CLEARANCE_MM);
    let glyph_sized = |component: &scan_primitives::Component| {
        let component_height = (component.bottom + 1 - component.top) as f64;
        let component_width = (component.right + 1 - component.left) as f64;
        component_height >= glyph_floor || component_width >= glyph_floor
    };
    let neighbourhood = (x_height * 2.0).ceil() as usize;
    let track_left = runs.iter().map(|run| run.left).min().unwrap_or(0);
    let track_right = runs.iter().map(|run| run.right).max().unwrap_or(0);
    let (track_top, track_bottom) = (runs[0].y, runs[runs.len() - 1].y);
    // Components sitting wholly inside the trunk's interpolated envelope across
    // a bridged gap (e.g. a 1-px vertical tear fiber between two punch holes)
    // with no textual neighbour are part of the track, not authored text.
    if owned.bridge_chained_gaps {
        let burr_w = scale.mm(1.2).max(4.0);
        let burr_h = scale.mm(1.5).max(5.0);
        let burr_pad = scale.mm(1.0).max(3.0);
        for component in components.components() {
            if is_track_label[component.label as usize]
                || component.top < track_top
                || component.bottom > track_bottom
                || component.right < track_left.saturating_sub(halo)
                || component.left > track_right + halo
            {
                continue;
            }
            if enclosed_in_envelope(component) {
                is_track_label[component.label as usize] = true;
                continue;
            }
            if owned.preserve_widths {
                let cw = (component.right + 1 - component.left) as f64;
                let ch = (component.bottom + 1 - component.top) as f64;
                let near_envelope = cw <= burr_w
                    && ch <= burr_h
                    && (component.top..=component.bottom).all(|y| {
                        envelope_at(y).is_some_and(|(el, er)| {
                            (component.left as f64) >= el - burr_pad
                                && (component.right as f64) <= er + burr_pad
                        })
                    });
                if near_envelope {
                    let has_text_peer = components.components().iter().any(|other| {
                        other.label != component.label
                            && !is_track_label[other.label as usize]
                            && glyph_scale_check(other)
                            && other.bottom >= component.top
                            && other.top <= component.bottom
                            && other.right + textual_reach >= component.left
                            && other.left <= component.right + textual_reach
                            && envelope_at((other.top + other.bottom) / 2).is_none_or(|(el, er)| {
                                (other.left as f64) < el - burr_pad
                                    || (other.right as f64) > er + burr_pad
                            })
                    });
                    if !has_text_peer {
                        is_track_label[component.label as usize] = true;
                    }
                }
            }
        }
    }
    let is_track = |label: u32| is_track_label[label as usize];
    let reach = halo + neighbourhood;
    let nearby: Vec<&scan_primitives::Component> = components
        .components()
        .iter()
        .filter(|component| {
            !is_track(component.label)
                && component.right + reach >= track_left
                && component.left <= track_right + reach
                && component.bottom + reach >= track_top
                && component.top <= track_bottom + reach
        })
        .collect();
    let mut authored = vec![false; components.components().len() + 1];
    // Precompute the actual per-row X corridor within `halo` of any track run
    // so large L-shaped or U-shaped components (such as an outer scanner edge
    // joined to a horizontal platen bar) are checked by their actual pixels
    // rather than their page-spanning bounding box.
    let width = raw.width();
    let mut halo_band: Vec<Option<(usize, usize)>> = vec![None; height];
    for run in &runs {
        let lo_x = run.left.saturating_sub(halo);
        let hi_x = (run.right + halo).min(width - 1);
        let lo_y = run.y.saturating_sub(halo);
        let hi_y = (run.y + halo).min(height - 1);
        for slot in &mut halo_band[lo_y..=hi_y] {
            *slot = Some(match *slot {
                Some((l, r)) => (l.min(lo_x), r.max(hi_x)),
                None => (lo_x, hi_x),
            });
        }
    }
    let compact_limit = (4.0 * x_height).ceil().max(16.0) as usize;
    let component_has_pixel_in_box =
        |comp: &scan_primitives::Component, x0: usize, y0: usize, x1: usize, y1: usize| {
            let lx = comp.left.max(x0);
            let rx = comp.right.min(x1);
            let ty = comp.top.max(y0);
            let by = comp.bottom.min(y1);
            lx <= rx
                && ty <= by
                && (ty..=by).any(|y| (lx..=rx).any(|x| components.label_at(x, y) == comp.label))
        };
    for component in &nearby {
        let mut near_rows: Vec<usize> = Vec::new();
        for (cy, &band) in halo_band
            .iter()
            .enumerate()
            .take(component.bottom + 1)
            .skip(component.top)
        {
            let Some((x_lo, x_hi)) = band else {
                continue;
            };
            let lx = component.left.max(x_lo);
            let rx = component.right.min(x_hi);
            if lx <= rx && (lx..=rx).any(|x| components.label_at(x, cy) == component.label) {
                near_rows.push(cy);
            }
        }
        if near_rows.is_empty() {
            continue;
        }
        // An isolated speck is not authored; punctuation, an accent or a
        // diacritic sits within a glyph's reach of a textual row.
        let is_authored = glyph_sized(component)
            || nearby.iter().any(|other| {
                if other.label == component.label
                    || !glyph_sized(other)
                    || other.bottom + neighbourhood < component.top
                    || other.top > component.bottom + neighbourhood
                    || other.right + neighbourhood < component.left
                    || other.left > component.right + neighbourhood
                {
                    return false;
                }
                let other_compact = other.bottom + 1 - other.top <= compact_limit
                    && other.right + 1 - other.left <= compact_limit;
                other_compact
                    || component_has_pixel_in_box(
                        other,
                        component.left.saturating_sub(neighbourhood),
                        component.top.saturating_sub(neighbourhood),
                        (component.right + neighbourhood).min(width - 1),
                        (component.bottom + neighbourhood).min(height - 1),
                    )
            });
        if is_authored {
            authored[component.label as usize] = true;
            if component.bottom + 1 - component.top <= compact_limit {
                protect(component.top, component.bottom, halo_pad);
            } else {
                for (top, bottom) in row_groups(&near_rows, halo) {
                    protect(top, bottom, halo + halo_pad);
                }
            }
        }
    }
    // Authored ink anywhere the bridged envelope could reach.
    for component in &nearby {
        if glyph_sized(component) {
            authored[component.label as usize] = true;
        }
    }
    if let (Some(color), Some(model)) = (search.color, color_model) {
        for run in &runs {
            let (left, right) = shoulder(*run);
            if (left..right).any(|x| model.is_chromatic(color.get(x, run.y))) {
                protect(run.y, run.y, halo_pad);
                joined[run.y] = true;
            }
        }
    }
    if let Some(manual) = search.manual_protected {
        for run in &runs {
            let (left, right) = shoulder(*run);
            if (left.saturating_sub(halo)..(right + halo).min(manual.width()))
                .any(|x| manual.get(x, run.y))
            {
                protect(run.y, run.y, halo_pad);
                joined[run.y] = true;
            }
        }
    }
    let unambiguous = runs
        .iter()
        .filter(|run| !joined[run.y])
        .map(|run| (run.y, run.left, run.right + 1))
        .collect();
    let rows = runs
        .into_iter()
        .map(|run| {
            if protected[run.y] {
                (run.y, None)
            } else {
                (run.y, Some(shoulder(run)))
            }
        })
        .collect();
    Protection {
        rows,
        authored,
        unambiguous,
    }
}

/// Bounds `(start, end)` (inclusive) of the scanned sheet along one axis,
/// excluding uniform pure-white PDF canvas padding when a grayscale or color
/// scan is mounted inside a larger page box.
fn sheet_axis_bounds(
    len: usize,
    cross: usize,
    sample: impl Fn(usize, usize) -> u8,
) -> (usize, usize) {
    if len == 0 || cross == 0 {
        return (0, 0);
    }
    let max_pad = (len / 10).max(1);
    let canvas_min = (cross * 98) / 100;
    let sheet_min = cross / 2;
    let count = |i: usize, pred: fn(u8) -> bool| (0..cross).filter(|&j| pred(sample(i, j))).count();
    let is_canvas = |i: usize| count(i, |v| v >= 252) >= canvas_min;
    let is_sheet = |i: usize| count(i, |v| v < 250) >= sheet_min;
    let is_paper = |i: usize| count(i, |v| (120..250).contains(&v)) >= sheet_min;

    let mut start = 0usize;
    while start < max_pad && is_canvas(start) {
        start += 1;
    }
    if start > 0
        && (start >= len || !is_sheet(start) || !(start..=(start + 16).min(len - 1)).any(is_paper))
    {
        start = 0;
    }
    let mut end = len - 1;
    let min_end = len.saturating_sub(1 + max_pad);
    while end > min_end && is_canvas(end) {
        end -= 1;
    }
    if end < len - 1
        && (end <= start || !is_sheet(end) || !(end.saturating_sub(16)..=end).any(is_paper))
    {
        end = len - 1;
    }
    (start, end)
}

fn sheet_vertical_bounds(raw: &GrayImage) -> (usize, usize) {
    sheet_axis_bounds(raw.height(), raw.width(), |y, x| raw.get(x, y))
}

fn sheet_horizontal_bounds(raw: &GrayImage) -> (usize, usize) {
    sheet_axis_bounds(raw.width(), raw.height(), |x, y| raw.get(x, y))
}

/// Rows of a head or tail wedge: the contiguous, overlapping rows that run
/// inward from a physical edge contact while they stay wider than the trunk.
/// That is the connected widening run a flare traces back to its trunk.
fn edge_wedge_rows(
    runs: &[RowRun],
    sheet: (usize, usize),
    contact: usize,
    trunk: usize,
) -> Vec<usize> {
    let mut rows = Vec::new();
    let (sheet_top, sheet_bottom) = sheet;
    let zone = ((sheet_bottom + 1 - sheet_top) as f64 * FLARE_ZONE_FRACTION).round() as usize;
    let mut walk = |ordered: &mut dyn Iterator<Item = &RowRun>| {
        let mut previous: Option<RowRun> = None;
        let mut started = false;
        for run in ordered {
            match previous {
                None if run.y > sheet_top + contact && run.y + contact < sheet_bottom => return,
                Some(last)
                    if last.y.abs_diff(run.y) != 1
                        || run.left > last.right + 1
                        || last.left > run.right + 1
                        || (run.y > sheet_top + zone && run.y + zone < sheet_bottom + 1) =>
                {
                    return
                }
                _ => {}
            }
            previous = Some(*run);
            if run.width() <= trunk {
                // A faint tip at the very edge may precede the wedge.
                let at_edge = run.y <= sheet_top + contact || run.y + contact >= sheet_bottom;
                if started || !at_edge {
                    return;
                }
                continue;
            }
            started = true;
            rows.push(run.y);
        }
    };
    walk(&mut runs.iter().filter(|run| run.y <= sheet_top + zone));
    walk(
        &mut runs
            .iter()
            .rev()
            .filter(|run| run.y + zone >= sheet_bottom + 1),
    );
    rows
}

/// Splits owned rows into ribbons at protected rows and long gaps.
fn split_ribbons(
    rows: &[RowInterval],
    scale: &Scale,
    max_gap_mm: f64,
) -> Vec<Vec<(usize, usize, usize)>> {
    let max_gap = scale.px(max_gap_mm);
    let minimum = scale.px(MIN_RIBBON_PIECE_MM);
    let mut ribbons: Vec<Vec<(usize, usize, usize)>> = Vec::new();
    let mut current: Vec<(usize, usize, usize)> = Vec::new();
    for &(y, interval) in rows {
        match interval {
            None => {
                if !current.is_empty() {
                    ribbons.push(std::mem::take(&mut current));
                }
            }
            Some((left, right)) => {
                if current.last().is_some_and(|last| y > last.0 + max_gap) {
                    ribbons.push(std::mem::take(&mut current));
                }
                current.push((y, left, right));
            }
        }
    }
    if !current.is_empty() {
        ribbons.push(current);
    }
    ribbons.retain(|ribbon| {
        ribbon.last().map_or(0, |last| last.0) + 1 - ribbon.first().map_or(0, |first| first.0)
            >= minimum
    });
    ribbons
}

/// Covering knots for one ribbon. Each knot's interval is the union of the
/// rows of its two neighbouring segments, so linear interpolation covers
/// every measured row. The decoded envelope is then verified on every row it
/// covers: the first row where it would touch authored ink is returned, and
/// the caller splits the ribbon there.
fn fit_knots(
    search: &TrackSearch<'_>,
    color_model: Option<&PaperColorModel>,
    components: &ComponentMap,
    authored: &[bool],
    rows: &[(usize, usize, usize)],
) -> Result<Vec<Knot>, usize> {
    let (width, height) = (search.raw.width(), search.raw.height());
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return Err(0);
    };
    let (first, last) = (first.0, last.0);
    if last <= first {
        return Err(first);
    }
    // Knots sit on measured rows, so every knot's window holds support even
    // where the ribbon bridges a short unsupported gap.
    let count = MAX_RIBBON_KNOTS
        .min((last - first) / 8 + 2)
        .min(rows.len())
        .max(2);
    let mut positions: Vec<usize> = (0..count)
        .map(|index| rows[(rows.len() - 1) * index / (count - 1)].0)
        .collect();
    positions.dedup();
    let count = positions.len();
    if count < 2 {
        return Err(first);
    }
    let interval_between = |from: usize, to: usize| {
        rows.iter().filter(|row| row.0 >= from && row.0 <= to).fold(
            None::<(usize, usize)>,
            |acc, row| {
                Some(acc.map_or((row.1, row.2), |(left, right)| {
                    (left.min(row.1), right.max(row.2))
                }))
            },
        )
    };
    let mut knots = Vec::with_capacity(count);
    for (index, &y) in positions.iter().enumerate() {
        let from = positions[index.saturating_sub(1)];
        let to = positions[(index + 1).min(count - 1)];
        let Some((left, right)) = interval_between(from, to) else {
            return Err(y);
        };
        knots.push(Knot {
            y: quantize_row(y, height),
            left: quantize_left(left, width),
            right: quantize_right(right, width),
        });
    }
    knots.dedup_by_key(|knot| knot.y);
    if knots.len() < 2 {
        return Err(first);
    }
    let ink = &search.ink.ink;
    for y in 0..height {
        if let Some((start, end)) = ribbon_columns_at(&knots, y, width, height) {
            for x in start..end {
                let chromatic = search
                    .color
                    .zip(color_model)
                    .is_some_and(|(color, model)| model.is_chromatic(color.get(x, y)));
                if chromatic || ink.get(x, y) && authored[components.label_at(x, y) as usize] {
                    return Err(y);
                }
            }
        }
    }
    Ok(knots)
}

#[cfg(test)]
#[path = "vertical_tracks_tests.rs"]
mod tests;
