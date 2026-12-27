//! Print-frame landmarks of one cleaned leaf: where its body column starts
//! and ends, where a running head is centred, and how wide its full text
//! frame is. They are measured after acquisition ownership on the leaf's own
//! analysis pixels, from glyph components grouped into text lines, and
//! published as a few points on the entire upright source sheet. The
//! document planner decides what they mean across pages; here a landmark is
//! only reported when the leaf itself supports it.

use crate::domain::options::SheetPoint;
use scan_primitives::{
    threshold::{otsu_threshold, threshold_global},
    BinaryImage, Component, ComponentMap, GrayImage,
};
use serde::{Deserialize, Serialize};

/// Top and bottom share of the leaf excluded from body voting: folios,
/// running heads and footers live there.
const BODY_EXCLUSION_FRACTION: f64 = 0.08;
const HEAD_ZONE_FRACTION: f64 = 0.25;
const HEAD_SEPARATION_X_HEIGHTS: f64 = 1.5;
const EDGE_TOLERANCE_MM: f64 = 1.5;
const EDGE_TOLERANCE_X_HEIGHTS: f64 = 0.75;
const MIN_EDGE_SUPPORT: usize = 4;
const MIN_FRAME_ROWS: usize = 4;
/// Most body rows ever reported; the planner only compares small counts.
const MAX_REPORTED_ROWS: u32 = 4096;

/// The estimated full text frame from the longest coherent body spans.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EstimatedFrame {
    pub left_x_normalized: f64,
    pub right_x_normalized: f64,
}

/// One leaf's landmarks on the entire upright source sheet.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrintLandmarks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_left: Option<SheetPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_right: Option<SheetPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_center: Option<SheetPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_frame: Option<EstimatedFrame>,
    pub body_rows: u32,
    pub left_support: u32,
    pub right_support: u32,
}

/// One leaf's analysis plane and the support its landmarks may not use.
pub(crate) struct LeafLandmarkInput<'a> {
    /// The leaf's cleaned analysis plane.
    pub working: &'a GrayImage,
    /// Acquisition ownership on the same leaf grid.
    pub acquisition: Option<&'a BinaryImage>,
    /// Picture, plate and manual Picture support on the same leaf grid.
    pub pictures: [Option<&'a BinaryImage>; 2],
    pub dpi: f64,
    pub x_height_px: Option<f64>,
    /// Integer origin of the leaf crop on the upright analysis grid.
    pub analysis_origin: (usize, usize),
    /// Dimensions of that grid before cropping.
    pub analysis_sheet: (usize, usize),
}

#[derive(Clone, Copy, Debug)]
struct Line {
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
    glyph_height: f64,
}

impl Line {
    fn center_y(self) -> f64 {
        (self.top + self.bottom) as f64 * 0.5
    }
}

pub(crate) fn measure_print_landmarks(input: LeafLandmarkInput<'_>) -> PrintLandmarks {
    let LeafLandmarkInput {
        working,
        acquisition,
        pictures,
        dpi,
        x_height_px,
        analysis_origin,
        analysis_sheet,
    } = input;
    let (width, height) = (working.width(), working.height());
    if width < 16 || height < 16 {
        return PrintLandmarks::default();
    }
    let mut ink = threshold_global(working, otsu_threshold(working));
    for mask in std::iter::once(acquisition).chain(pictures).flatten() {
        if (mask.width(), mask.height()) == (width, height) {
            ink = ink.subtract(mask);
        }
    }
    let x_height = x_height_px
        .filter(|value| value.is_finite() && *value > 1.0)
        .unwrap_or(2.0 * dpi / 25.4);
    let lines = text_lines(&ink, x_height);
    let to_sheet = |x: f64, y: f64| SheetPoint {
        x_normalized: ((analysis_origin.0 as f64 + x) / analysis_sheet.0.max(1) as f64)
            .clamp(0.0, 1.0),
        y_normalized: ((analysis_origin.1 as f64 + y) / analysis_sheet.1.max(1) as f64)
            .clamp(0.0, 1.0),
    };
    let body_top = height as f64 * BODY_EXCLUSION_FRACTION;
    let body_bottom = height as f64 * (1.0 - BODY_EXCLUSION_FRACTION);
    let body: Vec<Line> = lines
        .iter()
        .copied()
        .filter(|line| line.center_y() >= body_top && line.center_y() <= body_bottom)
        .collect();
    let body_rows = (body.len() as u32).min(MAX_REPORTED_ROWS);
    let frame_px = (body.len() >= MIN_FRAME_ROWS).then(|| {
        let mut by_width = body.clone();
        by_width.sort_by_key(|line| std::cmp::Reverse(line.right - line.left));
        let longest = &by_width[..by_width.len().div_ceil(4)];
        let lefts = median(longest.iter().map(|line| line.left as f64).collect());
        let rights = median(longest.iter().map(|line| (line.right + 1) as f64).collect());
        (lefts, rights)
    });
    let tolerance = (EDGE_TOLERANCE_MM * dpi / 25.4).max(EDGE_TOLERANCE_X_HEIGHTS * x_height);
    let edge = |values: Vec<(f64, f64)>| stable_edge(values, tolerance, body.len());
    // Drop a majority edge that disagrees with `frame_px` only when the lines
    // anchored at that frame edge also share a stable opposite edge. Full-measure
    // prose/bibliography lead lines meet this, whereas ragged verse lines
    // carrying marginal line numbers have scattered right ends and keep their
    // valid `body_left`.
    let frame_edge_has_stable_opposite = |is_left: bool, frame_edge: f64| -> bool {
        let opposite: Vec<(f64, f64)> = body
            .iter()
            .filter(|line| {
                let edge_x = if is_left {
                    line.left as f64
                } else {
                    (line.right + 1) as f64
                };
                (edge_x - frame_edge).abs() <= tolerance
            })
            .map(|line| {
                let opposite_x = if is_left {
                    (line.right + 1) as f64
                } else {
                    line.left as f64
                };
                (opposite_x, line.center_y())
            })
            .collect();
        let opposite_count = opposite.len();
        stable_edge(opposite, tolerance, opposite_count).is_some()
    };
    let left = edge(
        body.iter()
            .map(|line| (line.left as f64, line.center_y()))
            .collect(),
    )
    .filter(|&(x, _, _)| {
        frame_px.is_some_and(|(frame_left, _)| {
            (x - frame_left).abs() <= tolerance || !frame_edge_has_stable_opposite(true, frame_left)
        })
    });
    let right = edge(
        body.iter()
            .map(|line| ((line.right + 1) as f64, line.center_y()))
            .collect(),
    )
    .filter(|&(x, _, _)| {
        frame_px.is_some_and(|(_, frame_right)| {
            (x - frame_right).abs() <= tolerance
                || !frame_edge_has_stable_opposite(false, frame_right)
        })
    });
    let estimated_frame = frame_px.map(|(lefts, rights)| EstimatedFrame {
        left_x_normalized: to_sheet(lefts, 0.0).x_normalized,
        right_x_normalized: to_sheet(rights, 0.0).x_normalized,
    });
    let head_center = running_head(&lines, &body, height, x_height)
        .map(|line| to_sheet((line.left + line.right + 1) as f64 * 0.5, line.center_y()));
    PrintLandmarks {
        body_left: left.map(|(x, y, _)| to_sheet(x, y)),
        body_right: right.map(|(x, y, _)| to_sheet(x, y)),
        head_center,
        estimated_frame,
        body_rows,
        left_support: left.map_or(0, |(_, _, support)| support as u32),
        right_support: right.map_or(0, |(_, _, support)| support as u32),
    }
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied().unwrap_or(0.0)
}

/// A short title or a pair of printed digits can occupy very little of a
/// sheet. Use the same glyph bands as the print-frame detector, including
/// headers and folios outside the body column.
pub(crate) fn has_print_line(raw: &GrayImage, paper: u8, dpi: f64) -> bool {
    // Count glyph cores, not the faint JPEG halos around a dotted rule.
    // This cutoff only admits print. It never removes pixels from output.
    let ink = threshold_global(raw, paper.saturating_sub(32));
    text_lines(&ink, 2.0 * dpi / 25.4)
        .iter()
        .any(|line| line.glyph_height >= dpi / 25.4)
}

/// Glyph-sized components grouped into text lines by their vertical cores.
/// A line's left edge is its leftmost column's start and its right edge its
/// rightmost column's end, however wide the gaps between its columns.
fn text_lines(ink: &BinaryImage, x_height: f64) -> Vec<Line> {
    let height = ink.height();
    if height == 0 {
        return Vec::new();
    }
    let map = ComponentMap::from_binary(ink);
    let glyph = |component: &Component| {
        let component_height = (component.bottom + 1 - component.top) as f64;
        let component_width = (component.right + 1 - component.left) as f64;
        component.area >= 3
            && component_height >= 0.4 * x_height
            && component_height <= 3.5 * x_height
            && component_width <= 6.0 * x_height
    };
    let glyphs: Vec<&Component> = map.components().iter().filter(|c| glyph(c)).collect();
    let mut core = vec![false; height];
    let half_core = (0.35 * x_height).max(1.0);
    for component in &glyphs {
        let centre = (component.top + component.bottom) as f64 * 0.5;
        let from = (centre - half_core).floor().max(0.0) as usize;
        let to = ((centre + half_core).ceil() as usize).min(height - 1);
        for flag in &mut core[from..=to] {
            *flag = true;
        }
    }
    // Contiguous runs of `core` are disjoint and strictly ordered by y, so
    // each row maps to at most one band index.
    let mut band_of_y = vec![u32::MAX; height];
    let mut band_count = 0usize;
    let mut y = 0;
    while y < height {
        if !core[y] {
            y += 1;
            continue;
        }
        let start = y;
        while y < height && core[y] {
            y += 1;
        }
        band_of_y[start..y].fill(band_count as u32);
        band_count += 1;
    }
    if band_count == 0 {
        return Vec::new();
    }
    struct BandAcc {
        left: usize,
        right: usize,
        top: usize,
        bottom: usize,
        heights: Vec<f64>,
    }
    let mut accs: Vec<BandAcc> = (0..band_count)
        .map(|_| BandAcc {
            left: usize::MAX,
            right: 0,
            top: usize::MAX,
            bottom: 0,
            heights: Vec::new(),
        })
        .collect();
    for component in &glyphs {
        let centre = (component.top + component.bottom) / 2;
        if centre >= height {
            continue;
        }
        let band = band_of_y[centre];
        if band == u32::MAX {
            continue;
        }
        let acc = &mut accs[band as usize];
        acc.left = acc.left.min(component.left);
        acc.right = acc.right.max(component.right);
        acc.top = acc.top.min(component.top);
        acc.bottom = acc.bottom.max(component.bottom);
        acc.heights
            .push((component.bottom + 1 - component.top) as f64);
    }
    let mut lines = Vec::new();
    for mut acc in accs {
        if acc.heights.len() < 2 {
            continue;
        }
        acc.heights.sort_by(f64::total_cmp);
        let glyph_height = acc.heights[acc.heights.len() / 2];
        lines.push(Line {
            left: acc.left,
            right: acc.right,
            top: acc.top,
            bottom: acc.bottom,
            glyph_height,
        });
    }
    lines
}

/// The densest cluster of edge positions within `tolerance`: its median
/// position, the median row of its supporting lines, and its support. Stable
/// only with four distinct rows and half of the candidate rows.
fn stable_edge(
    mut values: Vec<(f64, f64)>,
    tolerance: f64,
    candidates: usize,
) -> Option<(f64, f64, usize)> {
    values.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best: Option<(usize, usize)> = None;
    let mut start = 0;
    for end in 0..values.len() {
        while values[end].0 - values[start].0 > tolerance {
            start += 1;
        }
        if best.is_none_or(|(from, to)| end + 1 - start > to - from) {
            best = Some((start, end + 1));
        }
    }
    let (from, to) = best?;
    let support = to - from;
    if support < MIN_EDGE_SUPPORT || support * 2 < candidates {
        return None;
    }
    let cluster = &values[from..to];
    Some((
        median(cluster.iter().map(|value| value.0).collect()),
        median(cluster.iter().map(|value| value.1).collect()),
        support,
    ))
}

/// A running-head candidate: the topmost line in the upper quarter, clearly
/// separated from the body below and at a plausible body glyph scale.
fn running_head(lines: &[Line], body: &[Line], height: usize, x_height: f64) -> Option<Line> {
    let head = *lines.first()?;
    if head.bottom as f64 > height as f64 * HEAD_ZONE_FRACTION {
        return None;
    }
    let next = lines.get(1)?;
    if (next.top as f64) - (head.bottom as f64) < HEAD_SEPARATION_X_HEIGHTS * x_height {
        return None;
    }
    let body_glyph = median(body.iter().map(|line| line.glyph_height).collect());
    let ratio = head.glyph_height / body_glyph.max(1.0);
    (body.len() >= MIN_FRAME_ROWS && (0.6..=2.0).contains(&ratio)).then_some(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A leaf with `rows` body lines of glyph boxes starting at `left` and a
    /// centred head line.
    fn leaf(width: usize, height: usize, left: usize, rows: usize, ragged: bool) -> GrayImage {
        let mut image = GrayImage::new(width, height, 255);
        let mut paint = |x0: usize, y0: usize, w: usize, h: usize| {
            for y in y0..y0 + h {
                for x in x0..x0 + w {
                    image.set(x, y, 0);
                }
            }
        };
        // Running head centred at x = 300.
        for glyph in 0..8 {
            paint(270 + glyph * 8, 40, 5, 12);
        }
        for row in 0..rows {
            let y = 120 + row * 28;
            let length = if ragged && row % 3 == 2 { 12 } else { 40 };
            for glyph in 0..length {
                paint(left + glyph * 10, y, 6, 12);
            }
        }
        image
    }

    fn input(working: &GrayImage) -> LeafLandmarkInput<'_> {
        LeafLandmarkInput {
            working,
            acquisition: None,
            pictures: [None, None],
            dpi: 150.0,
            x_height_px: Some(12.0),
            analysis_origin: (600, 0),
            analysis_sheet: (1200, 800),
        }
    }

    #[test]
    fn a_body_column_reports_both_edges_and_its_head() {
        let working = leaf(600, 800, 100, 20, false);
        let landmarks = measure_print_landmarks(input(&working));
        let left = landmarks.body_left.unwrap();
        let right = landmarks.body_right.unwrap();
        assert!((left.x_normalized - 700.0 / 1200.0).abs() < 1e-9);
        assert!((right.x_normalized - 1096.0 / 1200.0).abs() < 1e-9);
        let head = landmarks.head_center.unwrap();
        assert!((head.x_normalized * 1200.0 - 600.0 - 300.0).abs() <= 3.0);
        assert!(landmarks.body_rows >= 20 && landmarks.left_support >= 20);
        let frame = landmarks.estimated_frame.unwrap();
        assert!(frame.left_x_normalized < frame.right_x_normalized);
    }

    #[test]
    fn a_ragged_right_column_keeps_its_left_edge_and_frame() {
        let working = leaf(600, 800, 100, 21, true);
        let landmarks = measure_print_landmarks(input(&working));
        assert!(landmarks.body_left.is_some());
        // Two of three rows end at the full measure.
        assert!(landmarks.body_right.is_some());
        let frame = landmarks.estimated_frame.unwrap();
        assert!((frame.right_x_normalized * 1200.0 - 1096.0).abs() <= 1.0);
    }

    #[test]
    fn a_sparse_title_leaf_has_no_stable_body_edge() {
        let working = leaf(600, 800, 150, 2, false);
        let landmarks = measure_print_landmarks(input(&working));
        assert!(landmarks.body_left.is_none() && landmarks.body_right.is_none());
        assert!(landmarks.body_rows < 4);
        assert!(landmarks.head_center.is_none());
    }

    #[test]
    fn owned_acquisition_ink_casts_no_vote() {
        let mut working = leaf(600, 800, 100, 20, false);
        // Rail dashes beside every line would otherwise be the left edge.
        let mut owned = BinaryImage::new(600, 800);
        for row in 0..20 {
            for y in 120 + row * 28..132 + row * 28 {
                for x in 40..44 {
                    working.set(x, y, 0);
                    owned.set(x, y, true);
                }
            }
        }
        let unowned = measure_print_landmarks(input(&working));
        assert!((unowned.body_left.unwrap().x_normalized * 1200.0 - 640.0).abs() < 1e-6);
        let mut leaf_input = input(&working);
        leaf_input.acquisition = Some(&owned);
        let landmarks = measure_print_landmarks(leaf_input);
        assert!((landmarks.body_left.unwrap().x_normalized * 1200.0 - 700.0).abs() < 1e-6);
    }

    #[test]
    fn indented_footnote_majority_drops_shifted_body_left_and_keeps_body_right() {
        let mut working = GrayImage::new(600, 800, 255);
        let mut paint = |x0: usize, y0: usize, w: usize, h: usize| {
            for y in y0..y0 + h {
                for x in x0..x0 + w {
                    working.set(x, y, 0);
                }
            }
        };
        // 8 full-measure body lines starting at x = 100, ending at x = 496.
        for row in 0..8 {
            let y = 100 + row * 28;
            for glyph in 0..40 {
                paint(100 + glyph * 10, y, 6, 12);
            }
        }
        // 12 footnote lines indented by 45 px (x = 145), still right-aligned at x = 496.
        for row in 0..12 {
            let y = 340 + row * 28;
            for glyph in 0..35 {
                paint(145 + glyph * 10, y, 6, 12);
            }
            paint(490, y, 6, 12);
        }

        let landmarks = measure_print_landmarks(input(&working));
        assert!(
            landmarks.body_left.is_none(),
            "indented footnote column must not be reported as body_left: {:?}",
            landmarks.body_left
        );
        let right = landmarks.body_right.expect("body_right must stay reported");
        assert!((right.x_normalized * 1200.0 - 1096.0).abs() <= 1.0);
        let frame = landmarks.estimated_frame.expect("estimated frame");
        assert!(
            (frame.left_x_normalized * 1200.0 - 700.0).abs() <= 1.0,
            "estimated_frame.left should stay on the outer body column: {frame:?}"
        );
    }

    #[test]
    fn hanging_indent_bibliography_drops_shifted_body_left() {
        let mut working = GrayImage::new(600, 800, 255);
        let mut paint = |x0: usize, y0: usize, w: usize, h: usize| {
            for y in y0..y0 + h {
                for x in x0..x0 + w {
                    working.set(x, y, 0);
                }
            }
        };
        // 6 bibliography entry lead lines at x = 80 (full width to x = 476),
        // each followed by 2 continuation lines hanging-indented at x = 220 (ragged right).
        for entry in 0..6 {
            let base_y = 100 + entry * 96;
            for glyph in 0..40 {
                paint(80 + glyph * 10, base_y, 6, 12);
            }
            for cont in 0..2 {
                let y = base_y + (cont + 1) * 28;
                let count = 18 + (entry + cont) % 6;
                for glyph in 0..count {
                    paint(220 + glyph * 10, y, 6, 12);
                }
            }
        }

        let landmarks = measure_print_landmarks(input(&working));
        assert!(
            landmarks.body_left.is_none(),
            "hanging-indent column must not be reported as body_left: {:?}",
            landmarks.body_left
        );
        let frame = landmarks.estimated_frame.expect("estimated frame");
        assert!(
            (frame.left_x_normalized * 1200.0 - 680.0).abs() <= 1.0,
            "estimated_frame.left should stay on the entry lead column: {frame:?}"
        );
    }

    #[test]
    fn ragged_verse_with_marginal_line_numbers_keeps_body_left() {
        let mut working = GrayImage::new(600, 1200, 255);
        let mut paint = |x0: usize, y0: usize, w: usize, h: usize| {
            for y in y0..y0 + h {
                for x in x0..x0 + w {
                    working.set(x, y, 0);
                }
            }
        };
        // 40 ragged verse lines starting at x = 120 with scattered right ends
        // and marginal line numbers at x = 70 every 3rd line.
        let lengths = [
            18, 25, 21, 31, 16, 27, 23, 19, 34, 22, 28, 17, 30, 24, 20, 33, 15, 29, 26, 18, 32, 21,
            27, 19, 35, 23, 25, 16, 31, 20, 28, 22, 34, 17, 26, 24, 30, 19, 29, 21,
        ];
        for (row, &glyphs) in lengths.iter().enumerate() {
            let y = 120 + row * 24;
            if row % 3 == 0 {
                paint(70, y, 6, 12);
                paint(78, y, 6, 12);
            }
            for glyph in 0..glyphs {
                paint(120 + glyph * 10, y, 6, 12);
            }
        }

        let mut leaf_input = input(&working);
        leaf_input.analysis_sheet = (1200, 1200);
        let landmarks = measure_print_landmarks(leaf_input);
        let left = landmarks
            .body_left
            .expect("ragged verse with marginal line numbers must keep body_left");
        assert!(
            (left.x_normalized * 1200.0 - 720.0).abs() <= 1.0,
            "body_left should remain on the verse margin (720): {left:?}"
        );
    }

    #[test]
    fn text_lines_band_index_matches_linear_scan() {
        let mut ink = BinaryImage::new(1200, 1800);
        for line in 0..80 {
            let y0 = 60 + line * 21;
            let count = if line == 37 { 1 } else { 32 + (line % 9) };
            for glyph in 0..count {
                let x0 = 80 + glyph * 24;
                let h = 10 + (glyph + line) % 4;
                for y in y0..y0 + h {
                    for x in x0..x0 + 6 {
                        ink.set(x, y, true);
                    }
                }
            }
        }
        let x_height = 11.0;
        let actual = text_lines(&ink, x_height);

        // Reference O(G * B) scan.
        let map = ComponentMap::from_binary(&ink);
        let glyphs: Vec<&Component> = map
            .components()
            .iter()
            .filter(|component| {
                let component_height = (component.bottom + 1 - component.top) as f64;
                let component_width = (component.right + 1 - component.left) as f64;
                component.area >= 3
                    && component_height >= 0.4 * x_height
                    && component_height <= 3.5 * x_height
                    && component_width <= 6.0 * x_height
            })
            .collect();
        let height = ink.height();
        let mut core = vec![false; height];
        let half_core = (0.35 * x_height).max(1.0);
        for component in &glyphs {
            let centre = (component.top + component.bottom) as f64 * 0.5;
            let from = (centre - half_core).floor().max(0.0) as usize;
            let to = ((centre + half_core).ceil() as usize).min(height - 1);
            for flag in &mut core[from..=to] {
                *flag = true;
            }
        }
        let mut expected = Vec::new();
        let mut y = 0;
        while y < height {
            if !core[y] {
                y += 1;
                continue;
            }
            let start = y;
            while y < height && core[y] {
                y += 1;
            }
            let end = y;
            let members: Vec<&Component> = glyphs
                .iter()
                .copied()
                .filter(|component| {
                    let centre = (component.top + component.bottom) / 2;
                    centre >= start && centre < end
                })
                .collect();
            if members.len() < 2 {
                continue;
            }
            let mut heights: Vec<f64> = members
                .iter()
                .map(|component| (component.bottom + 1 - component.top) as f64)
                .collect();
            heights.sort_by(f64::total_cmp);
            expected.push(Line {
                left: members.iter().map(|c| c.left).min().unwrap_or(0),
                right: members.iter().map(|c| c.right).max().unwrap_or(0),
                top: members.iter().map(|c| c.top).min().unwrap_or(start),
                bottom: members.iter().map(|c| c.bottom).max().unwrap_or(end),
                glyph_height: heights[heights.len() / 2],
            });
        }

        assert_eq!(actual.len(), expected.len());
        assert_eq!(actual.len(), 79);
        for (got, want) in actual.iter().zip(&expected) {
            assert_eq!(got.left, want.left);
            assert_eq!(got.right, want.right);
            assert_eq!(got.top, want.top);
            assert_eq!(got.bottom, want.bottom);
            assert_eq!(got.glyph_height.to_bits(), want.glyph_height.to_bits());
        }
        assert!(text_lines(&BinaryImage::new(10, 0), x_height).is_empty());
    }
}
