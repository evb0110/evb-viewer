use crate::{policy::*, Result};
use evb_pdf_page_ops::ScanSource;
use evb_pdf_tile::{SinglePageSlice, TileBackground, MAX_PDF_BYTES, MAX_TILE_PIXELS};
use evb_scan_cleanup::{
    engine::{document_analysis::AlternateView, lossless_placement::PdfPageGeometry},
    job::Page,
    protocol::manifest_v3::DocumentCanvas,
};
use serde_json::{json, Value as V};

pub struct Sheet {
    pub view: V,
    pub media: Option<V>,
    pub annotated: bool,
    pub complete: bool,
    pub binary: bool,
    pub facing: bool,
    pub background: Option<f64>,
    pub detected: bool,
    pub dpi: f64,
}
/// Match the inventory reducer's area-first ordering. A mask belongs to the
/// image it selects, so that image cannot also be the continuous background.
fn raster_facts(page: &V) -> (Option<f64>, bool, Option<f64>) {
    let unit = page["userUnit"].as_f64().unwrap_or(1.);
    let scale = |dpi: u64| (dpi as f64 / unit).round().max(1.);
    let mut masks = std::collections::BTreeSet::new();
    let mut tones = Vec::new();
    let mut image = (0, 0);
    let mut binary = (0, 0);
    let mut bilevel = false;
    for row in page["rasterUses"].as_array().into_iter().flatten() {
        let field = |k: &str| row[k].as_u64().unwrap_or(0);
        let area = field("widthPx").saturating_mul(field("heightPx"));
        let dpi = field("xPpi").max(field("yPpi"));
        let valid = area > 0 && area <= 9_007_199_254_740_991 && dpi > 0;
        let id = field("objectNumber");
        let kind = row["kind"].as_str().unwrap_or_default();
        if field("bitsPerComponent") == 1 && matches!(kind, "image" | "mask" | "smask" | "stencil")
        {
            bilevel = true;
            if id > 0 {
                masks.insert(id);
            }
            if valid {
                binary = binary.max((area, dpi));
            }
        }
        if kind == "image" && valid {
            image = image.max((area, dpi));
            if field("bitsPerComponent") > 1 && id > 0 {
                tones.push((id, area, dpi));
            }
        }
    }
    if image.0 == 0 {
        return (None, false, None);
    }
    let dpi = if binary.0 * 100 >= image.0 * 95 {
        binary.1.max(image.1)
    } else {
        image.1
    };
    let background = tones
        .into_iter()
        .filter(|(id, _, _)| bilevel && !masks.contains(id))
        .map(|(_, area, dpi)| (area, dpi))
        .max()
        .map(|(_, dpi)| scale(dpi));
    (Some(scale(dpi)), bilevel, background)
}

#[test]
fn typescript_raster_inventory() {
    let cases: Vec<V> =
        serde_json::from_str(include_str!("../../protocol-fixtures/scan-rasters.json")).unwrap();
    for case in cases {
        let (dpi, binary, background) = raster_facts(&case["page"]);
        let result = &case["result"];
        assert_eq!(
            (dpi, Some(binary), background),
            (result[0].as_f64(), result[1].as_bool(), result[2].as_f64()),
            "{case}"
        );
    }
}
pub fn inspect(source: &mut ScanSource<'_>) -> Result<Vec<Sheet>> {
    let mut sheets = vec![];
    for first in (1..=source.page_count()).step_by(128) {
        let data: V =
            serde_json::from_slice(&source.inspect(first, source.page_count().min(first + 127))?)?;
        for p in data["pages"].as_array().ok_or("No page inventory")? {
            let mut view = p.clone();
            let map = view.as_object_mut().ok_or("Invalid page")?;
            for k in [
                "rasterUses",
                "hasAnnotations",
                "rasterInventoryComplete",
                "rasterInventoryIncompleteReason",
                "popplerRotation",
            ] {
                map.remove(k);
            }
            let (detected, binary, background) = raster_facts(p);
            let dpi = detected.or_else(|| dominant(p)).unwrap_or_default();
            let media = if num(&p["mediaWidthPoints"]) > num(&p["widthPoints"]) + 0.01
                || num(&p["mediaHeightPoints"]) > num(&p["heightPoints"]) + 0.01
            {
                let mut v = view.clone();
                for (field, key) in [
                    ("widthPoints", "mediaWidthPoints"),
                    ("heightPoints", "mediaHeightPoints"),
                    ("xPoints", "mediaXPoints"),
                    ("yPoints", "mediaYPoints"),
                ] {
                    v[field] = p[key].clone();
                }
                Some(v)
            } else {
                None
            };
            sheets.push(Sheet {
                view,
                media,
                annotated: p["hasAnnotations"] == true,
                complete: p["rasterInventoryComplete"] == true,
                binary,
                facing: false,
                background,
                detected: dpi > 0.,
                dpi,
            });
        }
    }
    let default = sheets.iter().map(|s| s.dpi).fold(0., f64::max);
    let mut sizes = std::collections::BTreeSet::new();
    for sheet in &sheets {
        let (x, y) = physical(&sheet.view);
        if sizes.len() < 4096 && x > 0. && y > 0. {
            sizes.insert((x.round() as i64, y.round() as i64));
        }
    }
    for s in &mut sheets {
        let (x, y) = physical(&s.view);
        s.facing = x > y
            && (-1..=1).any(|dx| {
                (-1..=1).any(|dy| {
                    sizes.contains(&((x / 2.).round() as i64 + dx, y.round() as i64 + dy))
                })
            });
        if !s.detected {
            s.dpi = if default > 0. { default } else { 300. }
        }
    }
    Ok(sheets)
}
impl Sheet {
    pub fn view(&self, media: bool) -> &V {
        if media {
            self.media.as_ref().unwrap_or(&self.view)
        } else {
            &self.view
        }
    }
    pub fn page(&self, index: usize, settings: &V, record: &V, detect: bool) -> Result<Page> {
        let p = override_for(settings, index + 1);
        let evidence = &record["pagePlanEvidence"];
        let replay = evidence["rotationDegrees"] == p["rotationDegrees"]
            && evidence["pageNumber"] == index + 1
            && evidence["layoutClassification"] == record["classification"];
        let view = self.view(record["alternateView"] == true);
        let size = physical(view);
        let a = analysis(size, self.dpi);
        let mode = p["outputModeOverride"]
            .as_str()
            .or(settings["outputMode"].as_str())
            .unwrap_or("auto");
        let lossless = settings["preserveOriginalQuality"] == true;
        let resolved = if mode == "auto" && !detect {
            record["recommendedOutputMode"].as_str().unwrap_or("auto")
        } else {
            mode
        };
        let req = requested(
            self.dpi,
            !matches!(resolved, "grayscale" | "color"),
            self.detected,
        );
        let dpi = if detect || lossless {
            a
        } else {
            bounded(size, req, limit(resolved))
        };
        let mut input = json!({"options":settings,"facingPairGeometry":self.facing,"pageOverride":p,"dpi":dpi,"requestedRenderDpi":if detect{a as f64}else{req},"sourceDpi":self.dpi,"sourceHasBilevelLayer":self.binary,"sourceBackgroundDpi":self.background,"qualityPath":if lossless{"lossless"}else{"raster"},"experimental":{"autoDewarp":settings["autoDewarp"]==true},"placementAnchors":record["placementAnchors"]});
        if let Some(depth) = settings.get("autoDewarpDepth") {
            input["experimental"]["autoDewarpDepth"] = depth.clone();
        }
        if !detect {
            input["resolvedOutputMode"] = json!(resolved);
            input["preferSoftAlphaForeground"] =
                record["softAlphaForegroundRecommendation"].clone();
            if replay {
                input["observedLayout"] = record["classification"].clone();
                for k in ["sourceCleanupGeometry", "automaticSplit"] {
                    input[k] = evidence[k].clone();
                }
                if let Some(outputs) = evidence["outputs"].as_object() {
                    for (half, out) in outputs {
                        for (src, dst) in [
                            ("contentBox", "automaticContentBoxes"),
                            ("detectedSkewDegrees", "automaticSkewDegrees"),
                            ("textToneDiagnostics", "resolvedTextToneDiagnostics"),
                        ] {
                            if !out[src].is_null() {
                                input[dst][half] = out[src].clone();
                            }
                        }
                    }
                }
            }
        }
        let options: evb_scan_cleanup::CleanupOptions = serde_json::from_value(effective(&input))?;
        let alternate = self.media.as_ref().filter(|_| detect).map(|media| {
            let (w, h) = physical(media);
            let mut alt = options.clone();
            alt.dpi = analysis((w, h), self.dpi) as f64;
            alt.requested_render_dpi = Some(alt.dpi);
            AlternateView {
                primary_width_points: size.0,
                primary_height_points: size.1,
                width_points: w,
                height_points: h,
                options: alt,
            }
        });
        let geometry = PdfPageGeometry {
            x_points: num(&view["xPoints"]),
            y_points: num(&view["yPoints"]),
            width_points: num(&view["widthPoints"]),
            height_points: num(&view["heightPoints"]),
            rotation: view["rotation"].as_i64().unwrap_or(0),
            source_dpi: self.dpi,
            user_unit: view["userUnit"].as_f64(),
        };
        Ok(Page {
            index,
            options,
            geometry,
            alternate,
            document_prior: serde_json::from_value(record["documentPrior"].clone())?,
        })
    }
}
type Size = (f64, f64);
type Cell = (i32, i32);

const COHORT_STEP: f64 = 1.01;
const MAX_COHORTS: usize = 64;
const MATCHED_SIZE_REFERENCE_QUANTILE: f64 = 0.9;
const MATCHED_SIZE_MATERIAL_RATIO: f64 = 1.2;
const MATCHED_SIZE_REVIEW_MAX_ENTRIES: usize = 64;

fn cell((w, h): Size) -> Cell {
    let step = COHORT_STEP.ln();
    (
        (w.ln() / step).round() as i32,
        (h.ln() / step).round() as i32,
    )
}
fn near(a: Cell, b: Cell) -> bool {
    a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1
}
fn is_larger_rect(candidate: Size, current: Size) -> bool {
    let cand_area = candidate.0 * candidate.1;
    let cur_area = current.0 * current.1;
    cand_area > cur_area
        || (cand_area == cur_area && candidate.0 > current.0)
        || (cand_area == cur_area && candidate.0 == current.0 && candidate.1 > current.1)
}
fn dominant_paper(votes: &[(Cell, Size, usize)]) -> Option<(Cell, Size)> {
    let mut total = 0usize;
    let mut cohorts: std::collections::BTreeMap<Cell, (usize, Size)> =
        std::collections::BTreeMap::new();
    for &(key, size, weight) in votes {
        total += weight;
        if let Some((n, largest)) = cohorts.get_mut(&key) {
            *n += weight;
            if is_larger_rect(size, *largest) {
                *largest = size;
            }
            continue;
        }
        cohorts.insert(key, (weight, size));
        if cohorts.len() > MAX_COHORTS {
            let mut counts: Vec<usize> = cohorts.values().map(|(c, _)| *c).collect();
            counts.sort_unstable_by(|a, b| b.cmp(a));
            let cut = counts[MAX_COHORTS];
            cohorts.retain(|_, (c, _)| {
                *c = c.saturating_sub(cut);
                *c > 0
            });
        }
    }
    if total == 0 {
        return None;
    }
    let mut best: Option<(usize, Cell, Size)> = None;
    for &key in cohorts.keys() {
        let mut n = 0usize;
        let mut size = (0., 0.);
        for (&other, &(count, rect)) in &cohorts {
            if near(key, other) {
                n += count;
                if is_larger_rect(rect, size) {
                    size = rect;
                }
            }
        }
        if n * 4 >= total * 3
            && best.is_none_or(|(count, _, best_size)| {
                n > count || (n == count && is_larger_rect(size, best_size))
            })
        {
            best = Some((n, key, size));
        }
    }
    best.map(|(_, k, s)| (k, s))
}
fn placement_scale(long: f64, dpi: f64) -> f64 {
    if (dpi - 72.).abs() > 0.5 || long * 25.4 / 72. <= 500. {
        return 1.;
    }
    let target = if long * dpi * 25.4 / 72. / 300. <= 500. {
        300.
    } else {
        600.
    };
    target / dpi
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CanvasHalf {
    Full,
    Left,
    Right,
}
impl CanvasHalf {
    fn key(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
    fn review_label(self) -> &'static str {
        match self {
            Self::Full => "whole",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewAxes {
    Width,
    Height,
    Both,
}
impl ReviewAxes {
    fn as_str(self) -> &'static str {
        match self {
            Self::Width => "width",
            Self::Height => "height",
            Self::Both => "both",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewRole {
    SetsSize,
    OversizedPeer,
    FittedToCanvas,
}
impl ReviewRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::SetsSize => "sets-size",
            Self::OversizedPeer => "oversized-peer",
            Self::FittedToCanvas => "fitted-to-canvas",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CroppedOutput {
    page_number: u32,
    half: CanvasHalf,
    width_points: f64,
    height_points: f64,
}

#[derive(Clone, Copy, Debug)]
struct ReviewEntry {
    page_number: u32,
    half: CanvasHalf,
    axes: ReviewAxes,
    role: ReviewRole,
    width_points: f64,
    height_points: f64,
}

#[derive(Default)]
struct CroppedCohort {
    width_points: f64,
    height_points: f64,
    widths: std::collections::BTreeMap<i32, (usize, f64)>,
    heights: std::collections::BTreeMap<i32, (usize, f64)>,
}

impl CroppedCohort {
    fn add_hist(hist: &mut std::collections::BTreeMap<i32, (usize, f64)>, value: f64) {
        let bin = (value.ln() / COHORT_STEP.ln()).round() as i32;
        hist.entry(bin)
            .and_modify(|(c, m)| {
                *c += 1;
                *m = m.max(value);
            })
            .or_insert((1, value));
    }
    fn push(&mut self, width_points: f64, height_points: f64) {
        self.width_points = self.width_points.max(width_points);
        self.height_points = self.height_points.max(height_points);
        Self::add_hist(&mut self.widths, width_points);
        Self::add_hist(&mut self.heights, height_points);
    }
}

struct ClassifiedPage {
    key: Cell,
    size: Size,
    produced_count: usize,
    crop_vote_weight: usize,
    outputs: Vec<CroppedOutput>,
}

#[derive(Clone, Copy, Debug)]
struct ReviewCandidate {
    output: CroppedOutput,
    axes: ReviewAxes,
    fitted: bool,
}

fn insert_earliest<T>(list: &mut Vec<T>, item: T, key: impl Fn(&T) -> (u32, CanvasHalf)) {
    let item_key = key(&item);
    if list.len() >= MATCHED_SIZE_REVIEW_MAX_ENTRIES && key(list.last().unwrap()) <= item_key {
        return;
    }
    let pos = list.partition_point(|existing| key(existing) < item_key);
    list.insert(pos, item);
    if list.len() > MATCHED_SIZE_REVIEW_MAX_ENTRIES {
        list.pop();
    }
}

struct ReviewTracker {
    has_dominant: bool,
    dominant: Option<Cell>,
    dominant_target: Size,
    ref_size: Size,
    canvas: Size,
    max_mat_w: f64,
    max_mat_h: f64,
    w_setters: Vec<CroppedOutput>,
    h_setters: Vec<CroppedOutput>,
    first_entries: Vec<ReviewCandidate>,
    last_review_page: Option<u32>,
    total_count: usize,
}

impl ReviewTracker {
    fn new(
        has_dominant: bool,
        dominant: Option<Cell>,
        dominant_target: Size,
        ref_size: Size,
    ) -> Self {
        Self {
            has_dominant,
            dominant,
            dominant_target,
            ref_size,
            canvas: dominant_target,
            max_mat_w: 0.,
            max_mat_h: 0.,
            w_setters: Vec::new(),
            h_setters: Vec::new(),
            first_entries: Vec::new(),
            last_review_page: None,
            total_count: 0,
        }
    }
    fn record_review_page(&mut self, page_number: u32) {
        if self.last_review_page != Some(page_number) {
            self.last_review_page = Some(page_number);
            self.total_count += 1;
        }
    }
    fn push(&mut self, cohort_key: Option<Cell>, output: CroppedOutput) {
        let is_dom = self
            .dominant
            .is_some_and(|dom_key| cohort_key.is_some_and(|cell_key| near(cell_key, dom_key)));
        if self.has_dominant && !is_dom {
            if let Some(axes) = material_axes(
                (output.width_points, output.height_points),
                self.dominant_target,
            ) {
                self.record_review_page(output.page_number);
                insert_earliest(
                    &mut self.first_entries,
                    ReviewCandidate {
                        output,
                        axes,
                        fitted: true,
                    },
                    |c| (c.output.page_number, c.output.half),
                );
                return;
            }
            self.canvas.0 = self.canvas.0.max(output.width_points);
            self.canvas.1 = self.canvas.1.max(output.height_points);
        }
        let Some(axes) = material_axes((output.width_points, output.height_points), self.ref_size)
        else {
            return;
        };
        self.record_review_page(output.page_number);
        if axes != ReviewAxes::Height {
            if output.width_points > self.max_mat_w {
                self.max_mat_w = output.width_points;
                self.w_setters.clear();
                self.w_setters.push(output);
            } else if output.width_points == self.max_mat_w {
                insert_earliest(&mut self.w_setters, output, |o| (o.page_number, o.half));
            }
        }
        if axes != ReviewAxes::Width {
            if output.height_points > self.max_mat_h {
                self.max_mat_h = output.height_points;
                self.h_setters.clear();
                self.h_setters.push(output);
            } else if output.height_points == self.max_mat_h {
                insert_earliest(&mut self.h_setters, output, |o| (o.page_number, o.half));
            }
        }
        insert_earliest(
            &mut self.first_entries,
            ReviewCandidate {
                output,
                axes,
                fitted: false,
            },
            |c| (c.output.page_number, c.output.half),
        );
    }
    fn finish(self) -> (Size, Vec<ReviewEntry>, usize) {
        let canvas = self.canvas;
        let entry_order = |a: &ReviewEntry, b: &ReviewEntry| {
            a.page_number
                .cmp(&b.page_number)
                .then_with(|| a.half.cmp(&b.half))
        };
        let mut setters_by_key = std::collections::BTreeMap::new();
        let iter_w = if self.max_mat_w >= canvas.0 {
            self.w_setters.as_slice()
        } else {
            &[]
        };
        let iter_h = if self.max_mat_h >= canvas.1 {
            self.h_setters.as_slice()
        } else {
            &[]
        };
        for &output in iter_w.iter().chain(iter_h.iter()) {
            let Some(axes) =
                material_axes((output.width_points, output.height_points), self.ref_size)
            else {
                continue;
            };
            let sets_w = axes != ReviewAxes::Height && output.width_points >= canvas.0;
            let sets_h = axes != ReviewAxes::Width && output.height_points >= canvas.1;
            let entry_axes = match (sets_w, sets_h) {
                (true, true) => ReviewAxes::Both,
                (true, false) => ReviewAxes::Width,
                (false, true) => ReviewAxes::Height,
                (false, false) => continue,
            };
            setters_by_key.insert(
                (output.page_number, output.half),
                ReviewEntry {
                    page_number: output.page_number,
                    half: output.half,
                    axes: entry_axes,
                    role: ReviewRole::SetsSize,
                    width_points: output.width_points,
                    height_points: output.height_points,
                },
            );
        }
        let setters: Vec<ReviewEntry> = setters_by_key.into_values().collect();
        let mut others: Vec<ReviewEntry> = Vec::new();
        for candidate in self.first_entries {
            if candidate.fitted {
                others.push(ReviewEntry {
                    page_number: candidate.output.page_number,
                    half: candidate.output.half,
                    axes: candidate.axes,
                    role: ReviewRole::FittedToCanvas,
                    width_points: candidate.output.width_points,
                    height_points: candidate.output.height_points,
                });
            } else {
                let sets_w = candidate.axes != ReviewAxes::Height
                    && candidate.output.width_points >= canvas.0;
                let sets_h = candidate.axes != ReviewAxes::Width
                    && candidate.output.height_points >= canvas.1;
                if !sets_w && !sets_h {
                    others.push(ReviewEntry {
                        page_number: candidate.output.page_number,
                        half: candidate.output.half,
                        axes: candidate.axes,
                        role: ReviewRole::OversizedPeer,
                        width_points: candidate.output.width_points,
                        height_points: candidate.output.height_points,
                    });
                }
            }
        }
        others.sort_by(entry_order);
        let first_w = setters
            .iter()
            .position(|e| matches!(e.axes, ReviewAxes::Width | ReviewAxes::Both));
        let first_h = setters
            .iter()
            .position(|e| matches!(e.axes, ReviewAxes::Height | ReviewAxes::Both));
        let mut reserved_indices = Vec::new();
        if let Some(i) = first_w {
            reserved_indices.push(i);
        }
        if let Some(i) = first_h {
            if !reserved_indices.contains(&i) {
                reserved_indices.push(i);
            }
        }
        let mut named: Vec<ReviewEntry> = reserved_indices.iter().map(|&i| setters[i]).collect();
        for (i, &entry) in setters.iter().enumerate() {
            if !reserved_indices.contains(&i) {
                named.push(entry);
            }
        }
        named.extend(others);
        named.truncate(MATCHED_SIZE_REVIEW_MAX_ENTRIES);
        named.sort_by(entry_order);
        (canvas, named, self.total_count)
    }
}

fn extent_quantile<'a>(
    histograms: impl IntoIterator<Item = &'a std::collections::BTreeMap<i32, (usize, f64)>>,
    quantile: f64,
) -> f64 {
    let mut bins: std::collections::BTreeMap<i32, (usize, f64)> = std::collections::BTreeMap::new();
    let mut total = 0usize;
    for hist in histograms {
        for (&cell_idx, &(count, max)) in hist {
            bins.entry(cell_idx)
                .and_modify(|(c, m)| {
                    *c += count;
                    *m = m.max(max);
                })
                .or_insert((count, max));
            total += count;
        }
    }
    if total == 0 {
        return 0.;
    }
    let threshold = total as f64 * quantile;
    let mut seen = 0usize;
    for (_, (count, max)) in bins {
        seen += count;
        if seen as f64 >= threshold {
            return max;
        }
    }
    0.
}

fn material_axes((w, h): Size, (ref_w, ref_h): Size) -> Option<ReviewAxes> {
    let width = ref_w > 0. && w >= ref_w * MATCHED_SIZE_MATERIAL_RATIO;
    let height = ref_h > 0. && h >= ref_h * MATCHED_SIZE_MATERIAL_RATIO;
    match (width, height) {
        (true, true) => Some(ReviewAxes::Both),
        (true, false) => Some(ReviewAxes::Width),
        (false, true) => Some(ReviewAxes::Height),
        (false, false) => None,
    }
}

fn offcut_produced_halves(evidence: Option<&V>) -> Vec<CanvasHalf> {
    if let Some(ev) = evidence {
        if let Some(outputs) = ev["outputs"].as_object() {
            let mut reported = Vec::new();
            if outputs.contains_key("left") {
                reported.push(CanvasHalf::Left);
            }
            if outputs.contains_key("right") {
                reported.push(CanvasHalf::Right);
            }
            if !reported.is_empty() {
                return reported;
            }
        }
        if let Some(cutter) = ev["automaticSplit"]["xNormalized"].as_f64() {
            return vec![if cutter >= 0.5 {
                CanvasHalf::Left
            } else {
                CanvasHalf::Right
            }];
        }
    }
    vec![CanvasHalf::Full, CanvasHalf::Left, CanvasHalf::Right]
}

fn produced_shares_and_halves(
    p: &Page,
    record: &V,
    evidence: Option<&V>,
) -> (bool, Vec<CanvasHalf>) {
    use evb_scan_cleanup::LayoutMode;
    match p.options.layout {
        LayoutMode::KeepLeft => (true, vec![CanvasHalf::Left]),
        LayoutMode::KeepRight => (true, vec![CanvasHalf::Right]),
        LayoutMode::TwoPage => (true, vec![CanvasHalf::Left, CanvasHalf::Right]),
        LayoutMode::Single => (false, vec![CanvasHalf::Full]),
        LayoutMode::PageWithOffcut => (false, offcut_produced_halves(evidence)),
        LayoutMode::Auto => {
            if p.options.manual_split_x.is_some() || record["classification"] == "two-page-spread" {
                (true, vec![CanvasHalf::Left, CanvasHalf::Right])
            } else if record["classification"] == "page-with-offcut" {
                (false, offcut_produced_halves(evidence))
            } else {
                (false, vec![CanvasHalf::Full])
            }
        }
    }
}

fn content_box_for_half(p: &Page, half: CanvasHalf, evidence: Option<&V>) -> Option<(f64, f64)> {
    let rotation = p.options.rotation;
    let rotation_deg = i64::from(rotation.degrees());
    let manual = match half {
        CanvasHalf::Full => p.options.manual_content_boxes.full,
        CanvasHalf::Left => p.options.manual_content_boxes.left,
        CanvasHalf::Right => p.options.manual_content_boxes.right,
    }
    .filter(|b| b.rotation == rotation);
    if let Some(b) = manual {
        return (b.width.is_finite() && b.height.is_finite() && b.width > 0. && b.height > 0.)
            .then_some((b.width, b.height));
    }
    if let Some(ev) = evidence {
        let box_val = &ev["outputs"][half.key()]["contentBox"];
        if box_val.is_object() && box_val["rotationDegrees"].as_i64() == Some(rotation_deg) {
            let bw = box_val["widthNormalized"].as_f64().unwrap_or(0.);
            let bh = box_val["heightNormalized"].as_f64().unwrap_or(0.);
            if bw.is_finite() && bh.is_finite() && bw > 0. && bh > 0. {
                return Some((bw, bh));
            }
        }
    }
    let automatic = match half {
        CanvasHalf::Full => p.options.automatic_content_boxes.full,
        CanvasHalf::Left => p.options.automatic_content_boxes.left,
        CanvasHalf::Right => p.options.automatic_content_boxes.right,
    }
    .filter(|b| b.rotation == rotation);
    automatic.and_then(|b| {
        (b.width.is_finite() && b.height.is_finite() && b.width > 0. && b.height > 0.)
            .then_some((b.width, b.height))
    })
}

fn classify_page(p: &Page, record: &V) -> Option<ClassifiedPage> {
    if !p.options.match_page_size || p.options.excluded {
        return None;
    }
    let g = p.geometry;
    let unit = g.user_unit.unwrap_or(1.);
    let (mut x, mut y) = (g.width_points * unit, g.height_points * unit);
    let rotation = i64::from(p.options.rotation.degrees());
    if (g.rotation + rotation) % 180 != 0 {
        std::mem::swap(&mut x, &mut y);
    }
    let evidence = &record["pagePlanEvidence"];
    let evidence_compatible = evidence.is_object()
        && evidence["pageNumber"].as_u64() == Some((p.index + 1) as u64)
        && evidence["rotationDegrees"].as_i64() == Some(rotation);
    let compatible_evidence = evidence_compatible.then_some(evidence);
    let (split_paper, halves) = produced_shares_and_halves(p, record, compatible_evidence);
    let sheet_width = x;
    if split_paper {
        x /= 2.;
    }
    if !(x.is_finite() && y.is_finite() && x > 0. && y > 0.) {
        return None;
    }
    let key = cell((x, y));
    let produced_count = halves.len().max(1);
    let mut crop_vote_weight = 0;
    let mut outputs = Vec::new();
    if p.options.crop_content {
        let margins = p.options.margins_mm.unwrap_or_default();
        let dx = (margins.left_mm + margins.right_mm) * 72. / 25.4;
        let dy = (margins.top_mm + margins.bottom_mm) * 72. / 25.4;
        let scale = placement_scale(sheet_width.max(y), g.source_dpi);
        let measured = p.options.skip_blank_pages
            && evidence_compatible
            && !p.options.experimental.auto_dewarp;
        let mut skipped_blank = 0usize;
        outputs.reserve(halves.len());
        for half in halves {
            if let Some((bw, bh)) = content_box_for_half(p, half, compatible_evidence) {
                let cw = sheet_width * bw + dx * scale;
                let ch = y * bh + dy * scale;
                if cw.is_finite() && ch.is_finite() && cw > 0. && ch > 0. {
                    outputs.push(CroppedOutput {
                        page_number: (p.index + 1) as u32,
                        half,
                        width_points: cw,
                        height_points: ch,
                    });
                }
            } else if measured {
                skipped_blank += 1;
            }
        }
        crop_vote_weight = produced_count.saturating_sub(skipped_blank);
    }
    Some(ClassifiedPage {
        key,
        size: (x, y),
        produced_count,
        crop_vote_weight,
        outputs,
    })
}

pub struct CanvasAccumulator {
    w: f64,
    h: f64,
    votes: Vec<(Cell, Size, usize)>,
    cropped_votes: Vec<(Cell, Size, usize)>,
    cropped_cohorts: std::collections::BTreeMap<Option<Cell>, CroppedCohort>,
    dpi: f64,
}
impl CanvasAccumulator {
    pub fn new() -> Self {
        Self {
            w: 0.,
            h: 0.,
            votes: Vec::new(),
            cropped_votes: Vec::new(),
            cropped_cohorts: std::collections::BTreeMap::new(),
            dpi: 1.,
        }
    }
    pub fn add(&mut self, p: &Page, record: &V) {
        let Some(page) = classify_page(p, record) else {
            return;
        };
        self.votes.push((page.key, page.size, page.produced_count));
        if page.crop_vote_weight > 0 {
            self.cropped_votes
                .push((page.key, page.size, page.crop_vote_weight));
        }
        for output in page.outputs {
            let cohort_key = if self.cropped_cohorts.contains_key(&Some(page.key))
                || self.cropped_cohorts.len() < MAX_COHORTS
            {
                Some(page.key)
            } else {
                None
            };
            self.cropped_cohorts
                .entry(cohort_key)
                .or_default()
                .push(output.width_points, output.height_points);
        }
        if is_larger_rect(page.size, (self.w, self.h)) {
            (self.w, self.h) = page.size;
        }
        self.dpi = self.dpi.max(p.options.dpi);
    }
    /// Finalizes the matched canvas using exact pass-1 cohort aggregates and a
    /// pass-2 streaming scan over all cropped outputs (ordered by page number)
    /// so canvas dimensions and `totalCount` never depend on a sample cap.
    /// Only the returned named review list is capped at
    /// `MATCHED_SIZE_REVIEW_MAX_ENTRIES`.
    pub fn finish_with_review(
        mut self,
        settled: bool,
        replay_pages: impl FnOnce(&mut dyn FnMut(&Page, &V)) -> Result<()>,
    ) -> Result<(Option<DocumentCanvas>, Option<V>)> {
        if self.votes.is_empty() {
            return Ok((None, None));
        }
        let mut applied_policy = "paper-matched";
        let mut reference: Option<Size> = None;
        let mut named: Vec<ReviewEntry> = Vec::new();
        let mut total_count = 0usize;
        if !self.cropped_cohorts.is_empty() {
            applied_policy = "cropped-matched";
            let dominant = dominant_paper(&self.cropped_votes);
            let dom_key = dominant.map(|(k, _)| k);
            let is_dominant =
                |k: &Option<Cell>| dom_key.is_some_and(|dk| k.is_some_and(|ck| near(ck, dk)));
            let has_dominant = self.cropped_cohorts.keys().any(is_dominant);
            let sizing: Vec<&CroppedCohort> = self
                .cropped_cohorts
                .iter()
                .filter(|(k, _)| !has_dominant || is_dominant(k))
                .map(|(_, c)| c)
                .collect();
            let ref_size = (
                extent_quantile(
                    sizing.iter().map(|c| &c.widths),
                    MATCHED_SIZE_REFERENCE_QUANTILE,
                ),
                extent_quantile(
                    sizing.iter().map(|c| &c.heights),
                    MATCHED_SIZE_REFERENCE_QUANTILE,
                ),
            );
            reference = Some(ref_size);
            let dominant_target = (
                sizing.iter().map(|c| c.width_points).fold(0_f64, f64::max),
                sizing.iter().map(|c| c.height_points).fold(0_f64, f64::max),
            );
            let cohorts = &self.cropped_cohorts;
            let mut tracker = ReviewTracker::new(has_dominant, dom_key, dominant_target, ref_size);
            replay_pages(&mut |p, record| {
                let Some(page) = classify_page(p, record) else {
                    return;
                };
                if page.outputs.is_empty() {
                    return;
                }
                let cohort_key = if cohorts.contains_key(&Some(page.key)) {
                    Some(page.key)
                } else {
                    None
                };
                for output in page.outputs {
                    tracker.push(cohort_key, output);
                }
            })?;
            let (canvas_size, entries, count) = tracker.finish();
            (self.w, self.h) = canvas_size;
            named = entries;
            total_count = count;
        } else if let Some((_, size)) = dominant_paper(&self.votes) {
            (self.w, self.h) = size;
        }
        if self.w <= 0. || self.h <= 0. {
            return Ok((None, None));
        }
        let dpi = bounded((self.w, self.h), self.dpi, 80_000_000);
        let (width, height) = dimensions((self.w, self.h), dpi);
        let canvas = DocumentCanvas {
            width_points: self.w,
            height_points: self.h,
            width_px: width as usize,
            height_px: height as usize,
        };
        let mut review = json!({
            "appliedPolicy": applied_policy,
            "settled": settled,
            "targetWidthPoints": canvas.width_points,
            "targetHeightPoints": canvas.height_points,
            "entries": named.into_iter().map(|e| json!({
                "pageNumber": e.page_number,
                "half": e.half.review_label(),
                "axes": e.axes.as_str(),
                "role": e.role.as_str(),
                "widthPoints": e.width_points,
                "heightPoints": e.height_points,
            })).collect::<Vec<_>>(),
            "totalCount": total_count,
        });
        if let Some((rw, rh)) = reference {
            if rw > 0. && rh > 0. {
                review["referenceWidthPoints"] = json!(rw);
                review["referenceHeightPoints"] = json!(rh);
            }
        }
        Ok((Some(canvas), Some(review)))
    }
}

pub fn affine(map: impl Fn(f64, f64) -> (f64, f64)) -> [f64; 6] {
    let (x, y) = map(0., 0.);
    let (a, b) = map(1., 0.);
    let (c, d) = map(0., 1.);
    [a - x, b - y, c - x, d - y, x, y]
}
pub fn point(v: &V, w: f64, h: f64, x: f64, y: f64) -> (f64, f64) {
    let x = (x - num(&v["xPoints"])) / num(&v["widthPoints"]);
    let y = (y - num(&v["yPoints"])) / num(&v["heightPoints"]);
    match v["rotation"].as_i64().unwrap_or(0).rem_euclid(360) {
        90 => (y * w, x * h),
        180 => ((1. - x) * w, y * h),
        270 => ((1. - y) * w, (1. - x) * h),
        _ => (x * w, (1. - y) * h),
    }
}
pub fn raster(
    source: &mut ScanSource<'_>,
    s: &Sheet,
    number: u32,
    dpi: u32,
    media: bool,
    max_pixels: u64,
) -> Result<Vec<u8>> {
    let uncrop = media && s.media.is_some();
    let v = s.view(media);
    let size = physical(v);
    let (w, h) = dimensions(size, dpi);
    if w == 0 || h == 0 || w > EDGE || h > EDGE || w * h > max_pixels {
        return Err("Scan raster exceeds admission limits".into());
    }
    // Analysis of a reduced tonal page uses the desktop renderer's sampling
    // kernel. Native sample extraction remains valuable on the source grid
    // and for aligned bilevel layers.
    if s.binary || dpi as f64 >= s.dpi {
        if let Some(bytes) = source.raster(number, dpi as f64, media, max_pixels)? {
            return Ok(bytes);
        }
    }
    let scale = dpi as f64 / 72.;
    let width = (size.0 * scale).round().max(1.) as u64;
    let height = (size.1 * scale).round().max(1.) as u64;
    region(
        source,
        number,
        v,
        (width, height),
        (0, 0, width, height),
        uncrop,
    )
}

/// Render only the requested source rectangle, preserving the page transform.
pub fn region(
    source: &ScanSource<'_>,
    number: u32,
    v: &V,
    (full_width, full_height): (u64, u64),
    (left, top_px, w, h): (u64, u64, u64, u64),
    media: bool,
) -> Result<Vec<u8>> {
    if w == 0 || h == 0 || w > EDGE || h > EDGE || w * h > limit("bw") {
        return Err("Invalid scan tile size".into());
    }
    let mut slice = SinglePageSlice::open(source.slice_view(number, media, MAX_PDF_BYTES)?)
        .map_err(|e| e.to_string())?;
    let mut data = format!("P6\n{w} {h}\n255\n").into_bytes();
    data.try_reserve_exact((w * h * 3) as usize)?;
    let mut matrix = affine(|x, y| point(v, full_width as f64, full_height as f64, x, y));
    matrix[4] -= left as f64;
    matrix[5] -= top_px as f64;
    let rows = (MAX_TILE_PIXELS / w as u32).min(1024);
    let mut top = 0;
    while top < h as u32 {
        let count = rows.min(h as u32 - top);
        let rgba = slice
            .render_tile(w as u32, count, TileBackground::OpaqueWhite, matrix)
            .map_err(|e| e.to_string())?;
        for px in rgba.chunks_exact(4) {
            data.extend_from_slice(&px[..3]);
        }
        top += count;
        matrix[5] -= count as f64;
    }
    Ok(data)
}
