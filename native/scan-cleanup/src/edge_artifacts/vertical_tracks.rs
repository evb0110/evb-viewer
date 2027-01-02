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
/// How far a leaning outer strip is followed past its corridor.
const OUTER_LEAN_MM: f64 = 4.0;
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
/// Overall hit-share floor for a binding track whose central core reaches
/// `MIN_HIT_SHARE` across at least `minimum_span` despite sparse fading ends.
const MIN_DENSE_CORE_TRACK_SHARE: f64 = 0.45;
const MIN_CLEAR_SHARE: f64 = 0.80;
const CLEARANCE_MM: f64 = 1.0;
const CONTACT_MM: f64 = 3.0;
const THIN_RULE_MM: f64 = 1.0;
const FLARE_ZONE_FRACTION: f64 = 0.10;
const FLARE_LATERAL_MM: f64 = 8.0;
/// Certified book-binding shadows flare wider and start further from the head
/// and tail edges than outer leaf-edge lines.
const BINDING_FLARE_ZONE_FRACTION: f64 = 0.20;
const BINDING_FLARE_LATERAL_MM: f64 = 12.0;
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
/// Physical x-heights of type in which the outer zones trust the declared
/// resolution.
const ZONE_X_HEIGHT_MM: (f64, f64) = (0.7, 5.0);
/// Stretch of a binding bar its width is measured over, beside a leaf's edge.
const BAR_STEP_MM: f64 = 2.0;
const DASH_X_HEIGHTS: f64 = 2.5;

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
    pub allow_divider: bool,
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
    pub(crate) divider: Divider,
    /// Rows `(y, left, right_exclusive)` of every qualified track, including
    /// rows where removal abstains beside a disjoint glyph, but never a row a
    /// glyph joins. A cut through them crosses acquisition ink only.
    track_support: Vec<(usize, usize, usize)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Divider {
    pub(crate) divider_x: Option<f64>,
    pub(crate) core: std::ops::Range<usize>,
    divider_rows: Vec<RowInterval>,
    native: Option<(usize, Vec<std::ops::Range<usize>>)>,
    tilt: f64,
    retain_shoulders: bool,
    pub(crate) clear: Vec<(usize, usize)>,
}

impl Divider {
    // Keep only the contiguous dark run at the fitted axis on each source row.
    pub(crate) fn check_source(
        &mut self,
        ink: &LocalInk,
        sw: usize,
        sh: usize,
        pixel: impl Fn(usize, usize) -> [u8; 3],
    ) {
        let (w, h) = (ink.ink.width(), ink.ink.height());
        let mut widths = vec![0; h];
        let mut native = vec![0..0; sh];
        for (y, limit) in native.iter_mut().enumerate() {
            let row = y * h / sh;
            let Some((a, b)) = self.divider_rows[row].1 else {
                continue;
            };
            let left = a.saturating_sub(4) * sw / w;
            let right = ((b + 4).min(w) * sw).div_ceil(w);
            // A printed stroke can lose its chroma when the grid averages a cell.
            let proposed = a * sw / w..(b * sw).div_ceil(w);
            let mut chromatic = false;
            let line: Vec<_> = (left..right)
                .map(|x| {
                    let rgb @ [r, g, b] = pixel(x, y);
                    chromatic |= proposed.contains(&x) && is_raw_chromatic(rgb);
                    r.min(g).min(b)
                })
                .collect();
            let mid = (a + b) * sw / (2 * w) - left;
            let mut l = mid;
            let mut r = mid;
            while l > 0 && line[l - 1] < 128 {
                l -= 1;
            }
            while r < line.len() && line[r] < 128 {
                r += 1;
            }
            let paper = ink.paper.at(a, row);
            // Estimate the noise floor from nearby paper, excluding the edge itself.
            let floor = line
                .iter()
                .enumerate()
                .filter_map(|(i, &p)| {
                    ((i + 1 < l || i > r) && f64::from(p) > paper - SEED_CONTRAST).then_some(p)
                })
                .min()
                .unwrap_or(paper as u8);
            let clean = !chromatic
                && l > 0
                && r < line.len()
                && line[mid] < 128
                && line[l - 1].min(line[r]).saturating_add(12) >= floor
                && (l < 2 || line[l - 2] >= 128)
                && (r + 1 == line.len() || line[r + 1] >= 128);
            // Intersect all native scanlines of the cell. Round both edges inward.
            let start = a.max(((left + l) * w).div_ceil(sw));
            let end = b.min((left + r) * w / sw);
            self.divider_rows[row].1 = (clean && start < end).then_some((start, end));
            // Interpolated knots must stay inside both the dark run and the colour check.
            *limit = (left + l).max(proposed.start)..(left + r).min(proposed.end);
            widths[row] = widths[row].max(r - l);
        }
        // A single stair step may move by one grid cell. Sustained widening is a contact.
        let mut sorted: Vec<_> = widths.iter().copied().filter(|&n| n > 0).collect();
        sorted.sort_unstable();
        let typical = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
        for (y, span) in &mut self.divider_rows {
            let y = *y;
            if widths[y] > typical
                && (widths[y] > typical + sw.div_ceil(w)
                    || y > 0 && widths[y - 1] > typical
                    || y + 1 < h && widths[y + 1] > typical)
            {
                *span = None;
            }
        }
        self.native = Some((sw, native));
        self.clear
            .retain(|&(x, y)| self.divider_rows[y].1.is_some_and(|(a, b)| a <= x && x < b));
    }

    pub(crate) fn beside_cut(
        mut self,
        cut: usize,
        ink: &BinaryImage,
        dpi: f64,
        keep: Option<&BinaryImage>,
    ) -> (Vec<Vec<Knot>>, bool) {
        let scale = Scale {
            px_per_mm: dpi / 25.4,
        };
        for (y, span) in &mut self.divider_rows {
            *span = span.filter(|&(a, b)| {
                let stroke = run_at(ink, *y, (a + b) / 2);
                let mut gap = cut.min(b)..cut.max(a);
                gap.len() <= scale.px(CONTACT_MM)
                    && gap.all(|x| {
                        !keep.is_some_and(|m| m.get(x, *y))
                            && (!ink.get(x, *y)
                                || stroke.is_some_and(|r| r.left <= x && x <= r.right))
                    })
            });
        }

        // Preserve an independently owned full track when the cut grazes its outer edge.
        self.retain_shoulders |=
            !self.core.contains(&cut) && (0..ink.height()).any(|y| ink.get(cut, y));
        let mut pieces = fit_divider(&self, ink.width(), &scale);
        // Quantized knots can round outward differently at source resolution.
        if let Some((width, limits)) = &self.native {
            let height = limits.len();
            pieces.retain(|knots| {
                limits.iter().enumerate().all(|(y, limit)| {
                    ribbon_columns_at(knots, y, *width, height).is_none_or(|(a, b)| {
                        self.divider_rows[y * ink.height() / height].1.is_some()
                            && limit.start <= a
                            && b <= limit.end
                    })
                })
            });
        }
        (pieces, self.retain_shoulders)
    }
}

impl VerticalOwnership {
    pub(crate) fn from_ribbons(ribbons: Vec<Vec<Knot>>) -> Self {
        Self {
            ribbons,
            ..Self::default()
        }
    }

    /// Candidates arrive in priority order. Emit in wire order only after
    /// reserving the winning pieces and removing duplicate coverage.
    fn select(&mut self, candidates: impl IntoIterator<Item = Vec<Knot>>) {
        self.ribbons = candidates.into_iter().take(MAX_OWNERSHIP_RIBBONS).collect();
        self.ribbons.sort_by_key(|r| (r[0].y, r[0].left));
    }

    pub(crate) fn adopt_divider(
        &mut self,
        (pieces, retain): (Vec<Vec<Knot>>, bool),
        width: usize,
        height: usize,
    ) {
        let mut ordinary = std::mem::take(&mut self.ribbons);
        ordinary.retain(|r| {
            let mut total = 0;
            let mut common = 0;
            for (y, (a, b)) in (0..height)
                .filter_map(|y| ribbon_columns_at(r, y, width, height).map(|span| (y, span)))
            {
                total += 1;
                common += usize::from(pieces.iter().any(|p| {
                    ribbon_columns_at(p, y, width, height).is_some_and(|(l, r)| a < r && l < b)
                }));
            }
            2 * common < total || common == height && retain
        });
        self.select(ordinary.into_iter().chain(pieces));
    }

    /// Add cut-only support after the discard interval has been checked.
    pub(crate) fn add_cut_support(&self, mask: &mut BinaryImage) {
        for &(y, left, right) in &self.track_support {
            for x in left..right {
                mask.set(x, y, true);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn cutter_support_mask(&self, width: usize, height: usize) -> BinaryImage {
        let mut mask = self.mask(width, height);
        self.add_cut_support(&mut mask);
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
pub(crate) fn measure_tracks(search: &TrackSearch<'_>) -> VerticalOwnership {
    let (width, height) = (search.raw.width(), search.raw.height());
    if width < 32 || height < 32 {
        return Default::default();
    }
    let scale = Scale {
        px_per_mm: search.dpi.max(1.0) / 25.4,
    };
    let corridors = corridors(search, &scale);
    if corridors.is_empty() {
        return Default::default();
    }
    let components = ComponentMap::from_binary(&search.ink.ink);
    let mut tracks = Vec::new();
    for &(start, end, kind) in &corridors {
        tracks.extend(link_tracks(search, &scale, start, end, kind));
    }
    let x_height = search
        .x_height_px
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or_else(|| scale.mm(DEFAULT_X_HEIGHT_MM));
    let tracks = chain_collinear(tracks, &scale, height, x_height);
    let mut accepted: Vec<OwnedTrack> = tracks
        .into_iter()
        .filter_map(|track| qualify(search, &scale, &components, track, x_height))
        .collect();
    accepted.sort_by(|a, b| b.priority.total_cmp(&a.priority));
    deduplicate(&mut accepted, &scale);
    let color_model = search
        .color
        .map(|color| PaperColorModel::estimate(search.raw, color));
    let mut ribbons: Vec<(f64, Vec<Knot>)> = Vec::new();
    let mut owner = VerticalOwnership::default();
    // Between the leaves a bar under the book is a slit. A divider fitted there
    // would replace the whole bar by the width of that slit.
    if !accepted.iter().any(OwnedTrack::is_bar) {
        divider_core(
            search,
            &components,
            x_height,
            &scale,
            color_model.as_ref(),
            &mut owner.divider,
        );
    }
    // A uniform full-height rule needs a nearby independent seam.
    // The sheet midpoint alone cannot corroborate a displaced line.
    accepted.retain(|t| {
        let runs = &t.track.runs;
        t.track.kind != TrackKind::Binding
            || runs.len() != height
            || runs.iter().any(|r| r.width() != runs[0].width())
            || search.seam_supported
                && search.binding_hints.first().is_some_and(|x| {
                    (runs[height / 2].center() - x).abs() <= binding_reach(width, search.dpi)
                })
    });
    // Ink an accepted track stands on is acquisition ink, never authored ink
    // beside another track: a scan's bottom bar joined to its side rail is one
    // component whose box spans the sheet.
    let mut acquisition_labels = vec![false; components.components().len() + 1];
    for track in &accepted {
        for run in &track.track.runs {
            acquisition_labels[components.label_at(run.left, run.y) as usize] = true;
        }
    }
    acquisition_labels[0] = false;
    for track in &accepted {
        let Protection {
            mut rows,
            near_print,
            authored,
            unambiguous,
        } = protect_rows(
            search,
            color_model.as_ref(),
            &scale,
            &components,
            &acquisition_labels,
            track,
            x_height,
        );
        for (y, span) in &mut rows {
            if near_print[*y] {
                *span = None;
            }
        }
        owner.track_support.extend(unambiguous);
        let mut chain_gaps: Vec<(usize, usize)> = track
            .track
            .segments
            .windows(2)
            .map(|pair| (pair[0].1, pair[1].0))
            .collect();
        chain_gaps.extend(track.cap_gaps.iter().copied());
        let mut pending = split_ribbons(&rows, &chain_gaps, &scale);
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
                    let remaining: Vec<RowInterval> = ribbon_rows
                        .into_iter()
                        .map(|(y, l, r)| (y, (y.abs_diff(row) > pad).then_some((l, r))))
                        .collect();
                    // A sparse ribbon may have no sample in the excluded band.
                    let split = remaining.partition_point(|&(y, _)| y < row);
                    for side in [&remaining[..split], &remaining[split..]] {
                        pending.extend(split_ribbons(side, &chain_gaps, &scale));
                    }
                }
                Err(_) => {}
            }
        }
    }
    // An outer acquisition zone owns its side whole, so a track ribbon inside
    // it adds nothing and the zones always keep their places under the cap.
    let beyond_leaf: Vec<(usize, usize)> = accepted
        .iter()
        .flat_map(|track| track.beyond_leaf.iter().copied())
        .collect();
    let zones = outer_zones(
        search,
        &scale,
        &components,
        color_model.as_ref(),
        &ribbons,
        &beyond_leaf,
    );
    let inside = |zone: &[Knot], knots: &[Knot]| {
        let (first, last) = (zone[0], zone[zone.len() - 1]);
        knots.iter().all(|knot| {
            knot.left >= first.left.saturating_sub(1)
                && knot.right <= first.right.saturating_add(1)
                && knot.y >= first.y
                && knot.y <= last.y
        })
    };
    ribbons.retain(|(_, knots)| !zones.iter().any(|zone| inside(zone, knots)));
    ribbons.sort_by(|a, b| b.0.total_cmp(&a.0));
    owner.select(
        zones
            .into_iter()
            .chain(ribbons.into_iter().map(|(_, knots)| knots))
            .take(8),
    );
    owner
}

/// Vote with packed starts of consecutive black pixels. A connected letter
/// adds possible lines on its own rows but cannot cancel a binding vote.
fn core_line(search: &TrackSearch<'_>, k: usize, coverage: f64) -> Option<(usize, i32)> {
    let (w, h) = (search.raw.width(), search.raw.height());
    if h > 4096 || w > 8192 {
        return None;
    }
    let lo = w * 44 / 100;
    let hi = w - lo;
    let pad = h * 3 / 100 + 2;
    let mut starts = Vec::new();
    for y in 0..h {
        let row = &search.raw.row(y)[lo - pad..hi + pad];
        for (i, window) in row.windows(k).enumerate() {
            if i % 32 == 0 {
                starts.push((y, lo - pad + i + k / 2, 0u32));
            }
            if window.iter().all(|&p| p < 128) {
                starts.last_mut()?.2 |= 1 << (i % 32);
            }
        }
    }
    starts.retain(|r| r.2 != 0);
    let mut votes = vec![0usize; w];
    let mut best = (0, 0, 0);
    for slope in (-30i32..=30)
        .step_by(5)
        .chain((-30i32..=30).filter(|s| s % 5 != 0))
    {
        votes.fill(0);
        for &(y, base, mut bits) in &starts {
            let shift = (slope as f64 * (y as f64 - h as f64 * 0.5) / 1000.0).round() as isize;
            while bits != 0 {
                let i = base + bits.trailing_zeros() as usize;
                votes[i.saturating_add_signed(-shift)] += 1;
                bits &= bits - 1;
            }
        }
        for (x, &hits) in votes.iter().enumerate().take(hi).skip(lo) {
            if hits > best.0 {
                best = (hits, x, slope);
            }
        }
        if best.0 == h {
            break;
        }
    }
    (best.0 as f64 >= coverage * h as f64).then_some((best.1, best.2))
}

fn divider_core(
    search: &TrackSearch<'_>,
    map: &ComponentMap,
    x_height: f64,
    scale: &Scale,
    color: Option<&PaperColorModel>,
    owner: &mut Divider,
) -> Option<()> {
    use crate::calibration::DIVIDER_MAX_WIDTH;
    let (width, height) = (search.raw.width(), search.raw.height());
    let (w, h) = (width as f64, height as f64);
    if !search.allow_divider || w < 1.15 * h || search.binding_hints.is_empty() {
        return None;
    }
    let pixels = |n: f64| (n * search.dpi / 150.0).round().max(2.0) as usize;
    let (axis, slope) =
        core_line(search, pixels(3.0), 0.60).or_else(|| core_line(search, pixels(2.0), 0.85))?;
    let center = |y: usize| {
        axis.saturating_add_signed((slope as f64 * (y as f64 - h * 0.5) / 1000.0).round() as isize)
    };
    let x = axis as f64 + 0.5;
    if search.seam_supported
        && (search.binding_hints[0] - x).abs() > binding_reach(width, search.dpi)
    {
        return None;
    }
    let runs: Vec<_> = (0..height)
        .filter_map(|y| run_at(&search.ink.ink, y, center(y)))
        .collect();
    let (first, last) = (runs.first()?.y, runs.last()?.y);
    let mut widths: Vec<_> = runs.iter().map(|r| r.width()).collect();
    let typical = *widths.select_nth_unstable(runs.len() / 2).1;
    if typical < pixels(4.0)
        || typical > scale.px(MAX_TRUNK_RUN_MM)
        || typical as f64 > w * DIVIDER_MAX_WIDTH
    {
        return None;
    }
    if !search.seam_supported && widths.iter().all(|&n| n == typical) && runs.len() == height {
        return None;
    }
    if first != 0
        || last + 1 != height
        || search.raw.get(center(0), 0) >= 128
        || search.raw.get(center(last), last) >= 128
    {
        return None;
    }
    let track = Track {
        kind: TrackKind::Binding,
        runs,
        segments: vec![(first, last)],
    };
    if paired_border(search, map, &track, scale) || has_junction_rule(search, scale, &track, true) {
        return None;
    }
    let mut glyphs = [0; 2];
    let mut plate = [false; 2];
    for c in map.components() {
        if c.left as f64 <= x && c.right as f64 >= x {
            continue;
        }
        let side = usize::from(c.left as f64 > x);
        glyphs[side] += usize::from(crate::content::is_glyph_sized(c, x_height));
        plate[side] |= (c.right - c.left) as f64 > w * 0.2 && (c.bottom - c.top) as f64 > h * 0.3;
    }
    if !((glyphs[0] >= 8 && (glyphs[1] >= 8 || plate[1])) || (glyphs[1] >= 8 && plate[0])) {
        return None;
    }
    let owned = OwnedTrack {
        beyond_leaf: vec![],
        track,
        flare: vec![],
        cap_gaps: vec![],
        priority: f64::INFINITY,
    };
    let labels = vec![false; map.components().len() + 1];
    let protection = protect_rows(search, color, scale, map, &labels, &owned, x_height);
    let track = &owned.track;
    // A long attached rule may dominate even the whole-sheet median.
    let runs = &track.runs;
    let plain = runs.iter().filter(|r| r.width() == typical);
    let y0 = plain.clone().map(|r| r.y).sum::<usize>() as f64 / plain.clone().count() as f64;
    let (xy, yy) = plain.fold((0., 0.), |(xy, yy), r| {
        let dy = r.y as f64 - y0;
        (xy + dy * r.center(), yy + dy * dy)
    });
    let tilt = (1000. * xy / yy.max(1.)).round().clamp(-30., 30.);
    let shift = |y: usize| tilt * y as f64 / 1000.;
    let edges = |band: &[RowRun]| {
        let edge = |get: fn(&RowRun) -> usize, q: usize| {
            let mut offsets: Vec<_> = band
                .iter()
                .map(|r| get(r) as f64 - shift(r.y).round())
                .collect();
            offsets.sort_unstable_by(f64::total_cmp);
            offsets[band.len() * q / 4]
        };
        (edge(|r| r.left, 3), edge(|r| r.right + 1, 1))
    };
    let (mut l, mut r) = edges(runs);
    // An independently owned full track may keep its own shoulders
    // only when both edges vary throughout. A stable edge can carry
    // an attached rule, so the narrower trial must prevail there.
    owner.retain_shoulders = true;
    // A sustained narrower width in any height band limits the whole ribbon.
    for band in runs.chunks(height.div_ceil(16)) {
        let span = band[band.len() / 2].width();
        let stable = band.iter().filter(|a| a.width() == span).count();
        owner.retain_shoulders &= stable * 10 < band.len() * 9
            && band.iter().any(|a| a.left != band[0].left)
            && band.iter().any(|a| a.right != band[0].right);
        if span < typical && stable * 10 >= band.len() * 9 {
            let (a, b) = edges(band);
            l = l.max(a);
            r = r.min(b);
        }
    }
    if r - l < 2. {
        return None;
    }
    let core = |y| (l + shift(y).round()) as usize..(r + shift(y).round()) as usize;
    let envelope = trunk_quantile_envelope(track, pixels(20.), 1, 2);
    let mut rows: Vec<RowInterval> = (0..height).map(|y| (y, None)).collect();

    let mut cut = vec![0..0; height];
    let eligible = |x, y| {
        !protection.authored[map.label_at(x, y) as usize]
            && !search.manual_protected.is_some_and(|m| m.get(x, y))
    };
    // Contacts never support a cut. Only independently cleared rows may lose ink.
    for (i, run) in track.runs.iter().enumerate() {
        let y = run.y;
        let band = core(y);
        let (a, b) = envelope[i];
        let contact = run.width() as f64 > b - a + 3.;
        if contact
            && (y == first || y == last || run.left + 3 < a as usize && run.right > b as usize + 3)
        {
            continue;
        }
        let Some((lo, hi)) = protection.rows[i].1 else {
            continue;
        };
        let start = run.left.max(band.start).max(lo);
        let end = (run.right + 1).min(band.end).min(hi);
        if !contact {
            cut[y] = start..end;
        }
        // Allow a one-cell stair step beside print, but only own the fitted core.
        if protection.near_print[y] && (run.left + 1 < band.start || run.right > band.end) {
            continue;
        }
        let (start, end) = if !contact && !protection.near_print[y] && owner.retain_shoulders {
            (
                run.left.max(lo).max((a as usize).saturating_sub(1)),
                (run.right + 1).min(hi).min(b as usize + 2),
            )
        } else {
            (start, end)
        };
        if start < end {
            rows[y].1 = Some((start, end));
        }
    }
    owner.core = core(height / 2);
    // Only blank paper can bridge a break. Recheck the decoded line
    // against the same row limits as on either side.
    let colors = search.color.zip(color);
    for (y, span) in &mut rows {
        let blank = |x| !search.ink.ink.get(x, *y) && search.raw.get(x, *y) >= 128;
        let range = core(*y);
        if span.is_none() && range.clone().all(blank) {
            *span = Some((range.start, range.end));
        }
        *span = span.filter(|&(a, b)| {
            (a..b).all(|x| {
                eligible(x, *y)
                    && !colors.is_some_and(|(im, model)| model.is_chromatic(im.get(x, *y)))
            })
        });
        if let Some((l, r)) = *span {
            for x in l..r {
                if cut[*y].contains(&x)
                    && search.raw.get(x, *y) < 128
                    && !search
                        .color
                        .is_some_and(|im| is_raw_chromatic(im.get(x, *y)))
                {
                    owner.clear.push((x, *y));
                }
            }
        }
    }
    // A straight rule embedded in aligned columns cannot prove a seam.
    let aligned = |r: &&RowRun| {
        let (a, b) = (r.left as isize, r.right as isize + 1);
        !clear_strip(&search.ink.ink, r.y, a - 3, a) && !clear_strip(&search.ink.ink, r.y, b, b + 3)
    };
    if runs
        .iter()
        .all(|r| r.left == runs[0].left || r.right == runs[0].right)
        && runs.iter().filter(aligned).count() * 3 > height
    {
        *owner = Divider::default();
        return None;
    }
    owner.divider_x = Some((l + r) * 0.5 + shift(height / 2));
    owner.tilt = tilt;
    owner.divider_rows = rows;
    Some(())
}

fn fit_divider(owner: &Divider, width: usize, scale: &Scale) -> Vec<Vec<Knot>> {
    let rows = &owner.divider_rows;
    let height = rows.len();
    let w = width as f64;
    let shift = |y: usize| owner.tilt * y as f64 / 1000.;
    let mut candidates = Vec::new();
    let mut pieces = split_ribbons(rows, &[], scale);
    let mut examined = 0;
    for _ in 0..64 {
        pieces.sort_unstable_by_key(Vec::len);
        let Some(mut piece) = pieces.pop() else { break };
        examined += piece.len();
        if examined > 32768 {
            return vec![];
        }
        if piece.len() < scale.px(MIN_RIBBON_PIECE_MM).max(2) {
            continue;
        }
        // Intersect the row limits in the tilted frame, then verify the decoded strip.
        let (mut a, mut b) = (0.0_f64, w);
        for &(row, left, right) in &piece {
            a = a.max(left as f64 - shift(row));
            b = b.min(right as f64 - shift(row));
        }
        let knots = [piece[0].0, piece[piece.len() - 1].0].map(|y| Knot {
            y: quantize_row(y, height),
            left: ((a + shift(y)) * 65535. / w).ceil() as u16,
            right: ((b + shift(y)) * 65535. / w).floor() as u16,
        });
        let failed = piece.iter().any(|&(y, left, right)| {
            !ribbon_columns_at(&knots, y, width, height)
                .is_some_and(|(start, end)| left <= start && end <= right)
        });
        if failed || knots.iter().any(|k| k.left >= k.right) {
            pieces.push(piece.split_off(piece.len() / 2));
            pieces.push(piece);
        } else {
            candidates.push(knots.to_vec());
        }
    }
    if !pieces.is_empty() {
        return vec![];
    }
    candidates.sort_by_key(|r| std::cmp::Reverse(r[r.len() - 1].y - r[0].y));
    candidates.truncate(MAX_OWNERSHIP_RIBBONS);
    candidates
}

/// The outer acquisition zone of each side as one ribbon: the outer sides of
/// the leaves first, then head and tail, where the side zones and binding
/// tracks cross. A leaf that lies inside the sheet turns its corners on the
/// rows in `beyond_leaf`.
fn outer_zones(
    search: &TrackSearch<'_>,
    scale: &Scale,
    components: &ComponentMap,
    color_model: Option<&PaperColorModel>,
    tracks: &[(f64, Vec<Knot>)],
    beyond_leaf: &[(usize, usize)],
) -> Vec<Vec<Knot>> {
    use outer_zone::{outer_zone, Side};
    // The zone measures physical structures in millimetres. A page whose own
    // type measures an implausible x-height has a wrong declared resolution,
    // and then no millimetre on it can be trusted. The shortest plausible
    // type measures four pixels on a 150 dpi grid.
    if search.x_height_px.is_some_and(|x_height| {
        !(scale.px(ZONE_X_HEIGHT_MM.0) as f64..=scale.mm(ZONE_X_HEIGHT_MM.1)).contains(&x_height)
    }) {
        return Vec::new();
    }
    let width = search.raw.width();
    let (left, right) = sheet_horizontal_bounds(search.raw);
    let (top, bottom) = sheet_vertical_bounds(search.raw);
    if right <= left || bottom <= top {
        return Vec::new();
    }
    let sheet = (left, right, top, bottom);
    // Each side excuses a turn at a sheet corner. Together four such turns
    // can be a printed frame. Count the nested perimeters of one connected
    // mark: the outside must be complete, and only the innermost pixel of
    // the stroke may vary. An open edge or a thick scanner bed still goes.
    let contact = scale.px(CONTACT_MM);
    let mut authored = vec![false; components.components().len() + 1];
    'mark: for c in components.components() {
        if c.left > left + contact
            || c.right + contact < right
            || c.top > top + contact
            || c.bottom + contact < bottom
        {
            continue;
        }
        let (w, h) = (c.right + 1 - c.left, c.bottom + 1 - c.top);
        let thin = (scale.mm(THIN_RULE_MM) as usize).min((w.min(h) - 1) / 2);
        let mut rings = vec![0; thin];
        for (x, y) in components.pixels_for(c.label) {
            let depth = (x - c.left)
                .min(c.right - x)
                .min(y - c.top)
                .min(c.bottom - y);
            let Some(count) = rings.get_mut(depth) else {
                continue 'mark;
            };
            *count += 1;
        }
        if let Some(last) = rings.iter().rposition(|&count| count > 0) {
            authored[c.label as usize] = rings[..last.max(1)]
                .iter()
                .enumerate()
                .all(|(d, &count)| count == 2 * (w + h - 4 * d - 2));
        }
    }
    let fit = |(x0, x1, y0, y1): (usize, usize, usize, usize)| {
        let rows = [(y0, x0, x1), (y1 - 1, x0, x1)];
        let mut knots = fit_knots(search, color_model, components, &authored, &rows).ok()?;
        // Decoding rounds outward. Round the inner edge inward on the wire
        // so the measured strip does not gain a second halo.
        for knot in &mut knots {
            if y0 == top && y1 == bottom + 1 {
                if x0 == left {
                    knot.right = quantize_left(x1, width);
                } else {
                    knot.left = quantize_right(x0, width);
                }
            }
        }
        Some(knots)
    };
    let sides: Vec<(usize, usize, usize, usize)> = [Side::Left, Side::Right]
        .into_iter()
        .zip(search.outer_sides)
        .filter(|&(_, outer)| outer)
        .filter_map(|(side, _)| outer_zone(search, scale, components, sheet, side, beyond_leaf))
        .collect();
    let column = |value: u16| (f64::from(value) / f64::from(u16::MAX) * width as f64) as usize;
    // Allow the same one-pixel rounding as `inside` at a rail junction.
    // This affects the crossing test only, never the strip we erase.
    let mut crossing: Vec<(usize, usize)> = sides
        .iter()
        .map(|zone| (zone.0.saturating_sub(1), zone.1 + 1))
        .collect();
    crossing.extend(tracks.iter().map(|(_, knots)| {
        let low = knots.iter().map(|knot| knot.left).min().unwrap_or(0);
        let high = knots.iter().map(|knot| knot.right).max().unwrap_or(0);
        (column(low), column(high) + 1)
    }));
    let ends = [Side::Top, Side::Bottom]
        .into_iter()
        .filter_map(|side| outer_zone(search, scale, components, sheet, side, &crossing));
    sides
        .into_iter()
        .chain(ends.collect::<Vec<_>>())
        .filter_map(fit)
        .collect()
}

pub(crate) fn binding_reach(width: usize, dpi: f64) -> f64 {
    (BINDING_CORRIDOR_MM * (dpi.max(1.0) / 25.4)).max(BINDING_CORRIDOR_FRACTION * width as f64)
}

fn corridors(search: &TrackSearch<'_>, scale: &Scale) -> Vec<(usize, usize, TrackKind)> {
    let width = search.raw.width();
    let half = binding_reach(width, search.dpi);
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
    }
    if search.outer_sides[1] {
        merged.push((width - outer, width, TrackKind::OuterRight));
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
    let lean = match kind {
        TrackKind::Binding => 0,
        TrackKind::OuterLeft | TrackKind::OuterRight => scale.px(OUTER_LEAN_MM),
    };
    let (from, to) = (start.saturating_sub(lean), (end + lean).min(ink.width()));
    let mut active: Vec<Track> = Vec::new();
    let mut finished: Vec<Track> = Vec::new();
    for y in 0..ink.height() {
        let runs = narrow_runs(ink, y, from, to, max_run);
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
    let corridor = start as f64..end as f64;
    finished.retain(|track| {
        track
            .runs
            .iter()
            .any(|run| corridor.contains(&run.center()))
    });
    for track in &mut finished {
        track.segments = vec![(track.top(), track.bottom())];
    }
    finished
}

/// Fit each fixed track once, before tracing its gaps and both ends.
struct FittedTrack<'a> {
    track: &'a Track,
    centres: Vec<(f64, f64)>,
}

impl<'a> FittedTrack<'a> {
    fn new(track: &'a Track, scale: &Scale) -> Self {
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
        Self { track, centres }
    }

    fn center(&self, y: usize) -> f64 {
        let y = y as f64;
        let centres = &self.centres;
        let i = centres.partition_point(|&(row, _)| row < y);
        if i == 0 {
            return centres[0].1;
        }
        let (y0, x0) = centres[i - 1];
        let Some(&(y1, x1)) = centres.get(i) else {
            return x0;
        };
        let fraction = (y - y0) / (y1 - y0).max(1.0);
        x0 + (x1 - x0) * fraction
    }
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
        // The candidate whose trajectory the piece continues most closely.
        let joined = chained
            .iter_mut()
            .rev()
            .filter_map(|previous| {
                let eligible = previous.kind == track.kind
                    && dash_scale(previous)
                    && dash_scale(&track)
                    && previous.bottom() <= track.top() + 2
                    && previous.top() < track.top()
                    // Dashes of one chain differ in length by a few pixels.
                    && previous.span() as f64 + tolerance >= minimum.min(track.span() as f64);
                if !eligible {
                    return None;
                }
                // A trajectory may drift across a gap as it may within a
                // piece, up to twice the tolerance: dashes of a comb binding
                // step sideways, while a parallel edge line a few
                // millimetres off stays a separate track.
                let drift = (MAX_SLOPE * track.top().saturating_sub(previous.bottom()) as f64)
                    .min(tolerance * 2.0);
                let predicted = FittedTrack::new(previous, scale).center(track.top());
                let back = FittedTrack::new(&track, scale).center(previous.bottom());
                let offset = (predicted - track.runs[0].center()).abs();
                (offset <= tolerance + drift
                    && (back - previous.runs.last().map_or(0.0, |run| run.center())).abs()
                        <= tolerance * 2.0 + drift)
                    .then_some((offset, previous))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, previous)| previous);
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
    /// The rows past the head and tail of the leaves, ends exclusive, when
    /// the track is a bar the book lies on. Empty for any other track.
    beyond_leaf: Vec<(usize, usize)>,
    /// Flare rows traced from the trunk toward a physical edge.
    flare: Vec<RowRun>,
    /// Bridged gaps connecting narrow collinear detached caps to the trunk.
    cap_gaps: Vec<(usize, usize)>,
    priority: f64,
}

impl OwnedTrack {
    fn is_bar(&self) -> bool {
        !self.beyond_leaf.is_empty()
    }
}

fn flare_params(search: &TrackSearch<'_>, track: &Track, sheet_height: f64) -> (f64, f64, bool) {
    if track.kind == TrackKind::Binding
        && search.seam_supported
        && (track.combined_span() as f64) >= SEAM_SPAN_FRACTION * sheet_height
    {
        (BINDING_FLARE_ZONE_FRACTION, BINDING_FLARE_LATERAL_MM, true)
    } else {
        (FLARE_ZONE_FRACTION, FLARE_LATERAL_MM, false)
    }
}

/// Checks whether any segment of `track` contains a contiguous sub-interval of
/// runs spanning at least `minimum_span` rows with hit share `>= MIN_HIT_SHARE`.
fn has_dense_core(track: &Track, minimum_span: f64) -> bool {
    let min_span = minimum_span.ceil().max(1.0) as usize;
    let check_slice = |runs: &[RowRun]| -> bool {
        if runs.is_empty() || runs[runs.len() - 1].y + 1 - runs[0].y < min_span {
            return false;
        }
        let mut i = 0usize;
        let mut min_start = f64::INFINITY;
        for (j, run) in runs.iter().enumerate() {
            while i <= j && run.y + 1 - runs[i].y >= min_span {
                let start_score = i as f64 - MIN_HIT_SHARE * runs[i].y as f64;
                if start_score < min_start {
                    min_start = start_score;
                }
                i += 1;
            }
            if i > 0 {
                let end_score = (j + 1) as f64 - MIN_HIT_SHARE * (run.y + 1) as f64;
                if end_score >= min_start - 1e-9 {
                    return true;
                }
            }
        }
        false
    };
    if track.segments.is_empty() {
        return check_slice(&track.runs);
    }
    track.segments.iter().any(|&(seg_top, seg_bottom)| {
        let start = track.runs.partition_point(|run| run.y < seg_top);
        let end = track.runs.partition_point(|run| run.y <= seg_bottom);
        check_slice(&track.runs[start..end])
    })
}

fn clear_strip(ink: &BinaryImage, y: usize, from: isize, to: isize) -> bool {
    let from = from.max(0) as usize;
    let to = (to.max(0) as usize).min(ink.width());
    (from..to).all(|x| !ink.get(x, y))
}

/// Every row of the dark bar `track` belongs to, when one bar runs off the
/// sheet at the head and at the tail, else none. Beyond the leaves it may step
/// aside or widen; lines that cross it, such as the edges of the leaves, are
/// stepped over.
fn bar_off_sheet(
    search: &TrackSearch<'_>,
    scale: &Scale,
    track: &Track,
    (sheet_top, sheet_bottom): (usize, usize),
) -> Vec<RowRun> {
    if track.kind != TrackKind::Binding || !search.seam_supported {
        return vec![];
    }
    let (max_run, max_gap) = (scale.px(MAX_BINDING_RUN_MM), scale.px(MAX_GAP_MM));
    let contact = scale.px(CONTACT_MM);
    let start = track.runs[track.runs.len() / 2];
    let mut bar = vec![start];
    let mut follow = |rows: &mut dyn Iterator<Item = usize>, edge: usize| {
        let mut last = start;
        for y in rows {
            if y.abs_diff(last.y) > max_gap {
                break;
            }
            let aside = RowRun {
                left: last.left.saturating_sub(start.width()),
                right: last.right + start.width(),
                ..last
            };
            let next = [last, aside]
                .into_iter()
                .find_map(|near| flare_merged_run(search, scale, false, 0.0, near, y))
                .filter(|run| run.width() <= max_run);
            if let Some(run) = next {
                bar.extend((y.min(last.y) + 1..y.max(last.y)).map(|y| RowRun { y, ..last }));
                bar.push(run);
                last = run;
            }
        }
        last.y.abs_diff(edge) <= contact
    };
    let off_sheet = follow(&mut (sheet_top..start.y).rev(), sheet_top)
        && follow(&mut (start.y + 1..=sheet_bottom), sheet_bottom);
    if !off_sheet {
        return vec![];
    }
    bar.sort_unstable_by_key(|run| run.y);
    bar
}

/// The rows past the leaves' head and tail, through the corridor a zone keeps
/// clean. The leaves cover the bar down to a slit and past them it shows its
/// whole width to the end of the sheet, so their edge lies where the bar
/// steps. A printed line or a letter cannot change the bar, and a shadow
/// widens gradually.
fn rows_beyond_leaf(
    scale: &Scale,
    bar: &[RowRun],
    (sheet_top, sheet_bottom): (usize, usize),
) -> Vec<(usize, usize)> {
    let step = scale.px(BAR_STEP_MM);
    let corridor = scale.px(outer_zone::ZONE_CORRIDOR_MM);
    let window = scale.px(outer_zone::ZONE_WINDOW_MM).min(bar.len() / 4);
    let width = |runs: &[RowRun]| {
        let mut widths: Vec<usize> = runs.iter().map(|run| run.width()).collect();
        *widths.select_nth_unstable(runs.len() / 2).1
    };
    let steps = |outer: &[RowRun], beside: &[RowRun], inner: &[RowRun]| {
        let (outside, inside) = (width(beside), width(inner));
        let whole = |run: &&RowRun| 2 * run.width() >= 3 * inside && 2 * run.width() <= 3 * outside;
        2 * outside >= 3 * inside && 10 * outer.iter().filter(whole).count() >= 9 * outer.len()
    };
    let head = (step..window)
        .rev()
        .find(|&i| steps(&bar[..i], &bar[i - step..i], &bar[i..i + step]));
    let tail = (bar.len() - window..bar.len().saturating_sub(step))
        .find(|&i| steps(&bar[i..], &bar[i..i + step], &bar[i - step..i]));
    head.map(|i| (sheet_top, bar[i].y + corridor))
        .into_iter()
        .chain(tail.map(|i| (bar[i].y.saturating_sub(corridor), sheet_bottom + 1)))
        .collect()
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
) -> Option<OwnedTrack> {
    let (width, height) = (search.raw.width(), search.raw.height());
    let ink = &search.ink.bundled;
    let span = track.combined_span() as f64;
    let minimum_span = match track.kind {
        TrackKind::Binding => scale
            .mm(BINDING_MIN_SPAN_MM)
            .max(BINDING_MIN_SPAN_FRACTION * height as f64),
        TrackKind::OuterLeft | TrackKind::OuterRight => OUTER_MIN_SPAN_FRACTION * height as f64,
    };
    // Dimensions and supported rows first; structure checks are dearer.
    let hit_ok = track.hit_share() >= MIN_HIT_SHARE
        || (track.kind == TrackKind::Binding
            && track.hit_share() >= MIN_DENSE_CORE_TRACK_SHARE
            && has_dense_core(&track, minimum_span));
    if span < minimum_span || !hit_ok {
        return None;
    }
    let clearance = scale.px(CLEARANCE_MM) as isize;
    let edge_line = scale.px(BINDING_MIN_SPAN_MM);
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
                outboard += usize::from(outboard_clean(
                    ink, components, edge_line, run.y, 0, run.left,
                ));
            }
            TrackKind::OuterRight => {
                inboard += usize::from(left_clear);
                outboard += usize::from(outboard_clean(
                    ink,
                    components,
                    edge_line,
                    run.y,
                    run.right + 1,
                    width,
                ));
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
    let sheet = sheet_vertical_bounds(search.raw);
    // A printed box, rule or plate never runs off the sheet past a leaf.
    let bar = bar_off_sheet(search, scale, &track, sheet);
    let beyond_leaf = rows_beyond_leaf(scale, &bar, sheet);
    let is_bar = !beyond_leaf.is_empty();
    if !is_bar
        && (has_endpoint_branch(search, scale, &track)
            || has_junction_rule(search, scale, &track, false)
            || paired_border(search, components, &track, scale))
    {
        return None;
    }
    let fitted = FittedTrack::new(&track, scale);
    let (mut top_flare, mut top_contact) = trace_flare(search, scale, &fitted, true, sheet);
    let (mut bottom_flare, mut bottom_contact) = trace_flare(search, scale, &fitted, false, sheet);
    let mut cap_gaps = Vec::new();
    top_contact |= is_bar;
    bottom_contact |= is_bar;
    if !top_contact {
        if let Some(cap) = detached_cap(search, scale, components, &fitted, true, sheet, x_height) {
            top_flare.extend(cap.rows);
            cap_gaps.extend(cap.gaps);
            top_contact = true;
        }
    }
    if !bottom_contact {
        if let Some(cap) = detached_cap(search, scale, components, &fitted, false, sheet, x_height)
        {
            bottom_flare.extend(cap.rows);
            cap_gaps.extend(cap.gaps);
            bottom_contact = true;
        }
    }
    let contact = scale.px(CONTACT_MM);
    let touches_head = top_contact || track.top() <= sheet.0 + contact;
    let touches_tail = bottom_contact || track.bottom() + contact >= sheet.1;
    if track.kind == TrackKind::Binding && !touches_head && !touches_tail {
        return None;
    }
    let mut flare = top_flare;
    flare.extend(bottom_flare);
    flare.extend(zone_gap_flare(search, scale, &fitted, sheet));
    flare.extend(widen_binding_zone_runs(search, scale, &fitted, true, sheet));
    flare.extend(widen_binding_zone_runs(
        search, scale, &fitted, false, sheet,
    ));
    if is_bar {
        flare.extend(bar);
    }
    let priority = span
        * track.hit_share()
        * if track.kind == TrackKind::Binding {
            2.0
        } else {
            1.0
        };
    Some(OwnedTrack {
        track,
        beyond_leaf,
        flare,
        cap_gaps,
        priority,
    })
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
/// lies there runs to the edge itself, as a bed or transport edge does, or
/// belongs to an edge line: a vertical stroke at least `edge_line` tall, like
/// the leaf edge beside a comb binding's dashes. No glyph or note is that.
fn outboard_clean(
    ink: &BinaryImage,
    components: &ComponentMap,
    edge_line: usize,
    y: usize,
    from: usize,
    to: usize,
) -> bool {
    let width = ink.width();
    let is_edge_line = |label: u32| {
        label != 0 && {
            let component = &components.components()[label as usize - 1];
            let height = component.bottom + 1 - component.top;
            height >= edge_line && height >= (component.right + 1 - component.left) * 4
        }
    };
    let mut x = from;
    while x < to {
        if ink.get(x, y) {
            let start = x;
            while x < to && ink.get(x, y) {
                x += 1;
            }
            let touches_edge = start == 0 || x >= width;
            if !touches_edge
                && !(start..x).any(|column| is_edge_line(components.label_at(column, y)))
            {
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
    let (zone_fraction, _, is_binding_flare) = flare_params(search, track, sheet_height);
    let dark_cutoff = dark_core_cutoff(&search.ink.paper);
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
        let in_binding_flare_zone = is_binding_flare
            && if upward {
                (run.y as f64) <= sheet_top as f64 + sheet_height * zone_fraction
            } else {
                (run.y as f64) >= sheet_top as f64 + sheet_height * (1.0 - zone_fraction)
            };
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
            let raw_row = search.raw.row(y);
            for x in run.left.saturating_sub(reach)..=(run.right + reach).min(ink.width() - 1) {
                if let Some(wide) = run_at(ink, y, x) {
                    let outside_left = run.left as f64 - wide.left as f64;
                    let outside_right = wide.right as f64 - run.right as f64;
                    if outside_left >= branch || outside_right >= branch {
                        if in_binding_flare_zone {
                            let has_dark = |from: usize, to: usize| {
                                raw_row
                                    .get(from..to)
                                    .is_some_and(|slice| slice.iter().any(|&v| v <= dark_cutoff))
                            };
                            let left_dark = outside_left >= branch && has_dark(wide.left, run.left);
                            let right_dark = outside_right >= branch
                                && has_dark(run.right + 1, (wide.right + 1).min(raw_row.len()));
                            if !left_dark && !right_dark {
                                continue;
                            }
                        }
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
fn has_junction_rule(search: &TrackSearch<'_>, scale: &Scale, track: &Track, trial: bool) -> bool {
    let ink = &search.ink.ink;
    let branch = scale.mm(BRANCH_MM);
    let thin = scale.mm(THIN_RULE_MM);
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
        if let Some(original) = run_at(ink, run.y, centre).filter(|&original| {
            branch_span(original, left, right) >= branch * if trial { 0.5 } else { 1.0 }
        }) {
            wide.push(run.y);
            wide_ink.push(
                branch_span(original, left, right) >= branch
                    && branch_has_seed_ink(run.y, original, left, right),
            );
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

fn dark_core_cutoff(paper: &PaperField) -> u8 {
    ((paper.sheet_paper - 95.0).round() as u8).clamp(80, 160)
}

fn overhang_has_dark_core_ink(search: &TrackSearch<'_>, previous: RowRun, current: RowRun) -> bool {
    let raw_row = search.raw.row(previous.y);
    let cutoff = dark_core_cutoff(&search.ink.paper);
    let has_dark = |from: usize, to: usize| {
        raw_row
            .get(from..to)
            .is_some_and(|slice| slice.iter().any(|&v| v <= cutoff))
    };
    has_dark(previous.left, current.left.min(previous.right + 1))
        || has_dark(
            (current.right + 1).max(previous.left),
            (previous.right + 1).min(raw_row.len()),
        )
}

/// Clean flanking paper reference on row `y` outside a wide binding flare, so
/// a binding shadow wider than one `PAPER_TILE_MM` tile does not depress its
/// own local paper estimate and hollow out the flare interior. Returns `None`
/// when the two leaves sit under strongly different illumination, where a
/// cross-gutter flanking reference would mistake the darker leaf's own paper
/// gradient for a binding flare.
fn binding_flare_row_paper(
    search: &TrackSearch<'_>,
    scale: &Scale,
    predicted: f64,
    y: usize,
) -> Option<f64> {
    let offset = scale.mm(BINDING_FLARE_LATERAL_MM + PAPER_TILE_MM);
    let max_x = search.raw.width().saturating_sub(1) as f64;
    let left_x = (predicted - offset).round().clamp(0.0, max_x) as usize;
    let right_x = (predicted + offset).round().clamp(0.0, max_x) as usize;
    let left = search.ink.paper.at(left_x, y);
    let right = search.ink.paper.at(right_x, y);
    if (left - right).abs() > GROW_CONTRAST {
        return None;
    }
    Some(left.min(right).min(search.ink.paper.sheet_paper))
}

fn binding_flare_run_at(
    search: &TrackSearch<'_>,
    y: usize,
    x: usize,
    cutoff: f64,
) -> Option<RowRun> {
    let raw_row = search.raw.row(y);
    let width = raw_row.len();
    let is_on = |col: usize| search.ink.ink.get(col, y) || f64::from(raw_row[col]) <= cutoff;
    if x >= width || !is_on(x) {
        return None;
    }
    let mut left = x;
    while left > 0 && is_on(left - 1) {
        left -= 1;
    }
    let mut right = x;
    while right + 1 < width && is_on(right + 1) {
        right += 1;
    }
    Some(RowRun { y, left, right })
}

fn flare_merged_run(
    search: &TrackSearch<'_>,
    scale: &Scale,
    is_binding_flare: bool,
    predicted: f64,
    previous: RowRun,
    y: usize,
) -> Option<RowRun> {
    let width = search.raw.width();
    let binding_cutoff = is_binding_flare
        .then(|| binding_flare_row_paper(search, scale, predicted, y))
        .flatten()
        .map(|paper| paper - GROW_CONTRAST);
    let mut merged: Option<RowRun> = None;
    let mut x = previous.left.saturating_sub(1);
    while x <= (previous.right + 1).min(width.saturating_sub(1)) {
        let hit = match binding_cutoff {
            Some(cutoff) => binding_flare_run_at(search, y, x, cutoff),
            None => run_at(&search.ink.ink, y, x),
        };
        if let Some(run) = hit {
            merged = Some(match merged {
                Some(current) => RowRun {
                    y,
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
    merged
}

/// Traces the connected widening run from a trunk end toward the head or
/// tail edge. Returns the flare rows and whether they reach the edge.
fn trace_flare(
    search: &TrackSearch<'_>,
    scale: &Scale,
    fitted: &FittedTrack<'_>,
    upward: bool,
    sheet: (usize, usize),
) -> (Vec<RowRun>, bool) {
    let track = fitted.track;
    let height = search.raw.height();
    let (sheet_top, sheet_bottom) = sheet;
    let sheet_height = (sheet_bottom + 1 - sheet_top) as f64;
    let (zone_fraction, lateral_mm, is_binding_flare) = flare_params(search, track, sheet_height);
    let zone = (sheet_height * zone_fraction).round() as usize;
    let base_zone = (sheet_height * FLARE_ZONE_FRACTION).round() as usize;
    let contact = scale.px(CONTACT_MM);
    let lateral = scale.mm(lateral_mm);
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
    let starts_in_base_zone = if upward {
        previous.y <= sheet_top + base_zone
    } else {
        previous.y + base_zone >= sheet_bottom + 1
    };
    let finish = |rows: Vec<RowRun>, reached: bool| -> (Vec<RowRun>, bool) {
        if !reached && !starts_in_base_zone {
            (Vec::new(), false)
        } else {
            (rows, reached)
        }
    };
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
        let predicted = fitted.center(next_y);
        let Some(run) =
            flare_merged_run(search, scale, is_binding_flare, predicted, previous, next_y)
        else {
            return finish(rows, reached);
        };
        let within =
            (run.left as f64) >= predicted - lateral && (run.right as f64) <= predicted + lateral;
        // A flare widens toward its edge. An abrupt narrowing after a bump
        // is a glyph that touched it, not more of the wedge; on wide tonal
        // binding shadows, pale shoulder chatter without dark core ink in the
        // overhang is not a glyph bump.
        let raw_narrowing = run.width() + 3 < previous.width()
            && (run.width() as f64) < previous.width() as f64 * 0.7;
        let narrowing = raw_narrowing
            && (!is_binding_flare || overhang_has_dark_core_ink(search, previous, run));
        if !within || narrowing {
            // A dark half-row distinguishes the scanner bed from a local ink junction.
            let bed = track.kind == TrackKind::Binding
                && !within
                && search
                    .raw
                    .row(next_y)
                    .iter()
                    .filter(|&&v| v <= dark_core_cutoff(&search.ink.paper))
                    .count()
                    * 2
                    >= search.raw.width();
            return finish(rows, reached || bed);
        }
        rows.push(run);
        previous = run;
    }
}

/// Widens existing trunk runs inside a certified binding track's head or tail
/// flare zone against clean flanking paper, recovering the full flare width if
/// `PaperField` hollowed a wide flat flare into a thin rim that `link_tracks`
/// absorbed into the trunk.
fn widen_binding_zone_runs(
    search: &TrackSearch<'_>,
    scale: &Scale,
    fitted: &FittedTrack<'_>,
    upward: bool,
    sheet: (usize, usize),
) -> Vec<RowRun> {
    let track = fitted.track;
    let (sheet_top, sheet_bottom) = sheet;
    let sheet_height = (sheet_bottom + 1 - sheet_top) as f64;
    let (zone_fraction, lateral_mm, is_binding_flare) = flare_params(search, track, sheet_height);
    if !is_binding_flare {
        return Vec::new();
    }
    let zone = (sheet_height * zone_fraction).round() as usize;
    let lateral = scale.mm(lateral_mm);
    let in_zone = |y: usize| {
        if upward {
            y <= sheet_top + zone
        } else {
            y + zone >= sheet_bottom + 1
        }
    };
    let mut rows = Vec::new();
    let mut previous: Option<RowRun> = None;
    let mut step_row = |run: RowRun| {
        let seed = match previous {
            Some(prev) if prev.y.abs_diff(run.y) == 1 => RowRun {
                y: run.y,
                left: prev.left.min(run.left),
                right: prev.right.max(run.right),
            },
            _ => run,
        };
        let predicted = fitted.center(run.y);
        let Some(merged) = flare_merged_run(search, scale, true, predicted, seed, run.y) else {
            previous = Some(run);
            return;
        };
        let within = (merged.left as f64) >= predicted - lateral
            && (merged.right as f64) <= predicted + lateral;
        let narrowing = previous.is_some_and(|prev| {
            prev.y.abs_diff(run.y) == 1
                && merged.width() + 3 < prev.width()
                && (merged.width() as f64) < prev.width() as f64 * 0.7
                && overhang_has_dark_core_ink(search, prev, merged)
        });
        let widened_into_dark = overhang_has_dark_core_ink(search, merged, run);
        if within
            && !narrowing
            && !widened_into_dark
            && (merged.left < run.left || merged.right > run.right)
        {
            rows.push(merged);
            previous = Some(merged);
        } else {
            previous = Some(run);
        }
    };
    if upward {
        for &run in track.runs.iter().rev() {
            if in_zone(run.y) {
                step_row(run);
            }
        }
    } else {
        for &run in &track.runs {
            if in_zone(run.y) {
                step_row(run);
            }
        }
    }
    rows
}

/// The widening runs inside the head and tail zones that interrupt the
/// trunk itself, such as a wedge too wide for a trunk run: each must connect
/// to the previous row's run and stay inside the flare's lateral bound.
fn zone_gap_flare(
    search: &TrackSearch<'_>,
    scale: &Scale,
    fitted: &FittedTrack<'_>,
    sheet: (usize, usize),
) -> Vec<RowRun> {
    let track = fitted.track;
    let (sheet_top, sheet_bottom) = sheet;
    let sheet_height = (sheet_bottom + 1 - sheet_top) as f64;
    let (zone_fraction, lateral_mm, is_binding_flare) = flare_params(search, track, sheet_height);
    let zone = (sheet_height * zone_fraction).round() as usize;
    let lateral = scale.mm(lateral_mm);
    let mut rows = Vec::new();
    for pair in track.runs.windows(2) {
        let in_zone = pair[1].y <= sheet_top + zone || pair[0].y + zone >= sheet_bottom + 1;
        if !in_zone || pair[1].y <= pair[0].y + 1 {
            continue;
        }
        let mut previous = pair[0];
        for y in pair[0].y + 1..pair[1].y {
            let predicted = fitted.center(y);
            let Some(run) =
                flare_merged_run(search, scale, is_binding_flare, predicted, previous, y).filter(
                    |run| {
                        (run.left as f64) >= predicted - lateral
                            && (run.right as f64) <= predicted + lateral
                    },
                )
            else {
                break;
            };
            rows.push(run);
            previous = run;
        }
    }
    rows
}

struct DetachedCap {
    rows: Vec<RowRun>,
    gaps: Vec<(usize, usize)>,
}

/// A cap detached from its trunk: collinear components in the head or tail
/// flare zone with at least one touching the physical edge, staying inside
/// the flare's lateral bound and off textual rows. Narrow collinear line caps
/// also return bridge gaps so a broken scanner line reaching the edge stays
/// one ribbon (still checked against authored ink by `fit_knots`).
fn detached_cap(
    search: &TrackSearch<'_>,
    scale: &Scale,
    components: &ComponentMap,
    fitted: &FittedTrack<'_>,
    upward: bool,
    sheet: (usize, usize),
    x_height: f64,
) -> Option<DetachedCap> {
    let track = fitted.track;
    let (zone_fraction, lateral_mm) = if track.kind == TrackKind::Binding && search.seam_supported {
        (BINDING_FLARE_ZONE_FRACTION, BINDING_FLARE_LATERAL_MM)
    } else {
        (FLARE_ZONE_FRACTION, FLARE_LATERAL_MM)
    };
    let (sheet_top, sheet_bottom) = sheet;
    let zone = ((sheet_bottom + 1 - sheet_top) as f64 * zone_fraction).round() as usize;
    let contact = scale.px(CONTACT_MM);
    let lateral = scale.mm(lateral_mm);
    let tolerance = scale.mm(COLLINEAR_MM);
    let dash = scale.mm(MIN_DASH_MM).max(DASH_X_HEIGHTS * x_height);
    let glyph_floor = (x_height * 0.3).max(2.0);
    let textual_reach = (3.0 * x_height).ceil() as usize;
    let glyph_scale = |component: &scan_primitives::Component| {
        let h = (component.bottom + 1 - component.top) as f64;
        let w = (component.right + 1 - component.left) as f64;
        (h >= glyph_floor || w >= glyph_floor) && h < dash && w < dash
    };
    let end = if upward { track.top() } else { track.bottom() };
    let candidates: Vec<(&scan_primitives::Component, f64)> = components
        .components()
        .iter()
        .filter_map(|component| {
            let in_zone = if upward {
                component.bottom < end && component.bottom <= sheet_top + zone
            } else {
                component.top > end && component.top + zone >= sheet_bottom + 1
            };
            if !in_zone {
                return None;
            }
            let middle = (component.top + component.bottom) / 2;
            let predicted = fitted.center(middle);
            let collinear = (component.left as f64) >= predicted - lateral
                && (component.right as f64) <= predicted + lateral
                && (component.left as f64) <= predicted + tolerance
                && (component.right as f64) >= predicted - tolerance;
            collinear.then_some((component, predicted))
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let min_top = candidates.iter().map(|(c, _)| c.top).min().unwrap();
    let max_bottom = candidates.iter().map(|(c, _)| c.bottom).max().unwrap();
    let min_left = candidates
        .iter()
        .map(|(c, _)| c.left)
        .min()
        .unwrap()
        .saturating_sub(textual_reach);
    let max_right = candidates
        .iter()
        .map(|(c, _)| c.right)
        .max()
        .unwrap()
        .saturating_add(textual_reach);
    let row_span = max_bottom - min_top + 1;
    let mut glyphs: Vec<&scan_primitives::Component> = Vec::new();
    let mut row_glyphs: Vec<Vec<usize>> = vec![Vec::new(); row_span];
    for other in components.components() {
        if other.bottom < min_top
            || other.top > max_bottom
            || other.right < min_left
            || other.left > max_right
            || !glyph_scale(other)
        {
            continue;
        }
        let idx = glyphs.len();
        glyphs.push(other);
        let y0 = other.top.max(min_top) - min_top;
        let y1 = other.bottom.min(max_bottom) - min_top;
        for bucket in &mut row_glyphs[y0..=y1] {
            bucket.push(idx);
        }
    }
    let mut seen = vec![0u32; glyphs.len()];
    let mut stamp = 0u32;
    let mut matches: Vec<&scan_primitives::Component> = candidates
        .into_iter()
        .filter_map(|(component, predicted)| {
            if glyphs.is_empty() {
                return Some(component);
            }
            stamp += 1;
            let y0 = component.top - min_top;
            let y1 = component.bottom - min_top;
            let on_textual_row = row_glyphs[y0..=y1].iter().flatten().any(|&idx| {
                if seen[idx] == stamp {
                    return false;
                }
                seen[idx] = stamp;
                let other = glyphs[idx];
                other.label != component.label
                    && other.right + textual_reach >= component.left
                    && other.left <= component.right + textual_reach
                    && ((other.left as f64) > predicted + tolerance + 1.0
                        || (other.right as f64) < predicted - tolerance - 1.0)
            });
            (!on_textual_row).then_some(component)
        })
        .collect();
    let has_edge_contact = matches.iter().any(|component| {
        if upward {
            component.top <= sheet_top + contact
        } else {
            component.bottom + contact >= sheet_bottom
        }
    });
    if !has_edge_contact {
        return None;
    }
    matches.sort_by_key(|component| (component.top, component.left));
    let mut rows: Vec<RowRun> = Vec::new();
    for component in &matches {
        for y in component.top..=component.bottom {
            let mut left = None;
            let mut right = 0;
            for x in component.left..=component.right {
                if components.label_at(x, y) == component.label {
                    left.get_or_insert(x);
                    right = x;
                }
            }
            if let Some(left) = left {
                rows.push(RowRun { y, left, right });
            }
        }
    }
    rows.sort_by_key(|run| run.y);
    let mut merged: Vec<RowRun> = Vec::new();
    for run in rows {
        if let Some(last) = merged.last_mut().filter(|last| last.y == run.y) {
            last.left = last.left.min(run.left);
            last.right = last.right.max(run.right);
        } else {
            merged.push(run);
        }
    }
    let track_max_width = track.runs.iter().map(|run| run.width()).max().unwrap_or(0);
    let cap_max_width = merged.iter().map(|run| run.width()).max().unwrap_or(0);
    let mut cap_gaps = Vec::new();
    if cap_max_width <= track_max_width + 4 && !merged.is_empty() {
        let mut bounds: Vec<(usize, usize)> = matches
            .iter()
            .map(|component| (component.top, component.bottom))
            .collect();
        if upward {
            bounds.push((track.top(), track.bottom()));
        } else {
            bounds.insert(0, (track.top(), track.bottom()));
        }
        bounds.sort_by_key(|&(top, _)| top);
        for pair in bounds.windows(2) {
            if pair[1].0 > pair[0].1 {
                cap_gaps.push((pair[0].1, pair[1].0));
            }
        }
    }
    Some(DetachedCap {
        rows: merged,
        gaps: cap_gaps,
    })
}

/// Removes tracks whose support repeats a higher-priority track.
fn deduplicate(accepted: &mut Vec<OwnedTrack>, scale: &Scale) {
    let tolerance = scale.mm(1.0);
    let mut kept: Vec<OwnedTrack> = Vec::new();
    for candidate in accepted.drain(..) {
        let duplicate = kept.iter().any(|owner| {
            let overlap_top = owner.track.top().max(candidate.track.top());
            let overlap_bottom = owner.track.bottom().min(candidate.track.bottom());
            overlap_bottom > overlap_top
                && (overlap_bottom - overlap_top) as f64 >= candidate.track.span() as f64 * 0.5
                && {
                    let middle = (overlap_top + overlap_bottom) / 2;
                    (FittedTrack::new(&owner.track, scale).center(middle)
                        - FittedTrack::new(&candidate.track, scale).center(middle))
                    .abs()
                        <= tolerance
                }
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
    near_print: Vec<bool>,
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
    acquisition_labels: &[bool],
    owned: &OwnedTrack,
    x_height: f64,
) -> Protection {
    let raw = search.raw;
    let ink = &search.ink.ink;
    let height = raw.height();
    let merged = |mut rows: Vec<RowRun>| {
        rows.sort_by_key(|r| r.y);
        rows.dedup_by(|r, last| {
            if last.y != r.y {
                return false;
            }
            last.left = last.left.min(r.left);
            last.right = last.right.max(r.right);
            true
        });
        rows
    };
    let trunk = &owned.track.runs;
    let mut runs = merged(trunk.iter().chain(&owned.flare).copied().collect());
    let mut widths: Vec<usize> = trunk.iter().map(|run| run.width()).collect();
    widths.sort_unstable();
    let typical = widths[widths.len() / 2];
    let joined_excess = scale.px(0.5).max(2);
    let shoulder = |run: RowRun| {
        let dark =
            |x| f64::from(raw.get(x, run.y)) <= search.ink.paper.at(x, run.y) - SHOULDER_CONTRAST;
        let (l, r) = (run.left, run.right + 1);
        (
            l - usize::from(l > 0 && dark(l - 1)),
            r + usize::from(r < raw.width() && dark(r)),
        )
    };
    // Leading strokes and enclosed components belong to the track unless aligned with text.
    let local_window = scale.px(FIT_BIN_MM).max((x_height * 2.0).ceil() as usize);
    let envelope = trunk_quantile_envelope(&owned.track, local_window, 1, 2);
    let inner_envelope = trunk_quantile_envelope(&owned.track, local_window, 1, 4);
    let interpolate_envelope = |env: &[(f64, f64)], y: usize| -> Option<(f64, f64)> {
        let i = match trunk.binary_search_by_key(&y, |r| r.y) {
            Ok(i) => return Some(env[i]),
            Err(i) => i,
        };
        let (a, b) = (trunk.get(i.checked_sub(1)?)?, trunk.get(i)?);
        let f = (y - a.y) as f64 / (b.y - a.y) as f64;
        let ((l, r), (u, v)) = (env[i - 1], env[i]);
        Some((l + (u - l) * f, r + (v - r) * f))
    };
    let (sheet_top, sheet_bottom) = sheet_vertical_bounds(raw);
    let (_, _, is_binding_flare) =
        flare_params(search, &owned.track, (sheet_bottom + 1 - sheet_top) as f64);
    let sorted_flare = merged(owned.flare.clone());
    let flare_at = |y: usize| {
        sorted_flare
            .binary_search_by_key(&y, |run| run.y)
            .ok()
            .map(|idx| sorted_flare[idx])
    };
    let envelope_at = |y: usize| {
        interpolate_envelope(&envelope, y).or_else(|| {
            is_binding_flare
                .then(|| flare_at(y).map(|run| (run.left as f64, run.right as f64)))
                .flatten()
        })
    };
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
    let mut is_track_label = acquisition_labels.to_vec();
    let mut touched = vec![false; is_track_label.len()];
    for run in &runs {
        is_track_label[components.label_at(run.left, run.y) as usize] = true;
        for x in run.left..=run.right {
            touched[components.label_at(x, run.y) as usize] = true;
        }
    }
    is_track_label[0] = false;
    for c in components.components() {
        let id = c.label as usize;
        if touched[id] && !is_track_label[id] {
            is_track_label[id] =
                (c.bottom + 1 - c.top) as f64 >= tall_stroke || enclosed_in_envelope(c);
        }
    }
    let is_track = |label: u32| is_track_label[label as usize];
    let mut protected = vec![false; height];
    let mut joined = vec![false; height];
    // Ambiguous rows abstain a glyph's reach either way; beside a disjoint
    // mark only the resampling halo separates the envelope from it.
    let glyph_pad = x_height.ceil() as usize;
    let halo_pad = 2usize;
    let mut protect = |top: usize, bottom: usize, pad: usize| {
        protected[top.saturating_sub(pad)..=(bottom + pad).min(height - 1)].fill(true);
    };
    // Exclude the flare itself when testing protrusions for joined print.
    let sheet = sheet_vertical_bounds(search.raw);
    let wedge = edge_wedge_rows(&runs, sheet, scale.px(CONTACT_MM), typical + joined_excess);
    // A one-pixel appendage can share the trunk's original 8-connected
    // label even when its own row contains no other part of the trunk.
    // Require a stable trunk on both sides of the junction. Raster stair
    // steps and edge chatter repeat across nearby rows; treating every
    // one-pixel difference as a mark would fragment real acquisition rails.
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
    // Measure solid rails by width and tonal shadows by dark protrusions beyond the local envelope.
    // The upper median reaches the cutoff iff at most half the samples fall below it.
    let dark_core_cutoff = dark_core_cutoff(&search.ink.paper);
    let samples = trunk.iter().flat_map(|r| &raw.row(r.y)[r.left..=r.right]);
    let track_is_tonal =
        samples.clone().filter(|&&v| v < dark_core_cutoff).count() <= samples.count() / 2;
    let excess = joined_excess as f64;
    // A tonal binding shadow can carry a dashed hairline fold crease along its
    // outer edge (1..=joined_excess px dark core with pale paper immediately
    // inboard). Require >= BINDING_MIN_SPAN_MM rows on that side before
    // exempting outer hairlines, so isolated thin glyphs stay protected.
    let has_edge_hairline = |y: usize, from: usize, to: usize, gap_on_right: bool| -> bool {
        let raw_row = raw.row(y);
        let end = to.min(raw.width());
        let pixels = &raw_row[from.min(end)..end];
        let dark = |&v: &u8| v <= dark_core_cutoff;
        let Some(first) = pixels.iter().position(dark) else {
            return false;
        };
        let last = pixels.iter().rposition(dark).unwrap();
        last - first < joined_excess
            && if gap_on_right {
                last + 1 < pixels.len()
            } else {
                first > 0
            }
    };
    let crease = |left: bool| {
        let probe = joined_excess + 3;
        track_is_tonal
            && owned.track.kind == TrackKind::Binding
            && trunk
                .iter()
                .filter(|r| {
                    let l = r.left;
                    let h = r.right + 1;
                    let (a, b) = if left {
                        (l, (l + probe).min(h))
                    } else {
                        (l.max(h.saturating_sub(probe)), h)
                    };
                    has_edge_hairline(r.y, a, b, left)
                })
                .count()
                >= scale.px(BINDING_MIN_SPAN_MM)
    };
    let (left_has_crease, right_has_crease) = (crease(true), crease(false));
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
        let (l, r) = (run.left, run.right);
        side_protrudes(el - l as f64, l, env_left, left_has_crease, true)
            || side_protrudes(r as f64 - er, env_right + 1, r + 1, right_has_crease, false)
    };
    // Even on a dark rail, a widening composed purely of pale GROW_CONTRAST
    // paper shading (where the seed-ink core itself stays within typical width)
    // is a soft gutter penumbra, not a joined printed glyph.
    let seed_span_exceeds = |y: usize, run: RowRun| -> bool {
        let row = raw.row(y);
        let sheet_paper = search.ink.paper.sheet_paper;
        let end = (run.right + 1).min(row.len());
        let mut seeds = (run.left..end).filter(|&x| {
            row[x] <= HARD_INK_SEED
                || f64::from(row[x]) <= search.ink.paper.at(x, y).min(sheet_paper) - SEED_CONTRAST
        });
        seeds
            .next()
            .zip(seeds.next_back())
            .is_some_and(|(l, r)| r - l >= typical + joined_excess)
    };
    let wide = |r: RowRun, l, h| {
        if track_is_tonal {
            tonal_dark_protrusion(r.y, r, l, h)
        } else {
            r.width() > typical + joined_excess && seed_span_exceeds(r.y, r)
        }
    };
    let mut widened: Vec<_> = trunk
        .iter()
        .zip(&inner_envelope)
        .filter_map(|(&r, &(l, h))| (!wedge.contains(&r.y) && wide(r, l, h)).then_some(r.y))
        .collect();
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
            let (el, er) = inner_envelope_at(y).expect("between two measured rows");
            let widened_gap = gap_runs.any(|r| wide(r, el, er));
            if widened_gap {
                widened.push(y);
            }
        }
    }
    widened.sort_unstable();
    let sustained = ((x_height * 0.5).ceil() as usize).max(3);
    for (top, bottom) in row_groups(&widened, 2) {
        if bottom + 1 - top >= sustained {
            protect(top, bottom, glyph_pad);
            joined[top..=bottom].fill(true);
        }
    }
    let halo = scale.px(CLEARANCE_MM);
    for y in toned_rows(search, scale, &owned.track) {
        if let Some(run) = flare_at(y).filter(|_| is_binding_flare) {
            let busy = |l: usize, h: usize| {
                toned_strip(search, y, l as isize, h as isize)
                    || raw.row(y)[l..h].iter().any(|&v| v <= dark_core_cutoff)
            };
            let (l, h) = (run.left, run.right + 1);
            if !busy(l.saturating_sub(halo), l) && !busy(h, (h + halo).min(raw.width())) {
                continue;
            }
        }
        protect(y, y, glyph_pad);
        joined[y] = true;
    }
    let glyph_sized = |c: &scan_primitives::Component| {
        (1 + (c.bottom - c.top).max(c.right - c.left)) as f64 >= glyph_floor
    };
    // Closing can link a line end to the binding. Keep the bundle as
    // cutter evidence unless it includes print, but remove only the stroke
    // at the measured axis. Only contact with the halo needs a row break.
    let mut support_rows = runs.clone();
    for (run, support) in runs.iter_mut().zip(&mut support_rows) {
        let y = run.y;
        if owned.track.kind == TrackKind::Binding
            && !track_is_tonal
            && !wedge.contains(&y)
            && flare_at(y).is_none()
        {
            if let Some((left, right)) = envelope_at(y) {
                let axis = ((left + right) * 0.5).round() as usize;
                let Some(stroke) = run_at(ink, y, axis) else {
                    protect(y, y, halo_pad);
                    joined[y] = true;
                    continue;
                };
                let mut clearance = usize::MAX;
                for x in run.left..=run.right {
                    let distance = stroke
                        .left
                        .saturating_sub(x)
                        .max(x.saturating_sub(stroke.right));
                    if distance == 0 {
                        continue;
                    }
                    let label = components.label_at(x, y);
                    if label != 0 && glyph_sized(&components.components()[label as usize - 1]) {
                        clearance = clearance.min(distance - 1);
                    }
                }
                run.left = run.left.max(stroke.left).max(left as usize);
                run.right = run.right.min(stroke.right).min(right as usize);
                if run.left > run.right {
                    protect(y, y, halo_pad);
                    joined[y] = true;
                    continue;
                }
                let contact = left - stroke.left as f64 >= sustained as f64
                    || stroke.right as f64 - right >= sustained as f64;
                if clearance != usize::MAX || contact {
                    *support = *run;
                }
                if clearance <= halo_pad || contact {
                    protect(y, y, halo_pad);
                }
            }
        }
    }
    let neighbourhood = (x_height * 2.0).ceil() as usize;
    let track_left = runs.iter().map(|run| run.left).min().unwrap_or(0);
    let track_right = runs.iter().map(|run| run.right).max().unwrap_or(0);
    let (track_top, track_bottom) = (runs[0].y, runs[runs.len() - 1].y);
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
    let mut near_print = vec![false; height];
    let mut authored = vec![false; components.components().len() + 1];
    for component in &nearby {
        let halo = if owned.track.kind == TrackKind::Binding
            && !track_is_tonal
            && glyph_scale_check(component)
        {
            halo_pad
        } else {
            halo
        };
        let near = runs.iter().any(|run| {
            run.y + halo >= component.top
                && run.y <= component.bottom + halo
                && component.right + halo >= run.left
                && component.left <= run.right + halo
        });
        if !near {
            continue;
        }
        // An isolated speck is not authored; punctuation, an accent or a
        // diacritic sits within a glyph's reach of a textual row.
        let is_authored = glyph_sized(component)
            || nearby.iter().any(|other| {
                other.label != component.label
                    && glyph_sized(other)
                    && other.bottom + neighbourhood >= component.top
                    && other.top <= component.bottom + neighbourhood
                    && other.right + neighbourhood >= component.left
                    && other.left <= component.right + neighbourhood
            });
        if is_authored {
            authored[component.label as usize] = true;
            let mut keep = |top: usize, bottom: usize| {
                near_print[top.saturating_sub(halo_pad)..=(bottom + halo_pad).min(height - 1)]
                    .fill(true);
            };
            if owned.is_bar() && (component.bottom + 1 - component.top) as f64 >= dash {
                // The edge of a leaf spans the whole bar but meets it only at the ends.
                for run in &runs {
                    let mut beside =
                        run.left.saturating_sub(halo)..=(run.right + halo).min(raw.width() - 1);
                    if beside.any(|x| components.label_at(x, run.y) == component.label) {
                        keep(run.y, run.y);
                    }
                }
            } else {
                keep(component.top, component.bottom);
            }
        }
    }
    // Authored ink anywhere the bridged envelope could reach.
    for component in &nearby {
        if glyph_sized(component) {
            authored[component.label as usize] = true;
        }
    }
    let mut reserved = vec![false; height];
    for run in &runs {
        let (l, r) = shoulder(*run);
        let chromatic = search
            .color
            .zip(color_model)
            .is_some_and(|(c, m)| (l..r).any(|x| m.is_chromatic(c.get(x, run.y))));
        let manual = search.manual_protected.is_some_and(|m| {
            (l.saturating_sub(halo)..(r + halo).min(m.width())).any(|x| m.get(x, run.y))
        });
        if chromatic || manual {
            reserved[run.y.saturating_sub(halo_pad)..=(run.y + halo_pad).min(height - 1)]
                .fill(true);
            protect(run.y, run.y, halo_pad);
            joined[run.y] = true;
        }
    }
    // The bar itself is never print, even where a line or a glyph touches it.
    let bar_at = |y: usize| {
        let (left, right) = envelope_at(y).filter(|_| owned.is_bar() && !reserved[y])?;
        Some((left.ceil() as usize, right as usize + 1))
    };
    let unambiguous = support_rows
        .iter()
        .filter_map(|run| {
            if !joined[run.y] {
                return Some((run.y, run.left, run.right + 1));
            }
            bar_at(run.y).map(|(left, right)| (run.y, left, right))
        })
        .collect();
    let rows = runs
        .into_iter()
        .map(|run| {
            if protected[run.y] {
                (run.y, bar_at(run.y))
            } else {
                (run.y, Some(shoulder(run)))
            }
        })
        .collect();
    Protection {
        near_print,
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
/// Owned rows grouped into ribbons. A ribbon ends at a protected row and at
/// an unsupported stretch longer than a link gap, unless that stretch is the
/// gap between two pieces of one chain: a dash chain is one ribbon, and the
/// paper between its dashes holds no authored ink, which `fit_knots` checks.
fn split_ribbons(
    rows: &[RowInterval],
    chain_gaps: &[(usize, usize)],
    scale: &Scale,
) -> Vec<Vec<(usize, usize, usize)>> {
    let max_gap = scale.px(MAX_GAP_MM);
    let minimum = scale.px(MIN_RIBBON_PIECE_MM);
    let bridged = |from: usize, to: usize| {
        chain_gaps.iter().any(|&(bottom, top)| {
            from <= bottom && to >= top && (bottom - from) + (to - top) <= max_gap
        })
    };
    rows.split(|r| r.1.is_none())
        .flat_map(|group| group.chunk_by(|a, b| b.0 <= a.0 + max_gap || bridged(a.0, b.0)))
        .filter(|part| part[part.len() - 1].0 + 1 - part[0].0 >= minimum)
        .map(|part| {
            part.iter()
                .filter_map(|&(y, span)| span.map(|(l, r)| (y, l, r)))
                .collect()
        })
        .collect()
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
    let mut knots = Vec::with_capacity(count);
    for (index, &y) in positions.iter().enumerate() {
        let from = positions[index.saturating_sub(1)];
        let to = positions[(index + 1).min(count - 1)];
        let (left, right) = rows
            .iter()
            .filter(|r| (from..=to).contains(&r.0))
            .fold((width, 0), |(l, r), &(_, a, b)| (l.min(a), r.max(b)));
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
                if chromatic
                    || search.manual_protected.is_some_and(|m| m.get(x, y))
                    || ink.get(x, y) && authored[components.label_at(x, y) as usize]
                {
                    return Err(y);
                }
            }
        }
    }
    Ok(knots)
}

#[path = "outer_zone.rs"]
mod outer_zone;

#[cfg(test)]
#[path = "vertical_tracks_tests.rs"]
mod tests;
