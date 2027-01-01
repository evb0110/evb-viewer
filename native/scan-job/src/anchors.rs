//! Document-level vertical and horizontal print-frame calibration for `ink` placement.
//!
//! Two bounded streaming passes over source-ordered sheets: pass 1 tallies the
//! dominant paper cohort and counts vertical and per-side print-frame samples;
//! pass 2 retains evenly spaced samples (at most 256 vertical and 128 per
//! physical side) and fits vertical clusters and per-side, per-cohort print frames.
use crate::{
    source::{kept_halves, CanvasHalf},
    Result,
};
use evb_scan_cleanup::{job::Page, LayoutMode, NormalizedRect, PageAlignment};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value as V};
use std::collections::{BTreeMap, BTreeSet};

const FRAME_TOLERANCE_POINTS: f64 = 4.0 * 72.0 / 25.4;
const MAX_CLUSTERS: usize = 256;
const SIDE_SAMPLE_LIMIT: usize = MAX_CLUSTERS / 2;
const MAX_COHORTS: usize = 64;
const FRAME_MIN_SHEETS: usize = 5;
const TRAINING_MIN_BODY_ROWS: u64 = 8;
const RECEIVING_MIN_BODY_ROWS: u64 = 4;
const TRAINING_MIN_FRAME_SHARE: f64 = 0.55;
const RIVAL_FRAME_SHARE: f64 = 0.8;
const RIVAL_NEARBY_SHEETS: u32 = 24;
const RIVAL_NEARBY_SAMPLES: usize = 3;
const MAX_CANDIDATES_PER_COHORT: usize = 2;
const MAX_OFFSET_POINTS: f64 = 14_400.0;
const HALVES: [&str; 3] = ["full", "left", "right"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PhysicalHalf {
    Left,
    Right,
}
impl PhysicalHalf {
    fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnchorCluster {
    pub start_normalized: f64,
    pub end_normalized: f64,
    pub value_normalized: f64,
    pub size: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameLandmark {
    pub leaf_x_points: f64,
    pub offset_points: f64,
    pub support: usize,
    pub spread_points: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadCenterLandmark {
    #[serde(flatten)]
    pub base: FrameLandmark,
    pub y_points: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintFrame {
    pub half: PhysicalHalf,
    pub paper_width_points: f64,
    pub paper_height_points: f64,
    pub width_points: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_left: Option<FrameLandmark>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_right: Option<FrameLandmark>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_center: Option<HeadCenterLandmark>,
    pub page_numbers: Vec<u32>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementAnchorSummary {
    pub schema_version: u8,
    pub sample_count: usize,
    pub reference_height_points: f64,
    pub tolerance_normalized: f64,
    pub top_edge_normalized: f64,
    pub clusters: Vec<AnchorCluster>,
    #[serde(default)]
    pub print_frames: Vec<PrintFrame>,
}

#[derive(Clone, Copy, Debug)]
struct PaperRect {
    w: f64,
    h: f64,
}
fn is_larger_paper(a: PaperRect, b: Option<PaperRect>) -> bool {
    let Some(b) = b else {
        return true;
    };
    let (aa, ba) = (a.w * a.h, b.w * b.h);
    aa > ba || (aa == ba && (a.w > b.w || (a.w == b.w && a.h > b.h)))
}
fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}
fn cohort_cell(r: PaperRect) -> (i64, i64) {
    let step = 1.01_f64.ln();
    (js_round(r.w.ln() / step), js_round(r.h.ln() / step))
}
fn cell_key((w, h): (i64, i64)) -> String {
    format!("{w}:{h}")
}
fn cells_near(a: (i64, i64), b: (i64, i64)) -> bool {
    (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1
}

struct PaperCohortTally {
    total: usize,
    tallest: f64,
    cohorts: BTreeMap<(i64, i64), (usize, PaperRect)>,
}
impl PaperCohortTally {
    fn new() -> Self {
        Self {
            total: 0,
            tallest: 0.0,
            cohorts: BTreeMap::new(),
        }
    }
    fn add(&mut self, rect: PaperRect, weight: usize) {
        self.total += weight;
        if !(rect.w > 0.0 && rect.h > 0.0 && rect.w.is_finite() && rect.h.is_finite()) {
            return;
        }
        self.tallest = self.tallest.max(rect.h);
        let cell = cohort_cell(rect);
        if let Some((count, largest)) = self.cohorts.get_mut(&cell) {
            *count += weight;
            if is_larger_paper(rect, Some(*largest)) {
                *largest = rect;
            }
            return;
        }
        self.cohorts.insert(cell, (weight, rect));
        if self.cohorts.len() > MAX_COHORTS {
            let mut counts: Vec<usize> = self.cohorts.values().map(|(c, _)| *c).collect();
            counts.sort_unstable_by(|a, b| b.cmp(a));
            let cut = counts[MAX_COHORTS];
            self.cohorts.retain(|_, (c, _)| {
                if *c <= cut {
                    false
                } else {
                    *c -= cut;
                    true
                }
            });
        }
    }
    fn dominant_height(&self) -> f64 {
        let mut best: Option<(usize, PaperRect)> = None;
        for &(w, h) in self.cohorts.keys() {
            let (mut count, mut rect) = (0usize, None);
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(&(c, r)) = self.cohorts.get(&(w + dx, h + dy)) {
                        count += c;
                        if is_larger_paper(r, rect) {
                            rect = Some(r);
                        }
                    }
                }
            }
            if let Some(rect) = rect {
                if best.is_none_or(|(bc, br)| {
                    count > bc || (count == bc && is_larger_paper(rect, Some(br)))
                }) {
                    best = Some((count, rect));
                }
            }
        }
        best.filter(|(c, _)| c * 4 >= self.total * 3)
            .map_or(self.tallest, |(_, r)| r.h)
    }
}

pub fn uses_ink_alignment(settings: &V) -> bool {
    if settings["matchPageSize"] != true {
        return false;
    }
    let has_ink = |entry: &V| {
        entry["placementOverrides"]
            .as_object()
            .is_some_and(|m| m.values().any(|v| v.as_str() == Some("ink")))
    };
    settings["pageAlignment"].as_str() == Some("ink")
        || has_ink(&settings["pageOverrideDefaults"])
        || settings["pageOverrides"]
            .as_object()
            .is_some_and(|m| m.values().any(has_ink))
}

fn sheet_rect(metadata: &V) -> Option<PaperRect> {
    if !metadata.is_object() {
        return None;
    }
    let (w, h) = (
        metadata["widthPoints"].as_f64()?,
        metadata["heightPoints"].as_f64()?,
    );
    let rot = metadata["rotation"].as_f64().unwrap_or(0.0);
    let unit = metadata["userUnit"]
        .as_f64()
        .filter(|u| u.is_finite() && *u > 0.0)
        .unwrap_or(1.0);
    let (w, h) = if js_round(rot / 90.0).rem_euclid(2) == 1 {
        (h * unit, w * unit)
    } else {
        (w * unit, h * unit)
    };
    Some(PaperRect { w, h })
}

fn effective_metadata<'a>(record: &'a V, fallback: Option<&'a V>) -> Option<&'a V> {
    let m = &record["sourcePageMetadata"];
    if m.is_object() {
        Some(m)
    } else {
        fallback.filter(|f| f.is_object())
    }
}
fn output_placement(page: &Page, half: CanvasHalf) -> PageAlignment {
    match half {
        CanvasHalf::Full => page.options.placement_overrides.full,
        CanvasHalf::Left => page.options.placement_overrides.left,
        CanvasHalf::Right => page.options.placement_overrides.right,
    }
    .unwrap_or(page.options.page_alignment)
}
fn manual_content_box(page: &Page, half: CanvasHalf) -> Option<NormalizedRect> {
    match half {
        CanvasHalf::Full => page.options.manual_content_boxes.full,
        CanvasHalf::Left => page.options.manual_content_boxes.left,
        CanvasHalf::Right => page.options.manual_content_boxes.right,
    }
}

fn collect_ink_tops(
    page: &Page,
    record: &V,
    fallback: Option<&V>,
    ref_h: f64,
) -> Vec<(&'static str, f64)> {
    let (_, kept) = kept_halves(page, record);
    if kept.is_empty() {
        return Vec::new();
    }
    let sh = effective_metadata(record, fallback)
        .and_then(sheet_rect)
        .map_or(0.0, |r| r.h);
    let scale = if ref_h > 0.0 && sh > 0.0 {
        sh / ref_h
    } else {
        1.0
    };
    let mut tops = Vec::new();
    for half in kept {
        if output_placement(page, half) != PageAlignment::Ink {
            continue;
        }
        let key = half.key();
        let y = manual_content_box(page, half).map(|b| b.y).or_else(|| {
            record["pagePlanEvidence"]["outputs"][key]["contentBox"]["yNormalized"].as_f64()
        });
        if let Some(y) = y {
            tops.push((key, y * scale));
        }
    }
    tops
}

fn evenly_spaced_ordinals(count: usize, limit: usize) -> BTreeSet<usize> {
    let taken = count.min(limit);
    if taken <= 1 {
        return (0..taken).collect();
    }
    (0..taken)
        .map(|i| (i * (count - 1)) / (taken - 1))
        .collect()
}
fn lower_median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[(values.len() - 1) >> 1]
}

fn snap_anchors(mut samples: Vec<(u32, &'static str, f64)>, tol: f64) -> (Vec<AnchorCluster>, f64) {
    if samples.is_empty() {
        return (Vec::new(), 0.0);
    }
    samples.sort_by(|a, b| a.2.total_cmp(&b.2).then(a.0.cmp(&b.0)).then(a.1.cmp(b.1)));
    let values: Vec<f64> = samples.iter().map(|s| s.2).collect();
    let (mut runs, mut run_start) = (Vec::new(), 0usize);
    for pos in 1..=values.len() {
        if pos == values.len() || values[pos] - values[pos - 1] > tol {
            runs.push((run_start, pos));
            run_start = pos;
        }
    }
    let mut clusters = Vec::new();
    while let Some((start, end)) = runs.pop() {
        if start >= end {
            continue;
        }
        let (mut best_s, mut best_e, mut win_s) = (start, start + 1, start);
        for win_e in (start + 1)..=end {
            while values[win_e - 1] - values[win_s] > tol {
                win_s += 1;
            }
            let (size, best_size) = (win_e - win_s, best_e - best_s);
            if size > best_size
                || (size == best_size
                    && values[win_e - 1] - values[win_s] < values[best_e - 1] - values[best_s])
            {
                (best_s, best_e) = (win_s, win_e);
            }
        }
        let slice = &values[best_s..best_e];
        clusters.push(AnchorCluster {
            start_normalized: slice[0],
            end_normalized: slice[slice.len() - 1],
            value_normalized: slice[(slice.len() - 1) >> 1],
            size: slice.len(),
        });
        runs.push((start, best_s));
        runs.push((best_e, end));
    }
    clusters.sort_by(|a, b| a.start_normalized.total_cmp(&b.start_normalized));
    let min_size = samples.len().div_ceil(20).max(2);
    let top_edge = clusters
        .iter()
        .filter(|c| c.size >= min_size)
        .map(|c| c.value_normalized)
        .reduce(f64::min)
        .or_else(|| clusters.iter().map(|c| c.value_normalized).reduce(f64::min))
        .unwrap_or(0.0);
    (clusters, top_edge)
}

fn resolve_vertical(
    summary: &PlacementAnchorSummary,
    tops: &[(&'static str, f64)],
) -> BTreeMap<&'static str, f64> {
    let (mut correction, mut support, mut lowest) = (None::<f64>, 0usize, f64::NEG_INFINITY);
    for &(_, y) in tops {
        let cluster = summary
            .clusters
            .iter()
            .find(|c| y >= c.start_normalized && y <= c.end_normalized)
            .or_else(|| {
                summary
                    .clusters
                    .iter()
                    .filter(|c| {
                        c.end_normalized.max(y) - c.start_normalized.min(y)
                            <= summary.tolerance_normalized
                    })
                    .min_by(|a, b| {
                        let d =
                            |c: &&AnchorCluster| (c.start_normalized - y).max(y - c.end_normalized);
                        d(a).total_cmp(&d(b))
                    })
            });
        let (snapped, sup) = cluster.map_or((y, 1), |c| (c.value_normalized, c.size));
        lowest = lowest.max(y);
        let cand = snapped - y;
        if correction.is_none_or(|cur| sup > support || (sup == support && cand.abs() < cur.abs()))
        {
            (correction, support) = (Some(cand), sup);
        }
    }
    let mut out = BTreeMap::new();
    let Some(correction) = correction else {
        return out;
    };
    let shift = correction.min(summary.top_edge_normalized + 1.0 - lowest);
    for &(half, y) in tops {
        out.insert(
            half,
            (y + shift - summary.top_edge_normalized).clamp(0.0, 1.0),
        );
    }
    out
}

#[derive(Clone, Copy, Debug)]
struct Pt {
    x: f64,
    y: f64,
}
#[derive(Clone, Debug)]
struct Landmarks {
    body_rows: u64,
    body_left: Option<Pt>,
    body_right: Option<Pt>,
    head_center: Option<Pt>,
    est_frame: Option<(f64, f64)>,
}
fn parse_pt(v: &V) -> Option<Pt> {
    Some(Pt {
        x: v["xNormalized"].as_f64()?,
        y: v["yNormalized"].as_f64()?,
    })
}
fn parse_landmarks(v: &V) -> Option<Landmarks> {
    if !v.is_object() {
        return None;
    }
    let est_frame = v["estimatedFrame"].as_object().and_then(|f| {
        Some((
            f.get("leftXNormalized")?.as_f64()?,
            f.get("rightXNormalized")?.as_f64()?,
        ))
    });
    Some(Landmarks {
        body_rows: v["bodyRows"].as_u64()?,
        body_left: parse_pt(&v["bodyLeft"]),
        body_right: parse_pt(&v["bodyRight"]),
        head_center: parse_pt(&v["headCenter"]),
        est_frame,
    })
}

struct PrintLeaf {
    page: u32,
    half: PhysicalHalf,
    cell: (i64, i64),
    paper: PaperRect,
    leaf_start: f64,
    leaf_width: f64,
    landmarks: Landmarks,
    trains: bool,
    receives: bool,
}
fn collect_print_leaves(page: &Page, record: &V, fallback: Option<&V>) -> Vec<PrintLeaf> {
    let ev = &record["pagePlanEvidence"];
    if !page.options.match_page_size || !page.options.crop_content || !ev.is_object() {
        return Vec::new();
    }
    let Some(displayed) = effective_metadata(record, fallback).and_then(sheet_rect) else {
        return Vec::new();
    };
    let ov_rot = i64::from(page.options.rotation.degrees());
    let (split_paper, kept) = kept_halves(page, record);
    if kept.is_empty()
        || !(displayed.w > 0.0 && displayed.h > 0.0)
        || ev["rotationDegrees"].as_i64().is_some_and(|r| r != ov_rot)
    {
        return Vec::new();
    }
    let paper = if ov_rot == 90 || ov_rot == 270 {
        PaperRect {
            w: displayed.h,
            h: displayed.w,
        }
    } else {
        displayed
    };
    let kept_half = matches!(
        page.options.layout,
        LayoutMode::KeepLeft | LayoutMode::KeepRight
    );
    let spread = split_paper && !kept_half;
    if !spread && !kept_half {
        return Vec::new();
    }
    let manual_cut = page.options.manual_split_x.map(|s| s.x);
    let Some(cut) = manual_cut.or_else(|| ev["automaticSplit"]["xNormalized"].as_f64()) else {
        return Vec::new();
    };
    let sealed = manual_cut
        .is_none()
        .then(|| ev["sourceCleanupGeometry"]["leafBoundaries"].as_object())
        .flatten();
    let left_end = sealed
        .and_then(|s| s.get("leftEndXNormalized")?.as_f64())
        .unwrap_or(cut)
        * paper.w;
    let right_start = sealed
        .and_then(|s| s.get("rightStartXNormalized")?.as_f64())
        .unwrap_or(cut)
        * paper.w;
    let cell = cohort_cell(paper);
    let page_number = (page.index + 1) as u32;
    let mut leaves = Vec::new();
    for (half, canvas_half) in [
        (PhysicalHalf::Left, CanvasHalf::Left),
        (PhysicalHalf::Right, CanvasHalf::Right),
    ] {
        let hs = half.as_str();
        if !kept.contains(&canvas_half)
            || output_placement(page, canvas_half) != PageAlignment::Ink
            || manual_content_box(page, canvas_half).is_some()
        {
            continue;
        }
        let Some(lm) = parse_landmarks(&ev["outputs"][hs]["printLandmarks"]) else {
            continue;
        };
        let (leaf_start, leaf_end) = if half == PhysicalHalf::Left {
            (0.0, left_end)
        } else {
            (right_start, paper.w)
        };
        let leaf_width = leaf_end - leaf_start;
        if leaf_width <= 0.0 || !leaf_width.is_finite() {
            continue;
        }
        let frame_w = lm.est_frame.map_or(0.0, |(l, r)| (r - l) * paper.w);
        leaves.push(PrintLeaf {
            page: page_number,
            half,
            cell,
            paper,
            leaf_start,
            leaf_width,
            trains: spread
                && lm.body_rows >= TRAINING_MIN_BODY_ROWS
                && frame_w > 0.0
                && (lm.body_left.is_some() || lm.body_right.is_some()),
            receives: lm.body_rows >= RECEIVING_MIN_BODY_ROWS,
            landmarks: lm,
        });
    }
    leaves
}

#[derive(Clone, Copy)]
struct SampleLm {
    leaf_x: f64,
    offset: f64,
    y: f64,
}
struct FrameSample {
    page: u32,
    half: PhysicalHalf,
    cell: (i64, i64),
    paper: PaperRect,
    width: f64,
    leaf_width: f64,
    body_left: Option<SampleLm>,
    body_right: Option<SampleLm>,
    head_center: Option<SampleLm>,
}
fn to_frame_sample(leaf: &PrintLeaf) -> Option<FrameSample> {
    let (fl, fr) = leaf.landmarks.est_frame?;
    let center = (fl + fr) * 0.5 * leaf.paper.w;
    let map = |pt: Option<Pt>| {
        pt.map(|p| SampleLm {
            leaf_x: p.x * leaf.paper.w - leaf.leaf_start,
            offset: p.x * leaf.paper.w - center,
            y: p.y * leaf.paper.h,
        })
    };
    Some(FrameSample {
        page: leaf.page,
        half: leaf.half,
        cell: leaf.cell,
        paper: leaf.paper,
        width: (fr - fl) * leaf.paper.w,
        leaf_width: leaf.leaf_width,
        body_left: map(leaf.landmarks.body_left),
        body_right: map(leaf.landmarks.body_right),
        head_center: map(leaf.landmarks.head_center),
    })
}

fn unique_ordered<T>(entries: &[T], coord: impl Fn(&T) -> f64) -> Vec<f64> {
    let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
    for e in entries {
        let v = coord(e);
        if seen.insert(v.to_bits()) {
            out.push(v);
        }
    }
    out
}
fn densest_window(values: &[f64]) -> Vec<usize> {
    let mut order: Vec<_> = values
        .iter()
        .copied()
        .enumerate()
        .map(|(i, v)| (v, i))
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let (mut best_s, mut best_e, mut s) = (0usize, 0usize, 0usize);
    for e in 1..=order.len() {
        while order[e - 1].0 - order[s].0 > FRAME_TOLERANCE_POINTS {
            s += 1;
        }
        let (size, best_size) = (e - s, best_e - best_s);
        let span = order[e - 1].0 - order[s].0;
        let best_span = if best_size == 0 {
            f64::INFINITY
        } else {
            order[best_e - 1].0 - order[best_s].0
        };
        if size > best_size || (size == best_size && span < best_span) {
            (best_s, best_e) = (s, e);
        }
    }
    order[best_s..best_e].iter().map(|&(_, i)| i).collect()
}
fn agreeing_landmarks<T: Copy>(observed: &[(SampleLm, T)], use_y: bool) -> Vec<(SampleLm, T)> {
    let mut best: Vec<(SampleLm, T)> = Vec::new();
    let mut consider = |win: &[(SampleLm, T)]| {
        if win.len() <= best.len() {
            return;
        }
        let offsets: Vec<f64> = win.iter().map(|e| e.0.offset).collect();
        let agreed: Vec<_> = densest_window(&offsets)
            .into_iter()
            .map(|i| win[i])
            .collect();
        if agreed.len() > best.len() {
            best = agreed;
        }
    };
    for lx in unique_ordered(observed, |e| e.0.leaf_x) {
        let xw: Vec<_> = observed
            .iter()
            .copied()
            .filter(|e| e.0.leaf_x >= lx && e.0.leaf_x <= lx + FRAME_TOLERANCE_POINTS)
            .collect();
        if !use_y {
            consider(&xw);
        } else {
            for ly in unique_ordered(&xw, |e| e.0.y) {
                let yw: Vec<_> = xw
                    .iter()
                    .copied()
                    .filter(|e| e.0.y >= ly && e.0.y <= ly + FRAME_TOLERANCE_POINTS)
                    .collect();
                consider(&yw);
            }
        }
    }
    best
}

fn fit_landmark(
    members: &[&FrameSample],
    pick: impl Fn(&FrameSample) -> Option<SampleLm>,
    use_y: bool,
) -> Option<(FrameLandmark, Vec<SampleLm>)> {
    let obs: Vec<_> = members
        .iter()
        .filter_map(|m| pick(m).map(|l| (l, ())))
        .collect();
    if obs.len() < FRAME_MIN_SHEETS {
        return None;
    }
    let win = agreeing_landmarks(&obs, use_y);
    if win.len() < FRAME_MIN_SHEETS {
        return None;
    }
    let offsets: Vec<f64> = win.iter().map(|(l, _)| l.offset).collect();
    let (lo, hi) = (
        offsets.iter().copied().reduce(f64::min)?,
        offsets.iter().copied().reduce(f64::max)?,
    );
    let lm = FrameLandmark {
        leaf_x_points: lower_median(win.iter().map(|(l, _)| l.leaf_x).collect()).max(0.0),
        offset_points: lower_median(offsets),
        support: win.len(),
        spread_points: hi - lo,
    };
    Some((lm, win.into_iter().map(|(l, _)| l).collect()))
}

fn fit_frame(members: &[&FrameSample], paper: PaperRect) -> Option<PrintFrame> {
    let first = *members.first()?;
    if members.len() < FRAME_MIN_SHEETS
        || paper.w > MAX_OFFSET_POINTS
        || paper.h > MAX_OFFSET_POINTS
    {
        return None;
    }
    let body_left = fit_landmark(members, |m| m.body_left, false).map(|(l, _)| l);
    let body_right = fit_landmark(members, |m| m.body_right, false).map(|(l, _)| l);
    if body_left.is_none() && body_right.is_none() {
        return None;
    }
    if let (Some(l), Some(r)) = (&body_left, &body_right) {
        if l.offset_points > r.offset_points {
            return None;
        }
    }
    let head_center =
        fit_landmark(members, |m| m.head_center, true).map(|(base, win)| HeadCenterLandmark {
            base,
            y_points: lower_median(win.iter().map(|p| p.y).collect()).max(0.0),
        });
    let width_points = lower_median(members.iter().map(|m| m.width).collect());
    let offsets_ok = [
        body_left.as_ref().map(|l| l.offset_points),
        body_right.as_ref().map(|l| l.offset_points),
        head_center.as_ref().map(|l| l.base.offset_points),
    ]
    .into_iter()
    .flatten()
    .all(|o| o.abs() <= MAX_OFFSET_POINTS);
    if !(width_points > 0.0 && offsets_ok) {
        return None;
    }
    let mut page_numbers: Vec<u32> = members.iter().map(|m| m.page).collect();
    page_numbers.sort_unstable();
    Some(PrintFrame {
        half: first.half,
        paper_width_points: paper.w,
        paper_height_points: paper.h,
        width_points,
        body_left,
        body_right,
        head_center,
        page_numbers,
    })
}

fn resolve_print_frames(samples: &[FrameSample]) -> Vec<PrintFrame> {
    let mut frames = Vec::new();
    for half in [PhysicalHalf::Left, PhysicalHalf::Right] {
        let mut ungrouped: Vec<usize> = samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.half == half)
            .map(|(i, _)| i)
            .collect();
        while !ungrouped.is_empty() {
            let mut key_cells: BTreeMap<String, (i64, i64)> = BTreeMap::new();
            for &i in &ungrouped {
                key_cells
                    .entry(cell_key(samples[i].cell))
                    .or_insert(samples[i].cell);
            }
            let (mut group, mut rep_idx) = (Vec::new(), ungrouped[0]);
            for &cell in key_cells.values() {
                let compat: Vec<usize> = ungrouped
                    .iter()
                    .copied()
                    .filter(|&i| cells_near(samples[i].cell, cell))
                    .collect();
                if compat.len() > group.len() {
                    rep_idx = *compat.iter().find(|&&i| samples[i].cell == cell).unwrap();
                    group = compat;
                }
            }
            let grouped: BTreeSet<usize> = group.iter().copied().collect();
            ungrouped.retain(|i| !grouped.contains(i));
            let med_w = lower_median(group.iter().map(|&i| samples[i].width).collect());
            let mut remaining: Vec<usize> = group
                .into_iter()
                .filter(|&i| {
                    let s = &samples[i];
                    s.width + FRAME_TOLERANCE_POINTS >= med_w
                        && s.width >= TRAINING_MIN_FRAME_SHARE * s.leaf_width
                })
                .collect();
            for _ in 0..MAX_CANDIDATES_PER_COHORT {
                let mut members = Vec::new();
                for lw in unique_ordered(&remaining, |&i| samples[i].width) {
                    let ww: Vec<usize> = remaining
                        .iter()
                        .copied()
                        .filter(|&i| {
                            let w = samples[i].width;
                            w >= lw && w <= lw + FRAME_TOLERANCE_POINTS
                        })
                        .collect();
                    for is_left in [true, false] {
                        let obs: Vec<_> = ww
                            .iter()
                            .filter_map(|&i| {
                                let l = if is_left {
                                    samples[i].body_left
                                } else {
                                    samples[i].body_right
                                };
                                l.map(|lm| (lm, i))
                            })
                            .collect();
                        let agreed = agreeing_landmarks(&obs, false);
                        if agreed.len() > members.len() {
                            members = agreed.into_iter().map(|(_, i)| i).collect();
                        }
                    }
                }
                let refs: Vec<_> = members.iter().map(|&i| &samples[i]).collect();
                let Some(frame) = fit_frame(&refs, samples[rep_idx].paper) else {
                    break;
                };
                frames.push(frame);
                let fitted: BTreeSet<usize> = members.into_iter().collect();
                remaining.retain(|i| !fitted.contains(i));
            }
        }
    }
    frames
}

#[derive(Clone, Copy)]
struct FrameMatch {
    landmark: &'static str,
    rank: u8,
    source: Pt,
    target_offset: f64,
    support: usize,
    spread: f64,
    residual: f64,
}
fn match_print_frame(frame: &PrintFrame, leaf: &PrintLeaf) -> Option<FrameMatch> {
    let lx = |p: Pt| p.x * leaf.paper.w - leaf.leaf_start;
    let qh = match (leaf.landmarks.head_center, &frame.head_center) {
        (Some(h), Some(fh))
            if (lx(h) - fh.base.leaf_x_points).abs() <= FRAME_TOLERANCE_POINTS
                && (h.y * leaf.paper.h - fh.y_points).abs() <= FRAME_TOLERANCE_POINTS =>
        {
            Some((h, fh))
        }
        _ => None,
    };
    let mut matches = Vec::new();
    for (landmark, rank, pt, fl) in [
        ("body-left", 0u8, leaf.landmarks.body_left, &frame.body_left),
        (
            "body-right",
            1u8,
            leaf.landmarks.body_right,
            &frame.body_right,
        ),
    ] {
        let (Some(pt), Some(fl)) = (pt, fl) else {
            continue;
        };
        let mut res = (lx(pt) - fl.leaf_x_points).abs();
        if let Some((h, fh)) = qh {
            let dist = (pt.x - h.x) * leaf.paper.w;
            res = res.min((dist - (fl.offset_points - fh.base.offset_points)).abs());
        }
        if res <= FRAME_TOLERANCE_POINTS {
            matches.push(FrameMatch {
                landmark,
                rank,
                source: pt,
                target_offset: fl.offset_points,
                support: fl.support,
                spread: fl.spread_points,
                residual: res,
            });
        }
    }
    matches.sort_by(|a, b| {
        b.support
            .cmp(&a.support)
            .then_with(|| a.spread.total_cmp(&b.spread))
            .then_with(|| a.residual.total_cmp(&b.residual))
            .then(a.rank.cmp(&b.rank))
    });
    if let Some(best) = matches.first().copied() {
        return Some(best);
    }
    let (h, fh) = qh?;
    let est = leaf.landmarks.est_frame;
    let corroborated = [
        (est.map(|e| e.0), &frame.body_left),
        (est.map(|e| e.1), &frame.body_right),
    ]
    .into_iter()
    .any(|(edge, fl)| {
        edge.zip(fl.as_ref()).is_some_and(|(e, fl)| {
            (e * leaf.paper.w - leaf.leaf_start - fl.leaf_x_points).abs() <= FRAME_TOLERANCE_POINTS
        })
    });
    corroborated.then_some(FrameMatch {
        landmark: "head-center",
        rank: 2,
        source: h,
        target_offset: fh.base.offset_points,
        support: fh.base.support,
        spread: fh.base.spread_points,
        residual: (lx(h) - fh.base.leaf_x_points).abs(),
    })
}

fn resolve_horizontal(
    frames: &[PrintFrame],
    page: &Page,
    record: &V,
    fallback: Option<&V>,
) -> BTreeMap<&'static str, V> {
    let mut anchors = BTreeMap::new();
    if frames.is_empty() {
        return anchors;
    }
    let frame_cell = |f: &PrintFrame| {
        cohort_cell(PaperRect {
            w: f.paper_width_points,
            h: f.paper_height_points,
        })
    };
    for leaf in collect_print_leaves(page, record, fallback) {
        if !leaf.receives {
            continue;
        }
        let mut cohort: Option<(String, (i64, i64))> = None;
        for f in frames.iter().filter(|f| f.half == leaf.half) {
            let fc = frame_cell(f);
            if fc == leaf.cell {
                cohort = Some((cell_key(fc), fc));
                break;
            }
            if cells_near(fc, leaf.cell) {
                let k = cell_key(fc);
                if cohort.as_ref().is_none_or(|(ck, _)| k < *ck) {
                    cohort = Some((k, fc));
                }
            }
        }
        let Some((_, target_cell)) = cohort else {
            continue;
        };
        let mut matching: Vec<&PrintFrame> = frames
            .iter()
            .filter(|f| f.half == leaf.half && frame_cell(f) == target_cell)
            .collect();
        matching.sort_by(|a, b| b.page_numbers.len().cmp(&a.page_numbers.len()));
        let Some(&winner) = matching.first() else {
            continue;
        };
        let matched = if let Some(&runner_up) = matching.get(1).filter(|r| {
            r.page_numbers.len() as f64 >= RIVAL_FRAME_SHARE * winner.page_numbers.len() as f64
        }) {
            let cands: Vec<_> = [winner, runner_up]
                .into_iter()
                .filter_map(|f| match_print_frame(f, &leaf).map(|m| (f, m)))
                .collect();
            let nearby = |f: &PrintFrame| {
                f.page_numbers
                    .iter()
                    .filter(|&&p| p.abs_diff(leaf.page) <= RIVAL_NEARBY_SHEETS)
                    .count()
                    >= RIVAL_NEARBY_SAMPLES
            };
            (cands.len() == 1 && nearby(cands[0].0)).then(|| cands[0].1)
        } else {
            match_print_frame(winner, &leaf)
        };
        if let Some(m) = matched {
            anchors.insert(
                leaf.half.as_str(),
                json!({
                    "source": { "xNormalized": m.source.x, "yNormalized": m.source.y },
                    "targetOffsetPoints": m.target_offset,
                    "landmark": m.landmark,
                }),
            );
        }
    }
    anchors
}

/// Two bounded streaming passes over source-ordered sheets.
pub fn calibrate(
    mut visit: impl FnMut(&mut dyn FnMut(&Page, &V, Option<&V>) -> Result<()>) -> Result<()>,
) -> Result<PlacementAnchorSummary> {
    let (mut tally, mut all_measured) = (PaperCohortTally::new(), true);
    let (mut sample_count, mut census_l, mut census_r) = (0usize, 0usize, 0usize);
    visit(&mut |page, record, fallback| {
        let weight = kept_halves(page, record).1.len();
        if weight > 0 {
            if let Some(rect) = effective_metadata(record, fallback).and_then(sheet_rect) {
                tally.add(rect, weight);
            } else {
                all_measured = false;
            }
        }
        for leaf in collect_print_leaves(page, record, fallback) {
            if leaf.trains {
                match leaf.half {
                    PhysicalHalf::Left => census_l += 1,
                    PhysicalHalf::Right => census_r += 1,
                }
            }
        }
        sample_count += collect_ink_tops(page, record, fallback, 0.0).len();
        Ok(())
    })?;

    let ref_h = tally.dominant_height();
    let tol = if all_measured && ref_h > 0.0 {
        FRAME_TOLERANCE_POINTS / ref_h
    } else {
        0.0
    };
    let y_targets = evenly_spaced_ordinals(sample_count, MAX_CLUSTERS);
    let l_targets = evenly_spaced_ordinals(census_l, SIDE_SAMPLE_LIMIT);
    let r_targets = evenly_spaced_ordinals(census_r, SIDE_SAMPLE_LIMIT);
    let (mut y_samples, mut frame_samples) = (
        Vec::with_capacity(y_targets.len()),
        Vec::with_capacity(l_targets.len() + r_targets.len()),
    );
    let (mut y_ord, mut l_ord, mut r_ord) = (0usize, 0usize, 0usize);

    visit(&mut |page, record, fallback| {
        for leaf in collect_print_leaves(page, record, fallback) {
            if !leaf.trains {
                continue;
            }
            let (targets, ord) = match leaf.half {
                PhysicalHalf::Left => (&l_targets, &mut l_ord),
                PhysicalHalf::Right => (&r_targets, &mut r_ord),
            };
            if targets.contains(ord) {
                if let Some(s) = to_frame_sample(&leaf) {
                    frame_samples.push(s);
                }
            }
            *ord += 1;
        }
        let page_number = (page.index + 1) as u32;
        for (half, y) in collect_ink_tops(page, record, fallback, ref_h) {
            if y_targets.contains(&y_ord) {
                y_samples.push((page_number, half, y));
            }
            y_ord += 1;
        }
        Ok(())
    })?;

    let (clusters, top_edge_normalized) = snap_anchors(y_samples, tol);
    Ok(PlacementAnchorSummary {
        schema_version: 2,
        sample_count,
        reference_height_points: ref_h,
        tolerance_normalized: tol,
        top_edge_normalized,
        clusters,
        print_frames: resolve_print_frames(&frame_samples),
    })
}

pub fn resolve_sheet(
    summary: &PlacementAnchorSummary,
    page: &Page,
    record: &V,
    fallback: Option<&V>,
) -> Map<String, V> {
    let tops = collect_ink_tops(page, record, fallback, summary.reference_height_points);
    let vertical = resolve_vertical(summary, &tops);
    let horizontal = resolve_horizontal(&summary.print_frames, page, record, fallback);
    let mut out = Map::new();
    for half in HALVES {
        let (y, x) = (vertical.get(half).copied(), horizontal.get(half));
        if y.is_some() || x.is_some() {
            let mut anchor = Map::new();
            if let Some(y) = y {
                anchor.insert("yNormalized".into(), json!(y));
            }
            if let Some(x) = x {
                anchor.insert("x".into(), x.clone());
            }
            out.insert(half.into(), V::Object(anchor));
        }
    }
    out
}

pub fn apply_sheet(
    summary: &PlacementAnchorSummary,
    settings: &V,
    page: &Page,
    record: &mut V,
    fallback: Option<&V>,
) {
    if !uses_ink_alignment(settings) {
        return;
    }
    let mut merged = resolve_sheet(summary, page, record, fallback);
    if let Some(explicit) = record["placementAnchors"].as_object() {
        for (half, anchor) in explicit {
            merged.insert(half.clone(), anchor.clone());
        }
    }
    if !merged.is_empty() {
        record["placementAnchors"] = V::Object(merged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{plan_page, CanvasAccumulator, Sheet};

    fn assert_json_close(actual: &V, expected: &V, ctx: &str) {
        match (actual, expected) {
            (V::Number(a), V::Number(b)) => {
                let (af, bf) = (a.as_f64().unwrap(), b.as_f64().unwrap());
                assert!(
                    (af - bf).abs() <= 1e-12 * (1.0 + bf.abs()),
                    "{ctx}: actual={af} expected={bf}"
                );
            }
            (V::Array(a), V::Array(b)) => {
                assert_eq!(a.len(), b.len(), "{ctx}: len mismatch");
                for (i, (av, bv)) in a.iter().zip(b.iter()).enumerate() {
                    assert_json_close(av, bv, &format!("{ctx}[{i}]"));
                }
            }
            (V::Object(a), V::Object(b)) => {
                let ak: BTreeSet<_> = a.keys().collect();
                let bk: BTreeSet<_> = b.keys().collect();
                assert_eq!(ak, bk, "{ctx}: keys mismatch");
                for k in ak {
                    assert_json_close(&a[k], &b[k], &format!("{ctx}.{k}"));
                }
            }
            _ => assert_eq!(actual, expected, "{ctx}"),
        }
    }

    fn box_json(x: f64, y: f64, w: f64, h: f64) -> V {
        json!({"rotationDegrees":0,"xNormalized":x,"yNormalized":y,"widthNormalized":w,"heightNormalized":h})
    }

    #[test]
    fn typescript_calibration_goldens() {
        let cases: Vec<V> = serde_json::from_str(include_str!(
            "../../protocol-fixtures/scan-calibration.json"
        ))
        .unwrap();
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let options = &case["options"];
            let records = case["records"].as_array().unwrap();
            let summary = calibrate(|f| {
                for r in records {
                    let page = r["pageNumber"].as_u64().unwrap() as usize;
                    let planned = plan_page(page - 1, options, r)?;
                    f(&planned, r, None)?;
                }
                Ok(())
            })
            .unwrap();
            assert_json_close(
                &serde_json::to_value(&summary).unwrap(),
                &case["summary"],
                &format!("{name}.summary"),
            );
            for (k, expected) in case["resolvedByPage"].as_object().unwrap() {
                let page: usize = k.parse().unwrap();
                let r = records
                    .iter()
                    .find(|r| r["pageNumber"].as_u64() == Some(page as u64))
                    .unwrap();
                let planned = plan_page(page - 1, options, r).unwrap();
                assert_json_close(
                    &V::Object(resolve_sheet(&summary, &planned, r, None)),
                    expected,
                    &format!("{name}.resolvedByPage[{k}]"),
                );
            }
            for q in case["queries"].as_array().unwrap() {
                let opts = if q["options"].is_null() {
                    options
                } else {
                    &q["options"]
                };
                let r = &q["record"];
                let page = r["pageNumber"].as_u64().unwrap() as usize;
                let planned = plan_page(page - 1, opts, r).unwrap();
                assert_json_close(
                    &V::Object(resolve_sheet(&summary, &planned, r, None)),
                    &q["anchors"],
                    &format!("{name}.queries[{}]", q["name"].as_str().unwrap()),
                );
            }
        }
    }

    #[test]
    fn calibrates_across_1024_page_window_boundary() {
        let mut opts = json!({"layoutMode":"auto","matchPageSize":true,"crop":true,"pageAlignment":"ink","pageOverrides":{}});
        let single = |page: u32| {
            json!({
                "pageNumber": page, "classification": "single-uncut-page",
                "sourcePageMetadata": {"widthPoints": 612.0, "heightPoints": if page == 512 { 396.0 } else { 792.0 }, "rotation": 0},
                "pagePlanEvidence": {"pageNumber": page, "rotationDegrees": 0, "layoutClassification": "single-uncut-page", "outputs": {"full": {"contentBox": box_json(0.1, if page == 1 { 0.1 } else { 0.2 }, 0.8, 0.7)}}}
            })
        };
        let initial = calibrate(|f| {
            (1..=1025u32).try_for_each(|p| {
                let r = single(p);
                let planned = plan_page(p as usize - 1, &opts, &r)?;
                f(&planned, &r, None)
            })
        })
        .unwrap();
        assert_eq!(initial.sample_count, 1025);
        assert_eq!(initial.reference_height_points, 792.0);
        assert!((initial.top_edge_normalized - 0.2).abs() < 1e-12);

        opts["pageOverrides"]["1"] = json!({"excluded": true});
        opts["pageOverrides"]["2"] =
            json!({"manualContentBoxes": {"full": box_json(0.1, 0.3, 0.8, 0.6)}});
        opts["pageOverrides"]["3"] = json!({"placementOverrides": {"full": "top-center"}});
        let updated = calibrate(|f| {
            (1..=1025u32).try_for_each(|p| {
                let r = single(p);
                let planned = plan_page(p as usize - 1, &opts, &r)?;
                f(&planned, &r, None)
            })
        })
        .unwrap();
        assert_eq!(updated.sample_count, 1023);
        let r2 = single(2);
        let p2 = plan_page(1, &opts, &r2).unwrap();
        let a2 = resolve_sheet(&updated, &p2, &r2, None);
        assert!((a2["full"]["yNormalized"].as_f64().unwrap() - 0.1).abs() < 1e-12);

        let spread_opts = json!({"layoutMode":"auto","matchPageSize":true,"crop":true,"pageAlignment":"ink","pageOverrides":{}});
        let spread = |page: u32| {
            json!({
                "pageNumber": page, "classification": "two-page-spread",
                "sourcePageMetadata": {"widthPoints": 800.0, "heightPoints": 600.0, "rotation": 0},
                "pagePlanEvidence": {
                    "pageNumber": page, "rotationDegrees": 0, "layoutClassification": "two-page-spread",
                    "automaticSplit": {"xNormalized": 0.5, "rotationDegrees": 0},
                    "outputs": {
                        "left": {"contentBox": box_json(0.075, 0.09, 0.36, 0.7), "printLandmarks": {"bodyRows": 14, "bodyLeft": {"xNormalized": 0.075, "yNormalized": 0.34}, "bodyRight": {"xNormalized": 0.435, "yNormalized": 0.34}, "headCenter": {"xNormalized": 0.255, "yNormalized": 0.1}, "estimatedFrame": {"leftXNormalized": 0.075, "rightXNormalized": 0.435}}},
                        "right": {"contentBox": box_json(0.565, 0.094, 0.36, 0.7), "printLandmarks": {"bodyRows": 14, "bodyLeft": {"xNormalized": 0.565, "yNormalized": 0.34}, "bodyRight": {"xNormalized": 0.925, "yNormalized": 0.34}, "headCenter": {"xNormalized": 0.745, "yNormalized": 0.1}, "estimatedFrame": {"leftXNormalized": 0.565, "rightXNormalized": 0.925}}}
                    }
                }
            })
        };
        let large = calibrate(|f| {
            (1..=1050u32).try_for_each(|p| {
                let r = spread(p);
                let planned = plan_page(p as usize - 1, &spread_opts, &r)?;
                f(&planned, &r, None)
            })
        })
        .unwrap();
        assert_eq!(large.sample_count, 2100);
        assert_eq!(large.print_frames.len(), 2);
        assert_eq!(large.print_frames[0].page_numbers.len(), 128);
        assert_eq!(large.print_frames[1].page_numbers.len(), 128);
        assert_eq!(*large.print_frames[0].page_numbers.first().unwrap(), 1);
        assert_eq!(*large.print_frames[0].page_numbers.last().unwrap(), 1050);
        let r1040 = spread(1040);
        let p1040 = plan_page(1039, &spread_opts, &r1040).unwrap();
        let a1040 = resolve_sheet(&large, &p1040, &r1040, None);
        assert_eq!(a1040["left"]["x"]["landmark"], "body-left");
        assert_eq!(a1040["right"]["x"]["landmark"], "body-left");
    }
    #[test]
    fn rival_frames_that_both_miss_a_leaf_leave_it_unanchored() {
        let opts = json!({"layoutMode":"auto","matchPageSize":true,"crop":true,"pageAlignment":"ink","pageOverrides":{}});
        let record = json!({
            "pageNumber": 50, "classification": "two-page-spread",
            "sourcePageMetadata": {"widthPoints": 800.0, "heightPoints": 600.0, "rotation": 0},
            "pagePlanEvidence": {
                "pageNumber": 50, "rotationDegrees": 0, "layoutClassification": "two-page-spread",
                "automaticSplit": {"xNormalized": 0.5, "rotationDegrees": 0},
                "outputs": {
                    "left": {"contentBox": box_json(0.075, 0.09, 0.36, 0.7), "printLandmarks": {"bodyRows": 14, "bodyLeft": {"xNormalized": 0.075, "yNormalized": 0.34}, "bodyRight": {"xNormalized": 0.435, "yNormalized": 0.34}, "estimatedFrame": {"leftXNormalized": 0.075, "rightXNormalized": 0.435}}}
                }
            }
        });
        // Two equally supported frames for the left leaf, both printed far
        // from where this leaf's body starts and ends.
        let rival = |offset: f64| PrintFrame {
            half: PhysicalHalf::Left,
            paper_width_points: 800.0,
            paper_height_points: 600.0,
            width_points: 288.0,
            body_left: Some(FrameLandmark {
                leaf_x_points: 200.0 + offset,
                offset_points: 0.0,
                support: 10,
                spread_points: 0.0,
            }),
            body_right: None,
            head_center: None,
            page_numbers: (1..=10).collect(),
        };
        let summary = PlacementAnchorSummary {
            schema_version: 2,
            sample_count: 20,
            reference_height_points: 600.0,
            tolerance_normalized: 0.0,
            top_edge_normalized: 0.0,
            clusters: Vec::new(),
            print_frames: vec![rival(0.0), rival(60.0)],
        };
        let planned = plan_page(49, &opts, &record).unwrap();
        let anchors = resolve_sheet(&summary, &planned, &record, None);
        assert!(anchors.get("left").is_none_or(|a| a["x"].is_null()));
    }

    #[test]
    fn canvas_and_anchors_agree_on_kept_halves() {
        let lm = |x: f64| json!({"bodyRows":14,"bodyLeft":{"xNormalized":x,"yNormalized":0.34},"bodyRight":{"xNormalized":x+0.36,"yNormalized":0.34},"headCenter":{"xNormalized":x+0.18,"yNormalized":0.1},"estimatedFrame":{"leftXNormalized":x,"rightXNormalized":x+0.36}});
        let half = |x: f64, y: f64, blank: bool, with_box: bool| {
            let mut v = json!({"blankVerdict": if blank { "blank" } else { "kept" }, "printLandmarks": lm(x)});
            if !blank || with_box {
                v["contentBox"] = box_json(x, y, 0.36, 0.7);
            }
            v
        };
        let spread = |p: usize, h: f64, lb: bool, rb: bool, with_box: bool| json!({"pageNumber":p,"classification":"two-page-spread","sourcePageMetadata":{"widthPoints":800.0,"heightPoints":h,"rotation":0,"sourceDpi":300.0},"pagePlanEvidence":{"pageNumber":p,"rotationDegrees":0,"layoutClassification":"two-page-spread","automaticSplit":{"xNormalized":0.5,"rotationDegrees":0},"outputs":{"left":half(0.075,0.09,lb,with_box),"right":half(0.565,0.094,rb,with_box)}}});

        // Sheets 1..=5: 800x600 spreads (10 kept); 6..=8: 800x900 blank spreads (6 blank);
        // 9: 800x600 half-blank (left blank, right kept). Skipping -> ref_h 600; keeping -> 900.
        // (name, own_files, lossless, dewarp, ev_box, manual_box, expect_kept)
        let cases = [
            ("blank-half", false, false, false, false, false, false),
            ("own-files", true, false, false, false, false, true),
            ("lossless", false, true, false, false, false, true),
            ("dewarp", false, false, true, false, false, true),
            ("evidence-box", false, false, false, true, false, true),
            ("manual-box", false, false, false, false, true, true),
        ];
        for (name, own_files, lossless, dewarp, ev_box, manual_box, expect_kept) in cases {
            let mut opts = json!({"layoutMode":"auto","matchPageSize":true,"crop":true,"pageAlignment":"ink","skipBlankPages":true,"preserveOriginalQuality":lossless,"autoDewarp":dewarp,"marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
            if manual_box {
                let both = json!({"manualContentBoxes":{"left":box_json(0.075,0.09,0.36,0.7),"right":box_json(0.565,0.094,0.36,0.7)}});
                for p in ["6", "7", "8"] {
                    opts["pageOverrides"][p] = both.clone();
                }
                opts["pageOverrides"]["9"] =
                    json!({"manualContentBoxes":{"left":box_json(0.075,0.09,0.36,0.7)}});
            }
            let build = |s: &V| -> Vec<(Page, V)> {
                (1..=9usize)
                    .map(|p| {
                        let (h, lb, rb) = match p {
                            1..=5 => (600.0, false, false),
                            6..=8 => (900.0, true, true),
                            _ => (600.0, true, false),
                        };
                        let r = spread(p, h, lb, rb, ev_box);
                        let sh = Sheet {
                            view: r["sourcePageMetadata"].clone(),
                            dpi: 300.0,
                            has_associated_files: own_files && p >= 6,
                            ..Sheet::default()
                        };
                        (sh.page(p - 1, s, &r, false).unwrap(), r)
                    })
                    .collect()
            };
            let pages = build(&opts);
            let summary = calibrate(|f| pages.iter().try_for_each(|(p, r)| f(p, r, None))).unwrap();
            let a9 = resolve_sheet(&summary, &pages[8].0, &pages[8].1, None);
            let expected_h = if expect_kept { 900.0 } else { 600.0 };
            assert_eq!(summary.reference_height_points, expected_h, "ref_h {name}");
            assert_eq!(a9.get("left").is_some(), expect_kept, "left {name}");
            assert_eq!(a9["right"]["x"]["landmark"], "body-left", "right {name}");
            if expect_kept && !manual_box {
                assert_eq!(a9["left"]["x"]["landmark"], "body-left", "left x {name}");
            } else if manual_box {
                assert!(a9["left"]["yNormalized"].is_f64(), "manual y {name}");
            }

            let canvas_h = |ps: &[(Page, V)], s: &V| {
                let mut acc = CanvasAccumulator::new(false);
                for (p, r) in ps {
                    acc.add(p, r, s);
                }
                acc.finish_with_review(true).0.unwrap().canvas.height_points
            };
            let mut paper_opts = opts.clone();
            paper_opts["crop"] = json!(false);
            assert_eq!(
                canvas_h(&build(&paper_opts), &paper_opts),
                expected_h,
                "canvas {name}"
            );
            let crop_h = canvas_h(&pages, &opts);
            if ev_box || manual_box {
                assert!(crop_h > 600.0, "crop keeps blank box {name}");
            } else if !expect_kept {
                assert!(crop_h < 500.0, "crop skips blank {name}");
            }
        }

        // Unknown classification emits only Full in both canvas sizing and anchors.
        let opts = json!({"layoutMode":"auto","matchPageSize":true,"crop":false,"pageAlignment":"ink","pageOverrides":{}});
        let unknown = json!({"pageNumber":1,"sourcePageMetadata":{"widthPoints":800.0,"heightPoints":600.0,"rotation":0,"sourceDpi":300.0},"pagePlanEvidence":{"pageNumber":1,"rotationDegrees":0,"outputs":{"full":{"contentBox":box_json(0.1,0.15,0.8,0.7)},"left":{"contentBox":box_json(0.05,0.1,0.4,0.7)},"right":{"contentBox":box_json(0.55,0.2,0.4,0.7)}}}});
        let page = plan_page(0, &opts, &unknown).unwrap();
        let mut acc = CanvasAccumulator::new(false);
        acc.add(&page, &unknown, &opts);
        let width = acc.finish_with_review(true).0.unwrap().canvas.width_points;
        assert_eq!(width, 800.0);
        let summary = calibrate(|f| f(&page, &unknown, None)).unwrap();
        assert_eq!(summary.sample_count, 1);
        let keys: Vec<_> = resolve_sheet(&summary, &page, &unknown, None)
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, vec!["full"]);
    }
}
