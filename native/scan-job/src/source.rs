use crate::{policy::*, Result};
use evb_native_support::{NativeError, NativeErrorEnvelope};
use evb_pdf_page_ops::ScanSource;
use evb_pdf_tile::{ImageBudget, SinglePageSlice, TileBackground, MAX_PDF_BYTES};
use evb_scan_cleanup::{
    engine::{document_analysis::AlternateView, lossless_placement::PdfPageGeometry},
    job::Page,
    protocol::manifest_v3::DocumentCanvas,
};
use serde_json::{json, Value as V};

pub struct Sheet {
    pub view: V,
    pub media: Option<V>,
    /// Whether the page's content was read. The fields below, except `facing`,
    /// hold their defaults until it is.
    pub inspected: bool,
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
    let unit = page["userUnit"]
        .as_f64()
        .filter(|unit| unit.is_finite() && *unit > 0.)
        .unwrap_or(1.);
    let mut masks = std::collections::BTreeSet::new();
    let mut tones = Vec::new();
    let mut image = (0, 0, 0);
    let mut binary = (0, 0, 0);
    let mut bilevel = false;
    for row in page["rasterUses"].as_array().into_iter().flatten() {
        let field = |k: &str| row[k].as_u64().unwrap_or(0);
        let area = field("widthPx").saturating_mul(field("heightPx"));
        let dpi = field("xPpi").max(field("yPpi"));
        // The shared inventory's integer PPI is a legacy presentation value.
        // On UserUnit pages use the exact existing placement before rounding.
        let precise = (unit != 1.)
            .then(|| {
                let placement = row["placement"].as_array().filter(|p| p.len() == 6)?;
                let x = placement[0].as_f64()?.hypot(placement[1].as_f64()?);
                let y = placement[2].as_f64()?.hypot(placement[3].as_f64()?);
                (x.is_finite() && y.is_finite() && x > 0. && y > 0.).then(|| {
                    (72. * field("widthPx") as f64 / x).max(72. * field("heightPx") as f64 / y)
                })
            })
            .flatten();
        let physical = (precise.unwrap_or(dpi as f64) / unit).round().max(1.) as u64;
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
                binary = binary.max((area, dpi, physical));
            }
        }
        if kind == "image" && valid {
            image = image.max((area, dpi, physical));
            if field("bitsPerComponent") > 1 && id > 0 {
                tones.push((id, area, dpi, physical));
            }
        }
    }
    if image.0 == 0 {
        return (None, false, None);
    }
    let dpi = if binary.0 * 100 >= image.0 * 95 {
        (binary.1, binary.2).max((image.1, image.2)).1
    } else {
        image.2
    };
    let background = tones
        .into_iter()
        .filter(|(id, _, _, _)| bilevel && !masks.contains(id))
        .map(|(_, area, dpi, physical)| (area, dpi, physical))
        .max()
        .map(|(_, _, physical)| physical as f64);
    (Some(dpi as f64), bilevel, background)
}

#[test]
fn physical_raster_resolution_is_rounded_only_after_user_unit() {
    let page = json!({
        "userUnit": 2,
        "rasterUses": [{
            "kind": "image", "objectNumber": 1, "widthPx": 401, "heightPx": 401,
            "bitsPerComponent": 8, "xPpi": 201, "yPpi": 201,
            "placement": [143.9, 0, 0, 143.9, 0, 0],
        }],
    });
    assert_eq!(raster_facts(&page), (Some(100.), false, None));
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
/// Whether painted images on `page` cover the page without visible vector text
/// outside them, so a below-300-dpi raster may determine the page's resolution.
fn images_carry_page(page: &V) -> bool {
    if page["hasVisibleTextOutsideImages"] == true {
        return false;
    }
    if dominant(page).is_some() {
        return true;
    }
    let (vx1, vy1) = (num(&page["xPoints"]), num(&page["yPoints"]));
    let (vw, vh) = (num(&page["widthPoints"]), num(&page["heightPoints"]));
    let page_area = vw * vh;
    if !(page_area.is_finite() && page_area > 0.) {
        return false;
    }
    let (vx2, vy2) = (vx1 + vw, vy1 + vh);
    let mut rects: Vec<[f64; 4]> = Vec::new();
    for row in page["rasterUses"].as_array().into_iter().flatten() {
        if row["kind"].as_str() != Some("image") || row["inSoftMaskGroup"] == true {
            continue;
        }
        let Some(p) = row["placement"].as_array().filter(|a| a.len() == 6) else {
            continue;
        };
        let (a, b, c, d, e, f) = (
            num(&p[0]),
            num(&p[1]),
            num(&p[2]),
            num(&p[3]),
            num(&p[4]),
            num(&p[5]),
        );
        let corners = [
            (e, f),
            (a + e, b + f),
            (c + e, d + f),
            (a + c + e, b + d + f),
        ];
        if !corners.iter().all(|(x, y)| x.is_finite() && y.is_finite()) {
            continue;
        }
        let x1 = corners
            .iter()
            .map(|p| p.0)
            .fold(f64::INFINITY, f64::min)
            .max(vx1);
        let x2 = corners
            .iter()
            .map(|p| p.0)
            .fold(f64::NEG_INFINITY, f64::max)
            .min(vx2);
        let y1 = corners
            .iter()
            .map(|p| p.1)
            .fold(f64::INFINITY, f64::min)
            .max(vy1);
        let y2 = corners
            .iter()
            .map(|p| p.1)
            .fold(f64::NEG_INFINITY, f64::max)
            .min(vy2);
        if x2 > x1 && y2 > y1 {
            rects.push([x1, y1, x2, y2]);
        }
    }
    if rects.is_empty() {
        return false;
    }
    let mut xs: Vec<f64> = Vec::with_capacity(rects.len() * 2);
    for r in &rects {
        xs.push(r[0]);
        xs.push(r[2]);
    }
    xs.sort_by(f64::total_cmp);
    xs.dedup();
    let mut covered = 0.0;
    let mut intervals: Vec<(f64, f64)> = Vec::new();
    for pair in xs.windows(2) {
        let dx = pair[1] - pair[0];
        if dx <= 0.0 {
            continue;
        }
        intervals.clear();
        for r in &rects {
            if r[0] <= pair[0] && r[2] >= pair[1] {
                intervals.push((r[1], r[3]));
            }
        }
        if intervals.is_empty() {
            continue;
        }
        intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut cur = intervals[0];
        let mut span = 0.0;
        for &(y1, y2) in &intervals[1..] {
            if y1 <= cur.1 {
                cur.1 = cur.1.max(y2);
            } else {
                span += cur.1 - cur.0;
                cur = (y1, y2);
            }
        }
        span += cur.1 - cur.0;
        covered += dx * span;
    }
    covered >= page_area * 0.90
}

/// Every page with what it paints. This parses each page's content, so its cost
/// grows with the document.
pub fn inspect(source: &mut ScanSource<'_>) -> Result<Vec<Sheet>> {
    let count = source.page_count();
    let mut sheets = Vec::with_capacity(count as usize);
    for first in (1..=count).step_by(128) {
        sheets.extend(inspect_range(source, first, count.min(first + 127))?);
    }
    mark_facing(&mut sheets);
    Ok(sheets)
}
/// Every page's boxes, and what page `number` paints. One page's preview needs
/// the content of no other page.
pub fn inspect_one(source: &mut ScanSource<'_>, number: u32) -> Result<Vec<Sheet>> {
    let mut sheets = source
        .outline()?
        .iter()
        .map(|page| Sheet::new(page, false))
        .collect::<Result<Vec<_>>>()?;
    mark_facing(&mut sheets);
    sheets[number as usize - 1].inspect(source, number)?;
    Ok(sheets)
}
fn inspect_range(source: &mut ScanSource<'_>, first: u32, last: u32) -> Result<Vec<Sheet>> {
    let data: V = serde_json::from_slice(&source.inspect(first, last)?)?;
    data["pages"]
        .as_array()
        .ok_or("No page inventory")?
        .iter()
        .map(|page| Sheet::new(page, true))
        .collect()
}
fn mark_facing(sheets: &mut [Sheet]) {
    let mut sizes = std::collections::BTreeSet::new();
    for sheet in &*sheets {
        let (x, y) = physical(&sheet.view);
        if sizes.len() < 4096 && x > 0. && y > 0. {
            sizes.insert((x.round() as i64, y.round() as i64));
        }
    }
    for s in sheets {
        let (x, y) = physical(&s.view);
        s.facing = x > y
            && (-1..=1).any(|dx| {
                (-1..=1).any(|dy| {
                    sizes.contains(&((x / 2.).round() as i64 + dx, y.round() as i64 + dy))
                })
            });
    }
}
impl Sheet {
    fn new(p: &V, inspected: bool) -> Result<Self> {
        let mut view = p.clone();
        let map = view.as_object_mut().ok_or("Invalid page")?;
        for k in [
            "rasterUses",
            "hasAnnotations",
            "hasVisibleTextOutsideImages",
            "rasterInventoryComplete",
            "rasterInventoryIncompleteReason",
            "popplerRotation",
        ] {
            map.remove(k);
        }
        let (detected, binary, background) = raster_facts(p);
        let raw_dpi = detected.or_else(|| dominant(p)).unwrap_or_default();
        let carries_page = raw_dpi > 0. && (raw_dpi >= 300. || images_carry_page(p));
        let (detected, dpi) = if carries_page {
            (true, raw_dpi)
        } else {
            (false, 300.)
        };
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
        Ok(Self {
            view,
            media,
            inspected,
            annotated: p["hasAnnotations"] == true,
            complete: p["rasterInventoryComplete"] == true,
            binary,
            facing: false,
            background,
            detected,
            dpi,
        })
    }
    fn inspect(&mut self, source: &mut ScanSource<'_>, number: u32) -> Result<()> {
        let facing = self.facing;
        *self = inspect_range(source, number, number)?
            .pop()
            .ok_or("No page inventory")?;
        self.facing = facing;
        Ok(())
    }
    /// The page as the matched page size counts it. Only a cropped output on an
    /// oversized sheet depends on the resolution. Detection recorded it, and
    /// without a record the page's content is read.
    pub fn counted_page(
        &mut self,
        source: &mut ScanSource<'_>,
        index: usize,
        settings: &V,
        record: &V,
        canvas: &CanvasAccumulator,
    ) -> Result<Page> {
        if !self.inspected {
            if let Some(dpi) = record["sourcePageMetadata"]["sourceDpi"].as_f64() {
                self.dpi = dpi;
            } else if canvas.needs_resolution(&self.page(index, settings, record, false)?, record) {
                self.inspect(source, index as u32 + 1)?;
            }
        }
        self.page(index, settings, record, false)
    }
    pub fn view(&self, media: bool) -> &V {
        if media {
            self.media.as_ref().unwrap_or(&self.view)
        } else {
            &self.view
        }
    }
    pub fn page(&self, index: usize, settings: &V, record: &V, detect: bool) -> Result<Page> {
        let mut p = override_for(settings, index + 1);
        if detect {
            // Measure every sheet automatically during detection so clearing a
            // manual crop or re-including an excluded page never replays manual
            // or excluded evidence; both overrides apply afterwards in
            // calibration, preview, and conversion.
            p["excluded"] = json!(false);
            p["manualContentBoxes"] = json!({});
        }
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
#[derive(Default)]
struct PaperTally {
    total: usize,
    cohorts: std::collections::BTreeMap<Cell, (usize, Size)>,
}
impl PaperTally {
    fn add(&mut self, key: Cell, size: Size, weight: usize) {
        self.total += weight;
        if let Some((n, largest)) = self.cohorts.get_mut(&key) {
            *n += weight;
            if is_larger_rect(size, *largest) {
                *largest = size;
            }
            return;
        }
        self.cohorts.insert(key, (weight, size));
        if self.cohorts.len() > MAX_COHORTS {
            let mut counts: Vec<usize> = self.cohorts.values().map(|(c, _)| *c).collect();
            counts.sort_unstable_by(|a, b| b.cmp(a));
            let cut = counts[MAX_COHORTS];
            self.cohorts.retain(|_, (c, _)| {
                *c = c.saturating_sub(cut);
                *c > 0
            });
        }
    }
    fn dominant(&self) -> Option<(Cell, Size)> {
        if self.total == 0 {
            return None;
        }
        let mut best: Option<(usize, Cell, Size)> = None;
        for &key in self.cohorts.keys() {
            let mut n = 0usize;
            let mut size = (0., 0.);
            for (&other, &(count, rect)) in &self.cohorts {
                if near(key, other) {
                    n += count;
                    if is_larger_rect(rect, size) {
                        size = rect;
                    }
                }
            }
            if n * 4 >= self.total * 3
                && best.is_none_or(|(count, _, best_size)| {
                    n > count || (n == count && is_larger_rect(size, best_size))
                })
            {
                best = Some((n, key, size));
            }
        }
        best.map(|(_, k, s)| (k, s))
    }
}
fn oversized(long: f64) -> bool {
    long * 25.4 / 72. > 500.
}
fn placement_scale(long: f64, dpi: f64) -> f64 {
    if (dpi - 72.).abs() > 0.5 || !oversized(long) {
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
    content: Size,
    kept_content: Size,
    manual: bool,
    explicit_margins: bool,
    margins: evb_scan_cleanup::MarginsMm,
    dpi: f64,
    source_dpi: f64,
    // A tied maximum keeps its first label but loses its scale on disagreement.
    margin_scale: Option<f64>,
    page_number: u32,
    half: CanvasHalf,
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

struct PaperOutput {
    page: u32,
    half: CanvasHalf,
    // Matching votes use the nominal paper. Placement keeps the region
    // between the edge of the sheet and the certified fold.
    paper: Size,
    grid: (usize, usize),
    kept_width: f64,
    dpi: f64,
}

impl PaperOutput {
    fn fit(&self, canvas: DocumentCanvas, lossless: bool) -> (f64, f64) {
        use evb_scan_cleanup::engine::{lossless_placement, output_geometry, render};
        let (w, h) = self.grid;
        let nominal = if self.half == CanvasHalf::Full {
            w as f64
        } else {
            w as f64 / 2.
        };
        if lossless {
            let frame = (canvas.width_points, canvas.height_points);
            let paper = render::paper_fit(frame, self.paper);
            let kept = (self.paper.0 * self.kept_width / nominal, self.paper.1);
            (paper, lossless_placement::retained_fit(frame, kept, paper))
        } else {
            output_geometry::paper_region_fit(
                canvas,
                self.dpi,
                (nominal, h as f64),
                (self.kept_width.round() as usize, h),
            )
        }
    }
}

struct ClassifiedPage {
    key: Cell,
    size: Size,
    produced_count: usize,
    crop_vote_weight: usize,
    outputs: Vec<CroppedOutput>,
    papers: Vec<PaperOutput>,
}

// Only remove isolated automatic boxes on the dominant stock. Count a
// sheet outside either limit once. A mixed book keeps the release maximum.
fn isolated_limit(main: &[CroppedOutput]) -> Option<Size> {
    let n = main.len();
    if n < 10 {
        return None;
    }
    let limit = |axis: fn(Size) -> f64| {
        let mut sizes: Vec<_> = main.iter().map(|o| axis(o.content)).collect();
        let q = *sizes
            .select_nth_unstable_by(3 * (n - 1) / 4, f64::total_cmp)
            .1;
        q + (0.06 * q).max(5. * 72. / 25.4)
    };
    let bounds = (limit(|s| s.0), limit(|s| s.1));
    let outside = main.iter().filter(|o| o.outside(bounds)).count();
    (outside <= (n / 20).max(1)).then_some(bounds)
}

impl CroppedOutput {
    fn outside(&self, bounds: Size) -> bool {
        self.content.0 > bounds.0 || self.content.1 > bounds.1
    }

    fn fit(&self, canvas: DocumentCanvas, scale: Option<f64>, lossless: bool) -> f64 {
        use evb_scan_cleanup::engine::{lossless_placement, output_geometry};
        let options = evb_scan_cleanup::CleanupOptions {
            dpi: self.dpi,
            source_dpi: Some(self.source_dpi),
            crop_content: true,
            match_page_size: true,
            margins_mm: Some(self.margins),
            cropped_margin_scale: scale,
            ..Default::default()
        };
        let (w, h) = self.kept_content;
        if lossless {
            lossless_placement::cropped_fit(canvas, &options, w, h)
        } else {
            output_geometry::cropped_fit(canvas, &options, w, h)
        }
    }
}

#[derive(Default)]
struct ReviewTracker {
    dominant: Option<Cell>,
    dominant_target: Size,
    ref_size: Size,
    limit: Option<Size>,
    canvas: Size,
    width_driver: Option<CroppedOutput>,
    height_driver: Option<CroppedOutput>,
    outputs: Vec<CroppedOutput>,
}

impl ReviewTracker {
    fn push(&mut self, cohort: Option<Cell>, output: CroppedOutput) {
        let size = (output.width_points, output.height_points);
        let minority = self
            .dominant
            .is_some_and(|key| !cohort.is_some_and(|k| near(k, key)));
        self.outputs.push(output);
        if !output.manual && !output.explicit_margins {
            let omit = if minority {
                material_axes(size, self.dominant_target).is_some()
            } else {
                self.limit.is_some_and(|limit| output.outside(limit))
            };
            if omit {
                return;
            }
        }
        let consider =
            |driver: &mut Option<CroppedOutput>, extent: fn(CroppedOutput) -> f64| match driver {
                Some(best) if extent(*best) >= extent(output) => {
                    if extent(*best) == extent(output) && best.margin_scale != output.margin_scale {
                        best.margin_scale = None;
                    }
                }
                _ => *driver = Some(output),
            };
        consider(&mut self.width_driver, |crop| crop.width_points);
        consider(&mut self.height_driver, |crop| crop.height_points);

        self.canvas.0 = self.canvas.0.max(size.0);
        self.canvas.1 = self.canvas.1.max(size.1);
    }

    fn entries(
        &self,
        canvas: DocumentCanvas,
        scale: Option<f64>,
        lossless: bool,
        spread_fits: &mut std::collections::BTreeMap<u32, f64>,
    ) -> Vec<V> {
        let mut entries = Vec::new();
        for sheet in self.outputs.chunk_by(|a, b| a.page_number == b.page_number) {
            let fit = sheet
                .iter()
                .map(|o| o.fit(canvas, scale, lossless))
                .fold(1., f64::min);
            // A retained, unmeasured sibling can constrain both halves.
            let fit = if let Some(shared) = spread_fits.get_mut(&sheet[0].page_number) {
                *shared = shared.min(fit);
                *shared
            } else {
                fit
            };
            for o in sheet {
                let size = (o.width_points, o.height_points);
                let (role, axes) = if fit < 1. - 1e-9 {
                    let axes = axes_for(size.0 > self.canvas.0, size.1 > self.canvas.1)
                        .unwrap_or(ReviewAxes::Both);
                    (ReviewRole::FittedToCanvas, axes)
                } else {
                    let Some(axes) = material_axes(size, self.ref_size).or_else(|| {
                        self.limit.and_then(|limit| {
                            axes_for(o.content.0 > limit.0, o.content.1 > limit.1)
                        })
                    }) else {
                        continue;
                    };
                    match axes_for(
                        axes != ReviewAxes::Height && size.0 == self.canvas.0,
                        axes != ReviewAxes::Width && size.1 == self.canvas.1,
                    ) {
                        Some(set) => (ReviewRole::SetsSize, set),
                        None => (ReviewRole::OversizedPeer, axes),
                    }
                };
                let mut entry = json!({
                    "pageNumber": o.page_number, "half": o.half.review_label(),
                    "axes": axes.as_str(), "role": role.as_str(),
                    "widthPoints": size.0, "heightPoints": size.1,
                });
                if role == ReviewRole::FittedToCanvas {
                    entry["scalePercent"] = json!(
                        evb_scan_cleanup::engine::render::fitted_percent_tenths(fit) as f64 / 10.
                    );
                }
                entries.push(entry);
            }
        }
        entries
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
    axes_for(width, height)
}

fn axes_for(width: bool, height: bool) -> Option<ReviewAxes> {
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

fn content_box_for_half(
    p: &Page,
    half: CanvasHalf,
    evidence: Option<&V>,
) -> Option<(evb_scan_cleanup::NormalizedRect, bool)> {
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
            .then_some((b, true));
    }
    if let Some(ev) = evidence {
        let box_val = &ev["outputs"][half.key()]["contentBox"];
        if box_val.is_object() && box_val["rotationDegrees"].as_i64() == Some(rotation_deg) {
            let bw = box_val["widthNormalized"].as_f64().unwrap_or(0.);
            let bh = box_val["heightNormalized"].as_f64().unwrap_or(0.);
            if bw.is_finite() && bh.is_finite() && bw > 0. && bh > 0. {
                return Some((
                    evb_scan_cleanup::NormalizedRect {
                        x: num(&box_val["xNormalized"]),
                        y: num(&box_val["yNormalized"]),
                        width: bw,
                        height: bh,
                        rotation,
                    },
                    false,
                ));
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
            .then_some((b, false))
    })
}

fn classify_page(p: &Page, record: &V, detection_open: bool) -> Option<ClassifiedPage> {
    if !p.options.match_page_size || p.options.excluded {
        return None;
    }
    // While detection is open, an automatic sheet it has not reached yet has
    // no known layout. Counting it as one whole page would size the canvas to
    // the scanned sheet, a landscape page for a book scanned in spreads.
    if detection_open
        && matches!(p.options.layout, evb_scan_cleanup::LayoutMode::Auto)
        && p.options.manual_split_x.is_none()
        && record["classification"].is_null()
    {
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
    let mut paper_halves = Vec::new();
    let grid = dimensions((sheet_width, y), p.options.dpi as u32);
    let (width, height) = grid;
    let (left, right) =
        evb_scan_cleanup::engine::render_plan::planned_leaf_widths(&p.options, width as usize);
    let region_width = |half| match half {
        CanvasHalf::Full => width as f64,
        CanvasHalf::Left => left,
        CanvasHalf::Right => right,
    };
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
            if let Some((b, manual)) = content_box_for_half(p, half, compatible_evidence) {
                let (bw, bh) = (b.width, b.height);
                let (fw, fh) =
                    evb_scan_cleanup::content::matched_crop_fraction(b, grid, region_width(half));
                let cw = sheet_width * bw + dx * scale;
                let ch = y * bh + dy * scale;
                if cw.is_finite() && ch.is_finite() && cw > 0. && ch > 0. {
                    outputs.push(CroppedOutput {
                        content: (sheet_width * bw, y * bh),
                        kept_content: (sheet_width * fw, y * fh),
                        manual,
                        explicit_margins: false,
                        margins,
                        dpi: p.options.dpi,
                        source_dpi: g.source_dpi,
                        margin_scale: Some(scale),
                        page_number: (p.index + 1) as u32,
                        half,
                        width_points: cw,
                        height_points: ch,
                    });
                }
            } else if measured {
                skipped_blank += 1;
            } else if evidence_compatible || !detection_open {
                paper_halves.push(half);
            }
        }
        crop_vote_weight = produced_count.saturating_sub(skipped_blank);
    } else {
        paper_halves = halves;
    }
    let papers = paper_halves
        .into_iter()
        .map(|half| PaperOutput {
            page: (p.index + 1) as u32,
            half,
            paper: (
                if half == CanvasHalf::Full {
                    sheet_width
                } else {
                    sheet_width / 2.
                },
                y,
            ),
            grid: (width as usize, height as usize),
            kept_width: region_width(half),
            dpi: p.options.dpi,
        })
        .collect();
    Some(ClassifiedPage {
        key,
        size: (x, y),
        produced_count,
        crop_vote_weight,
        outputs,
        papers,
    })
}

pub struct CanvasAccumulator {
    w: f64,
    h: f64,
    votes: PaperTally,
    cropped_votes: PaperTally,
    cropped_cohorts: std::collections::BTreeMap<Option<Cell>, CroppedCohort>,
    crops: Vec<(Option<Cell>, CroppedOutput)>,
    papers: Vec<PaperOutput>,
    review: Option<ReviewTracker>,
    dpi: f64,
    detection_open: bool,
}
impl CanvasAccumulator {
    /// `detection_open` says detection is still classifying the document.
    /// The canvas is then measured from the sheets whose layout is known.
    pub fn new(detection_open: bool) -> Self {
        Self {
            w: 0.,
            h: 0.,
            votes: PaperTally::default(),
            cropped_votes: PaperTally::default(),
            cropped_cohorts: std::collections::BTreeMap::new(),
            crops: Vec::new(),
            papers: Vec::new(),
            review: None,
            dpi: 1.,
            detection_open,
        }
    }
    fn needs_resolution(&self, p: &Page, record: &V) -> bool {
        let g = p.geometry;
        oversized(g.width_points.max(g.height_points) * g.user_unit.unwrap_or(1.))
            && classify_page(p, record, self.detection_open)
                .is_some_and(|page| !page.outputs.is_empty())
    }
    pub fn add(&mut self, p: &Page, record: &V, settings: &V) {
        let Some(page) = classify_page(p, record, self.detection_open) else {
            return;
        };
        self.votes.add(page.key, page.size, page.produced_count);
        if page.crop_vote_weight > 0 {
            self.cropped_votes
                .add(page.key, page.size, page.crop_vote_weight);
        }
        self.papers.extend(page.papers);
        let explicit_margins = override_for(settings, p.index + 1)["marginsMm"].is_object();
        for mut output in page.outputs {
            output.explicit_margins = explicit_margins;
            let cohort_key = if self.cropped_cohorts.contains_key(&Some(page.key))
                || self.cropped_cohorts.len() < MAX_COHORTS
            {
                Some(page.key)
            } else {
                None
            };
            self.crops.push((cohort_key, output));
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
    pub fn begin_review(&mut self) {
        if self.cropped_cohorts.is_empty() {
            return;
        }
        let dom_key = self.cropped_votes.dominant().map(|(k, _)| k);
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
        let dominant_target = (
            sizing.iter().map(|c| c.width_points).fold(0_f64, f64::max),
            sizing.iter().map(|c| c.height_points).fold(0_f64, f64::max),
        );
        let main: Vec<_> = self
            .crops
            .iter()
            .filter(|(k, _)| is_dominant(k))
            .map(|(_, o)| *o)
            .collect();
        let mut tracker = ReviewTracker {
            dominant: dom_key.filter(|_| has_dominant),
            dominant_target,
            limit: isolated_limit(&main),
            ref_size,
            ..Default::default()
        };
        for (key, output) in self.crops.drain(..) {
            tracker.push(key, output);
        }
        self.review = Some(tracker);
    }
    /// A cropped canvas can be much smaller than the source paper. Preserve
    /// the margin units used to size it only if both maxima and all ties agree.
    pub fn cropped_margin_scale(&self) -> Option<f64> {
        let review = self.review.as_ref()?;
        let width = review.width_driver?.margin_scale?;
        (review.height_driver?.margin_scale == Some(width)).then_some(width)
    }

    pub fn finish_with_review(
        mut self,
        settled: bool,
        lossless: bool,
        emit_review: bool,
    ) -> (Option<DocumentCanvas>, Option<V>) {
        if self.votes.total == 0 {
            return (None, None);
        }
        let scale = self.cropped_margin_scale();
        let (applied_policy, reference, width_driver, height_driver) =
            if let Some(tracker) = &self.review {
                (self.w, self.h) = tracker.canvas;
                (
                    "cropped-matched",
                    Some(tracker.ref_size),
                    tracker.width_driver,
                    tracker.height_driver,
                )
            } else {
                if let Some((_, size)) = self.votes.dominant() {
                    (self.w, self.h) = size;
                }
                ("paper-matched", None, None, None)
            };
        if self.w <= 0. || self.h <= 0. {
            return (None, None);
        }
        let dpi = bounded((self.w, self.h), self.dpi, 80_000_000);
        let (width, height) = dimensions((self.w, self.h), dpi);
        let canvas = DocumentCanvas {
            width_points: self.w,
            height_points: self.h,
            width_px: width as usize,
            height_px: height as usize,
        };
        if !emit_review {
            return (Some(canvas), None);
        }
        let mut spread_fits = std::collections::BTreeMap::<u32, f64>::new();
        let papers: Vec<_> = self
            .papers
            .into_iter()
            .map(|output| {
                let (paper, overflow) = output.fit(canvas, lossless);
                if output.half != CanvasHalf::Full {
                    let shared = spread_fits.entry(output.page).or_insert(1.);
                    *shared = shared.min(overflow);
                }
                (output, paper, overflow)
            })
            .collect();
        let mut named = self
            .review
            .map(|tracker| tracker.entries(canvas, scale, lossless, &mut spread_fits))
            .unwrap_or_default();
        // An uncropped output uses the oriented paper, even when detection
        // abstained on just one sheet of an otherwise cropped book.
        for (output, paper, overflow) in papers {
            use evb_scan_cleanup::engine::render::matched_output_scale;
            let PaperOutput {
                page,
                half,
                paper: (w, h),
                ..
            } = output;
            let fit =
                matched_output_scale(paper, spread_fits.get(&page).copied().unwrap_or(overflow));
            if fit >= 1. - 1e-9 {
                continue;
            }
            let axes = axes_for(w > self.w, h > self.h).unwrap_or(ReviewAxes::Both);
            named.push(json!({
                "pageNumber":page, "half":half.review_label(), "axes":axes.as_str(),
                "role":"fitted-to-canvas", "paperFit":true,
                "widthPoints":w, "heightPoints":h,
                "scalePercent":evb_scan_cleanup::engine::render::fitted_percent_tenths(fit) as f64 / 10.
            }));
        }
        named.sort_by_key(|entry| entry["pageNumber"].as_u64());
        let total_count = named
            .chunk_by(|a, b| a["pageNumber"] == b["pageNumber"])
            .count();
        let mut review = json!({
            "appliedPolicy": applied_policy,
            "settled": settled,
            "targetWidthPoints": canvas.width_points,
            "targetHeightPoints": canvas.height_points,
            "entries": named,
            "totalCount": total_count,
        });
        let driver_json = |d: CroppedOutput| {
            json!({
                "pageNumber": d.page_number,
                "half": d.half.review_label(),
                "widthPoints": d.width_points,
                "heightPoints": d.height_points,
            })
        };
        if let Some(driver) = width_driver {
            review["widthDriver"] = driver_json(driver);
        }
        if let Some(driver) = height_driver {
            review["heightDriver"] = driver_json(driver);
        }
        if let Some((rw, rh)) = reference {
            if rw > 0. && rh > 0. {
                review["referenceWidthPoints"] = json!(rw);
                review["referenceHeightPoints"] = json!(rh);
            }
        }
        (Some(canvas), Some(review))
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
    // Name the page, so that a book with one unusable page tells which one it is.
    let named = |error: Box<dyn std::error::Error>| {
        let NativeErrorEnvelope { code, message } = NativeErrorEnvelope::from_error(error.as_ref());
        NativeError::new(code, format!("Page {number}: {message}"))
    };
    // Analysis of a reduced tonal page uses the desktop renderer's sampling
    // kernel. Native sample extraction remains valuable on the source grid
    // and for aligned bilevel layers.
    if s.binary || dpi as f64 >= s.dpi {
        if let Some(bytes) = source
            .raster(number, dpi as f64, media, max_pixels)
            .map_err(named)?
        {
            return Ok(bytes);
        }
    }
    let scale = dpi as f64 / 72.;
    let width = (size.0 * scale).round().max(1.) as u64;
    let height = (size.1 * scale).round().max(1.) as u64;
    Ok(region(
        source,
        number,
        v,
        (width, height),
        (0, 0, width, height),
        uncrop,
    )
    .map_err(named)?)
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
    let mut slice = SinglePageSlice::open_with_image_budget(
        source.slice_view(number, media, MAX_PDF_BYTES)?,
        ImageBudget::for_job(),
    )?;
    let mut data = format!("P6\n{w} {h}\n255\n").into_bytes();
    data.try_reserve_exact((w * h * 3) as usize)?;
    let mut matrix = affine(|x, y| point(v, full_width as f64, full_height as f64, x, y));
    matrix[4] -= left as f64;
    matrix[5] -= top_px as f64;
    slice.render_rows(
        w as u32,
        h as u32,
        TileBackground::OpaqueWhite,
        matrix,
        |rows| {
            for px in rows.chunks_exact(4) {
                data.extend_from_slice(&px[..3]);
            }
            Ok::<_, NativeError>(())
        },
    )?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crop(page_number: u32, width_points: f64, height_points: f64) -> CroppedOutput {
        CroppedOutput {
            content: (width_points, height_points),
            kept_content: (width_points, height_points),
            manual: false,
            explicit_margins: false,
            margins: evb_scan_cleanup::MarginsMm {
                left_mm: 0.,
                top_mm: 0.,
                right_mm: 0.,
                bottom_mm: 0.,
            },
            dpi: 144.,
            source_dpi: 144.,
            margin_scale: Some(1.),
            page_number,
            half: CanvasHalf::Full,
            width_points,
            height_points,
        }
    }

    fn book(outputs: &[CroppedOutput], lossless: bool) -> V {
        let mut acc = CanvasAccumulator::new(false);
        acc.dpi = 144.;
        let paper = (400., 600.);
        let key = cell(paper);
        for &o in outputs {
            acc.votes.add(key, paper, 1);
            acc.cropped_votes.add(key, paper, 1);
            acc.cropped_cohorts
                .entry(Some(key))
                .or_default()
                .push(o.width_points, o.height_points);
            acc.crops.push((Some(key), o));
        }
        acc.begin_review();
        acc.finish_with_review(true, lossless, true).1.unwrap()
    }

    // Measure through the same sheet and override resolution used by conversion.
    // The first right half is twice as wide as the other automatic boxes.
    fn spread_book(main: usize, other: usize, settings: &V) -> V {
        let mut acc = CanvasAccumulator::new(false);
        let spreads = main / 2;
        for i in 0..spreads + main % 2 + other {
            let spread = i < spreads;
            let width = if spread {
                600.
            } else if i < spreads + main % 2 {
                300.
            } else {
                400.
            };
            let sheet =
                Sheet::new(&json!({"widthPoints":width, "heightPoints":400.}), true).unwrap();
            let output = |w: f64| {
                json!({"contentBox": {
                    "rotationDegrees":0, "widthNormalized": w / width, "heightNormalized":0.5
                }})
            };
            let outputs = if spread {
                json!({"left": output(120.), "right": output(if i == 0 {240.} else {120.})})
            } else {
                json!({"full": output(120.)})
            };
            let record = json!({
                "classification": if spread {"two-page-spread"} else {"single-uncut-page"},
                "pagePlanEvidence":{"pageNumber": i+1, "rotationDegrees":0, "outputs":outputs}
            });
            let page = sheet.page(i, settings, &record, false).unwrap();
            acc.add(&page, &record, settings);
        }
        acc.begin_review();
        acc.finish_with_review(true, false, true).1.unwrap()
    }

    #[test]
    fn review_includes_uncropped_paper_when_other_pages_have_detected_content() {
        let settings = json!({"layoutMode":"force-single","outputMode":"color","crop":true,"matchPageSize":true,
            "marginsMm":{"leftMm":0,"topMm":0,"rightMm":0,"bottomMm":0}});
        let mut acc = CanvasAccumulator::new(false);
        for index in 0..4 {
            let sheet =
                Sheet::new(&json!({"widthPoints":900.,"heightPoints":1200.}), true).unwrap();
            let mut record = json!({"pagePlanEvidence":{"pageNumber":index+1,"rotationDegrees":0,"outputs":{"full":{}}}});
            if index < 3 {
                record["pagePlanEvidence"]["outputs"]["full"]["contentBox"] =
                    json!({"rotationDegrees":0,"widthNormalized":2./3.,"heightNormalized":2./3.});
            }
            acc.add(
                &sheet.page(index, &settings, &record, false).unwrap(),
                &record,
                &settings,
            );
        }
        acc.begin_review();
        let review = acc.finish_with_review(true, false, true).1.unwrap();
        assert_eq!(review["totalCount"], 1);
        assert_eq!(review["entries"][0]["pageNumber"], 4);
        assert_eq!(review["entries"][0]["scalePercent"], 66.7);
    }

    #[test]
    fn isolated_threshold_counts_spread_halves_only_on_the_dominant_stock() {
        let settings = json!({"layoutMode":"auto","outputMode":"color","crop":true,"matchPageSize":true,
            "marginsMm":{"leftMm":0,"topMm":0,"rightMm":0,"bottomMm":0}});
        for (main, other) in [(9, 0), (9, 2), (10, 4)] {
            assert_eq!(
                spread_book(main, other, &settings)["targetWidthPoints"],
                240.
            );
        }
        for (main, other) in [(10, 0), (11, 0), (10, 2)] {
            let review = spread_book(main, other, &settings);
            assert_eq!(review["targetWidthPoints"], 120.);
            assert_eq!(review["totalCount"], 1);
            assert_eq!(review["entries"][1]["half"], "right");
            assert_eq!(review["entries"][1]["scalePercent"], 50.);
        }
    }

    #[test]
    fn copied_margins_count_just_like_individual_page_margins() {
        let mut settings = json!({"layoutMode":"auto","outputMode":"color","crop":true,"matchPageSize":true,
            "marginsMm":{"leftMm":0,"topMm":0,"rightMm":0,"bottomMm":0}});
        let chosen = json!({"marginsMm":{"leftMm":12.7,"topMm":0,"rightMm":12.7,"bottomMm":0}});
        settings["pageOverrideDefaults"] = chosen.clone();
        let all = spread_book(10, 0, &settings);
        assert!((all["targetWidthPoints"].as_f64().unwrap() - 312.).abs() < 1e-6);
        settings["pageOverrideDefaults"] = V::Null;
        for n in 1..=5 {
            settings["pageOverrides"][n.to_string()] = chosen.clone();
        }
        assert_eq!(spread_book(10, 0, &settings), all);
        settings["pageOverrides"] = V::Null;
        settings["marginsMm"] = chosen["marginsMm"].clone();
        assert!(
            (spread_book(10, 0, &settings)["targetWidthPoints"]
                .as_f64()
                .unwrap()
                - 192.)
                .abs()
                < 1e-6
        );
    }

    #[test]
    fn isolated_automatic_boxes_fit_but_confirmed_tables_set_the_width() {
        let mut pages: Vec<_> = (1..=40).map(|n| crop(n, 120., 200.)).collect();
        assert_eq!(book(&pages, false)["targetWidthPoints"], 120.);
        pages[39] = crop(40, 240., 200.);
        for lossless in [false, true] {
            let review = book(&pages, lossless);
            assert_eq!(review["targetWidthPoints"], 120.);
            assert_eq!(review["entries"][0]["pageNumber"], 40);
            assert_eq!(review["entries"][0]["scalePercent"], 50.);
            pages[39].manual = true;
            let confirmed = book(&pages, lossless);
            assert_eq!(confirmed["targetWidthPoints"], 240.);
            assert_eq!(confirmed["entries"][0]["role"], "sets-size");
            assert_eq!(confirmed["widthDriver"]["pageNumber"], 40);
            pages[39].manual = false;
        }
        pages[12] = crop(13, 220., 210.);
        let review = book(&pages, false);
        assert_eq!(review["targetWidthPoints"], 120.);
        assert_eq!(review["targetHeightPoints"], 200.);
        assert_eq!(review["totalCount"], 2);
        pages[9] = crop(10, 120., 300.);
        let mixed = book(&pages, false);
        assert_eq!(mixed["targetHeightPoints"], 300.);
        assert_eq!(mixed["targetWidthPoints"], 240.);
    }

    #[test]
    fn short_books_and_explicit_margins_keep_their_full_extents() {
        let mut pages = vec![crop(1, 120., 200.), crop(2, 240., 100.), crop(3, 60., 40.)];
        let short = book(&pages, false);
        assert_eq!(short["targetWidthPoints"], 240.);
        assert_eq!(short["targetHeightPoints"], 200.);
        pages.extend([
            crop(4, 120., 200.),
            crop(5, 120., 200.),
            crop(6, 240., 100.),
        ]);
        assert_eq!(book(&pages, false)["targetWidthPoints"], 240.);
        let mut uniform: Vec<_> = (1..=40).map(|n| crop(n, 120., 200.)).collect();
        let page = &mut uniform[4];
        page.explicit_margins = true;
        page.margins.left_mm = 30.;
        page.margins.right_mm = 30.;
        page.width_points += 60. * 72. / 25.4;
        for lossless in [false, true] {
            let review = book(&uniform, lossless);
            assert!((review["targetWidthPoints"].as_f64().unwrap() - 290.08).abs() < 0.01);
            assert_eq!(review["entries"][0]["role"], "sets-size");
            assert_eq!(review["widthDriver"]["pageNumber"], 5);
        }
    }

    #[test]
    fn review_tracker_emits_width_and_height_drivers_without_outliers() {
        let mut tracker = ReviewTracker {
            dominant: None,
            dominant_target: (0.0, 0.0),
            ref_size: (400.0, 600.0),
            ..ReviewTracker::default()
        };
        let outputs = [
            crop(1, 400., 600.),
            CroppedOutput {
                half: CanvasHalf::Left,
                ..crop(2, 440., 610.)
            },
            CroppedOutput {
                half: CanvasHalf::Right,
                ..crop(3, 410., 650.)
            },
        ];
        for output in outputs {
            tracker.push(None, output);
        }
        let mut acc = CanvasAccumulator::new(false);
        acc.dpi = 150.0;
        acc.votes.total = 3;
        acc.review = Some(tracker);
        let (_canvas, review) = acc.finish_with_review(true, false, true);
        let review = review.expect("expected matchedSizeReview JSON");
        assert_eq!(review["entries"].as_array().map(Vec::len), Some(0));
        assert_eq!(review["totalCount"], 0);
        assert_eq!(review["widthDriver"]["pageNumber"], 2);
        assert_eq!(review["widthDriver"]["half"], "left");
        assert_eq!(review["widthDriver"]["widthPoints"], 440.0);
        assert_eq!(review["heightDriver"]["pageNumber"], 3);
        assert_eq!(review["heightDriver"]["half"], "right");
        assert_eq!(review["heightDriver"]["heightPoints"], 650.0);
    }
}
