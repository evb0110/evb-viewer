use crate::{policy::*, Result};
use evb_native_support::{job::Host, NativeError, NativeErrorEnvelope};
use evb_pdf_page_ops::{ScanPageContentError, ScanSource};
use evb_pdf_tile::{ImageBudget, SinglePageSlice, TileBackground, MAX_PDF_BYTES};
use evb_scan_cleanup::{
    engine::{document_analysis::AlternateView, lossless_placement::PdfPageGeometry},
    job::Page,
    protocol::manifest_v3::DocumentCanvas,
    scan_placement_scale as placement_scale,
};
use serde_json::{json, Value as V};

pub struct Sheet {
    pub view: V,
    pub media: Option<V>,
    /// Whether the page's content was read. The fields below, except `facing`,
    /// hold their defaults until it is.
    pub inspected: bool,
    pub inspection_error: Option<NativeError>,
    pub annotated: bool,
    pub has_associated_files: bool,
    /// The page's marks as `[x1, y1, x2, y2]` in its own coordinates.
    pub annotations: Vec<[f64; 4]>,
    pub hidden_answers: Vec<[f64; 4]>,
    pub complete: bool,
    pub turn_pixels: Option<u64>,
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
    let mut outline = None;
    for first in (1..=count).step_by(128) {
        let last = count.min(first + 127);
        match inspect_range(source, first, last) {
            Ok(batch) => {
                sheets.extend(batch);
                continue;
            }
            Err(error) if error.is::<ScanPageContentError>() => {}
            Err(error) => return Err(error),
        }
        // A batch error says nothing about which sheets failed. Isolate
        // each failure using the same inspector and keep the source indices.
        for n in first..=last {
            match inspect_range(source, n, n) {
                Ok(page) => sheets.extend(page),
                Err(error) if !error.is::<ScanPageContentError>() => return Err(error),
                Err(error) => {
                    let boxes = match &outline {
                        Some(boxes) => boxes,
                        None => outline.insert(source.outline()?),
                    };
                    let mut page = Sheet::new(&boxes[n as usize - 1], true)?;
                    page.inspection_error = Some(named_page_error(n, error));
                    sheets.push(page);
                }
            }
        }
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
    sheets[number as usize - 1]
        .inspect(source, number)
        .map_err(|e| named_page_error(number, e))?;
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
    for sheet in sheets.iter().filter(|s| s.inspection_error.is_none()) {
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
            "hasAssociatedFiles",
            "annotationRects",
            "hiddenAnswers",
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
            inspection_error: None,
            annotated: p["hasAnnotations"] == true,
            has_associated_files: p["hasAssociatedFiles"] == true,
            hidden_answers: serde_json::from_value::<Option<_>>(p["hiddenAnswers"].clone())?
                .unwrap_or_default(),
            annotations: match &p["annotationRects"] {
                V::Null => Vec::new(),
                rects => serde_json::from_value(rects.clone())?,
            },
            complete: p["rasterInventoryComplete"] == true,
            turn_pixels: match p["rasterUses"].as_array().map(Vec::as_slice) {
                Some([]) => Some(0),
                Some([im]) if num(&im["objectNumber"]) > 0. => {
                    Some((num(&im["widthPx"]) * num(&im["heightPx"])) as u64)
                }
                _ => None,
            },
            binary,
            facing: false,
            background,
            detected,
            dpi,
        })
    }
    // Hold the only decoded picture across all four tiles. Multi-image,
    // incomplete and over-budget sheets cannot prove a clear perimeter.
    pub fn plain_perimeter(
        &self,
        host: &impl Host,
        source: &mut ScanSource<'_>,
        index: usize,
        settings: &V,
        record: &V,
        angle: f64,
    ) -> Result<bool> {
        let budget = evb_native_support::batch::decoded_batch_budget(host.memory_mb());
        let max_pixels = (budget / 8).min(evb_pdf_tile::MAX_IMAGE_PIXELS);
        if !self.complete || self.annotated || self.turn_pixels.is_none_or(|p| p > max_pixels) {
            return Ok(false);
        }
        let media = record["alternateView"] == true;
        let v = self.view(media);
        let choice = override_for(settings, index + 1);
        let size = physical(v);
        let (output_dpi, _, _) = self.resolution(size, settings, record, &choice, false);
        let dpi = f64::from(output_dpi).max(self.dpi);
        let (w, h) = dimensions(size, dpi.ceil() as u32);
        if w > EDGE || h > EDGE || w * h > limit("bw") {
            return Ok(false);
        }
        let (sin, cos) = (-angle.to_radians()).sin_cos();
        let (cx, cy) = (w as f64 / 2., h as f64 / 2.);
        let apron = 1. + (cos.abs() + sin.abs()) / 2.;
        let band = |half: f64| (apron + sin.abs() * half).ceil() as u64;
        let (a, b) = (band(cy), band(cx));
        if a * 2 >= w || b * 2 >= h || (a * h).max(b * w) > budget / 32 {
            return Ok(false);
        }
        let cancel = host.cancel_flag().unwrap_or_default();
        let stop = move || cancel.load(std::sync::atomic::Ordering::Relaxed);
        let cap = MAX_PDF_BYTES.min((budget / 2) as usize);
        let slice = source.slice_view(index as u32 + 1, media, cap)?;
        if !slice.complete {
            return Ok(false);
        }
        let limits = ImageBudget::new(0, stop.clone()).with_cache_bytes(0);
        let mut pdf = SinglePageSlice::open_with_image_budget(slice.bytes, limits)?;
        pdf.hold_oversized_picture(true);
        let mut paper = None;
        let middle = h - 2 * b;
        let sides = [(0, b, a, middle), (w - a, b, a, middle)];
        for (x, y, width, height) in [(0, 0, w, b), (0, h - b, w, b)].into_iter().chain(sides) {
            let mut m = affine(|x, y| point(v, w as f64, h as f64, x, y));
            m[4] -= x as f64;
            m[5] -= y as f64;
            let pixels = pdf
                .render_tile(width as u32, height as u32, TileBackground::OpaqueWhite, m)?
                .complete()?;
            for (j, row) in pixels.chunks_exact(4 * width as usize).enumerate() {
                if stop() {
                    return Ok(false);
                }
                let dy = (y + j as u64) as f64 + 0.5 - cy;
                for (i, p) in row.chunks_exact(4).enumerate() {
                    let dx = (x + i as u64) as f64 + 0.5 - cx;
                    if (cos * dx - sin * dy).abs() <= cx - apron
                        && (sin * dx + cos * dy).abs() <= cy - apron
                    {
                        continue;
                    }
                    let reference = paper.get_or_insert([p[0], p[1], p[2]]);
                    if p.iter().zip(reference).any(|(c, r)| c.abs_diff(*r) >= 14) {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(!stop())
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
    /// The annotations inside `view`, as `[left, top, right, bottom]` fractions
    /// of the page shown under `rotation`.
    pub fn normalized_annotations(&self, view: &V, rotation: &V) -> Vec<[f64; 4]> {
        self.annotations
            .iter()
            .map(|&[x1, y1, x2, y2]| {
                let corner = |x, y| {
                    let (x, y) = point(view, 1., 1., x, y);
                    let (x, y) = match rotation.as_i64() {
                        Some(90) => (1. - y, x),
                        Some(180) => (1. - x, 1. - y),
                        Some(270) => (y, 1. - x),
                        _ => (x, y),
                    };
                    (x.clamp(0., 1.), y.clamp(0., 1.))
                };
                let (a, b) = (corner(x1, y1), corner(x2, y2));
                [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]
            })
            .filter(|[left, top, right, bottom]| right > left && bottom > top)
            .collect()
    }
    fn resolution<'a>(
        &self,
        size: Size,
        settings: &'a V,
        record: &'a V,
        p: &'a V,
        detect: bool,
    ) -> (u32, f64, &'a str) {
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
            analysis(size, self.dpi)
        } else {
            bounded(size, req, limit(resolved))
        };
        (dpi, if detect { f64::from(dpi) } else { req }, resolved)
    }

    pub fn page(&self, index: usize, settings: &V, record: &V, detect: bool) -> Result<Page> {
        let mut p = override_for(settings, index + 1);
        if detect {
            // Measure every sheet automatically during detection so clearing a
            // manual crop or re-including an excluded page never replays manual
            // or excluded evidence; both overrides apply afterwards in
            // calibration, preview, and conversion.
            p["excluded"] = json!(self.inspection_error.is_some());
            p["manualContentBoxes"] = json!({});
        }
        let evidence = &record["pagePlanEvidence"];
        let replay = evidence["rotationDegrees"] == p["rotationDegrees"]
            && evidence["pageNumber"] == index + 1
            && evidence["layoutClassification"] == record["classification"];
        let view = self.view(record["alternateView"] == true);
        let size = physical(view);
        let (dpi, req, resolved) = self.resolution(size, settings, record, &p, detect);
        let lossless = settings["preserveOriginalQuality"] == true;
        let mut input = json!({"facingPairGeometry":self.facing,"pageOverride":p,"dpi":dpi,"requestedRenderDpi":req,"sourceDpi":self.dpi,"sourceHasBilevelLayer":self.binary,"sourceBackgroundDpi":self.background,"qualityPath":if lossless{"lossless"}else{"raster"},"experimental":{"autoDewarp":settings["autoDewarp"]==true},"placementAnchors":record["placementAnchors"]});
        if let Some(depth) = settings.get("autoDewarpDepth") {
            input["experimental"]["autoDewarpDepth"] = depth.clone();
        }
        if !detect {
            input["annotationRects"] = self
                .normalized_annotations(view, &p["rotationDegrees"])
                .into_iter()
                .map(|[l, t, r, b]| json!({"rotationDegrees":p["rotationDegrees"],"xNormalized":l,"yNormalized":t,"widthNormalized":r-l,"heightNormalized":b-t}))
                .collect();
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
                            ("sizeVotingContentBox", "sizeVotingContentBoxes"),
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
        let mut options: evb_scan_cleanup::CleanupOptions =
            serde_json::from_value(effective_for(settings, &input))?;
        options.measure_paper = detect;
        // A sheet with its own files must survive automatic blank-page removal.
        options.skip_blank_pages &= !self.has_associated_files;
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
struct Uncut {
    intact: bool,
    ink: Size,
}

impl Uncut {
    fn keeps_paper(self, shared: bool, target: Size) -> bool {
        shared || self.intact || material_axes(self.ink, target).is_some()
    }
}

#[derive(Clone, Copy, Debug)]
struct CroppedOutput {
    uncut: Option<Uncut>,
    // A tied maximum keeps its first label but loses its scale on disagreement.
    margin_scale: Option<f64>,
    page_number: u32,
    half: CanvasHalf,
    width_points: f64,
    height_points: f64,
    /// The output's size over its annotations, at least the size above.
    annotated: Size,
}

#[derive(Clone, Copy, Debug)]
struct ReviewEntry {
    output: CroppedOutput,
    axes: ReviewAxes,
    role: ReviewRole,
}

#[derive(Default)]
struct CroppedCohort {
    width_points: f64,
    height_points: f64,
    widths: std::collections::BTreeMap<i32, (usize, f64)>,
    heights: std::collections::BTreeMap<i32, (usize, f64)>,
    annotated_widths: std::collections::BTreeMap<i32, (usize, f64)>,
    annotated_heights: std::collections::BTreeMap<i32, (usize, f64)>,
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
    fn push(&mut self, output: CroppedOutput) {
        self.width_points = self.width_points.max(output.width_points);
        self.height_points = self.height_points.max(output.height_points);
        Self::add_hist(&mut self.widths, output.width_points);
        Self::add_hist(&mut self.heights, output.height_points);
        Self::add_hist(&mut self.annotated_widths, output.annotated.0);
        Self::add_hist(&mut self.annotated_heights, output.annotated.1);
    }
}

struct ClassifiedPage {
    key: Cell,
    size: Size,
    produced_count: usize,
    crop_vote_weight: usize,
    outputs: Vec<CroppedOutput>,
}

// Visits every output in page order. Only names can be truncated.
// Keep early review entries and the first ties at each growing canvas edge.
#[derive(Default)]
struct ReviewTracker {
    dominant: Option<Cell>,
    dominant_target: Size,
    ref_size: Size,
    /// How far annotations may take an output past its own print.
    annotated_limit: Size,
    canvas: Size,
    width_driver: Option<CroppedOutput>,
    height_driver: Option<CroppedOutput>,
    width_setters: Vec<ReviewEntry>,
    height_setters: Vec<ReviewEntry>,
    first_entries: Vec<ReviewEntry>,
    last_page: Option<u32>,
    total_count: usize,
}

impl ReviewTracker {
    fn measure(&mut self, cohort: Option<Cell>, mut output: CroppedOutput) -> Option<ReviewEntry> {
        let size = (
            output
                .width_points
                .max(output.annotated.0.min(self.annotated_limit.0)),
            output
                .height_points
                .max(output.annotated.1.min(self.annotated_limit.1)),
        );
        (output.width_points, output.height_points) = size;
        let outside = self
            .dominant
            .is_some_and(|key| !cohort.is_some_and(|k| near(k, key)));
        let fitted = if outside {
            material_axes(size, self.dominant_target)
        } else {
            None
        };
        let (axes, role) = if let Some(axes) = fitted {
            (axes, ReviewRole::FittedToCanvas)
        } else {
            let consider =
                |driver: &mut Option<CroppedOutput>, extent: fn(CroppedOutput) -> f64| match driver
                {
                    Some(best) if extent(*best) >= extent(output) => {
                        if extent(*best) == extent(output)
                            && best.margin_scale != output.margin_scale
                        {
                            best.margin_scale = None;
                        }
                    }
                    _ => *driver = Some(output),
                };
            consider(&mut self.width_driver, |crop| crop.width_points);
            consider(&mut self.height_driver, |crop| crop.height_points);
            // A moderately larger minority crop can enlarge the canvas, but
            // the threshold for fitting its peers stays fixed for the book.
            self.canvas.0 = self.canvas.0.max(size.0);
            self.canvas.1 = self.canvas.1.max(size.1);
            (
                material_axes(size, self.ref_size)?,
                ReviewRole::OversizedPeer,
            )
        };
        Some(ReviewEntry { output, axes, role })
    }

    fn name(&mut self, entry: ReviewEntry) {
        let ReviewEntry { output, axes, role } = entry;
        if self.last_page != Some(output.page_number) {
            self.last_page = Some(output.page_number);
            self.total_count += 1;
        }
        if self.first_entries.len() < MATCHED_SIZE_REVIEW_MAX_ENTRIES {
            self.first_entries.push(entry);
        }
        if role == ReviewRole::FittedToCanvas {
            return;
        }
        if axes != ReviewAxes::Height
            && output.width_points == self.canvas.0
            && self.width_setters.len() < MATCHED_SIZE_REVIEW_MAX_ENTRIES
        {
            self.width_setters.push(entry);
        }
        if axes != ReviewAxes::Width
            && output.height_points == self.canvas.1
            && self.height_setters.len() < MATCHED_SIZE_REVIEW_MAX_ENTRIES
        {
            self.height_setters.push(entry);
        }
    }

    fn finish(
        self,
    ) -> (
        Size,
        Vec<ReviewEntry>,
        usize,
        Option<CroppedOutput>,
        Option<CroppedOutput>,
    ) {
        // Reserve the first setter of each axis, then any other setters,
        // then remaining slots in reading order. A half can set both axes.
        let key = |e: &ReviewEntry| (e.output.page_number, e.output.half);
        let reserved = [
            self.width_setters.first().map(key),
            self.height_setters.first().map(key),
        ];
        let mut entries = self.first_entries;
        entries.extend(self.width_setters);
        entries.extend(self.height_setters);
        entries.sort_unstable_by_key(key);
        entries.dedup_by_key(|e| key(e));
        for entry in &mut entries {
            if entry.role == ReviewRole::FittedToCanvas {
                continue;
            }
            let width =
                entry.axes != ReviewAxes::Height && entry.output.width_points == self.canvas.0;
            let height =
                entry.axes != ReviewAxes::Width && entry.output.height_points == self.canvas.1;
            entry.axes = match (width, height) {
                (true, true) => ReviewAxes::Both,
                (true, false) => ReviewAxes::Width,
                (false, true) => ReviewAxes::Height,
                (false, false) => continue,
            };
            entry.role = ReviewRole::SetsSize;
        }
        entries.sort_by_key(|e| {
            (
                !reserved.contains(&Some(key(e))),
                e.role != ReviewRole::SetsSize,
            )
        });
        entries.truncate(MATCHED_SIZE_REVIEW_MAX_ENTRIES);
        entries.sort_unstable_by_key(key);
        (
            self.canvas,
            entries,
            self.total_count,
            self.width_driver,
            self.height_driver,
        )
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

/// Annotations size the matched page as far as most outputs need. The output
/// that reaches furthest never decides alone, unless it is the only one.
fn annotated_limit<'a>(
    histograms: impl Iterator<Item = &'a std::collections::BTreeMap<i32, (usize, f64)>> + Clone,
) -> f64 {
    let total: usize = (histograms.clone().flat_map(|hist| hist.values()))
        .map(|(count, _)| count)
        .sum();
    let most = total.saturating_sub(1).max(1) as f64 / total.max(1) as f64;
    extent_quantile(histograms, MATCHED_SIZE_REFERENCE_QUANTILE.min(most))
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

/// The output's content size over its annotations and its size-voting printed extent.
fn content_box_for_half(p: &Page, half: CanvasHalf, evidence: Option<&V>) -> Option<(Size, Size)> {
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
            .then_some(((b.width, b.height), (b.width, b.height)));
    }
    if let Some(ev) = evidence {
        let size = |key: &str| {
            let box_val = &ev["outputs"][half.key()][key];
            let bw = box_val["widthNormalized"].as_f64().unwrap_or(0.);
            let bh = box_val["heightNormalized"].as_f64().unwrap_or(0.);
            (box_val["rotationDegrees"].as_i64() == Some(rotation_deg)
                && bw.is_finite()
                && bh.is_finite()
                && bw > 0.
                && bh > 0.)
                .then_some((bw, bh))
        };
        if let Some(whole) = size("contentBox") {
            let has_annotations = size("printedContentBox");
            let printed = has_annotations.unwrap_or(whole);
            // Older or missing records omit `sizeVotingContentBox` (= unknown -> keep `printed`, never zero).
            let voting = size("sizeVotingContentBox")
                .map(|(vw, vh)| (vw.min(printed.0), vh.min(printed.1)))
                .filter(|&(vw, vh)| vw > 0. && vh > 0.)
                .unwrap_or(printed);
            let annotated = if has_annotations.is_some() {
                (
                    voting.0 + (whole.0 - printed.0).max(0.),
                    voting.1 + (whole.1 - printed.1).max(0.),
                )
            } else {
                voting
            };
            return Some((annotated, voting));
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
            .then_some(((b.width, b.height), (b.width, b.height)))
    })
}

fn classify_page(
    p: &Page,
    record: &V,
    detection_open: bool,
    compatible: bool,
) -> Option<ClassifiedPage> {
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
    let (mut x, y) = sheet_size(p);
    let rotation = i64::from(p.options.rotation.degrees());
    let evidence = &record["pagePlanEvidence"];
    let evidence_compatible = evidence.is_object()
        && evidence["pageNumber"].as_u64() == Some((p.index + 1) as u64)
        && evidence["rotationDegrees"].as_i64() == Some(rotation);
    let compatible_evidence = evidence_compatible.then_some(evidence);
    let (split_paper, mut halves) = produced_shares_and_halves(p, record, compatible_evidence);
    let sheet_width = x;
    if split_paper {
        x /= 2.;
    }
    if !(x.is_finite() && y.is_finite() && x > 0. && y > 0.) {
        return None;
    }
    let key = cell((x, y));
    // Exclude skipped leaves before either tally. Missing evidence cannot
    // drop a page, and an explicit crop takes precedence over an old verdict.
    if p.options.skip_blank_pages
        && compatible_plan(p, record)
        && p.options.manual_zones.picture.is_empty()
        && p.options.manual_zones.fill.is_empty()
        && p.options.annotation_rects.is_empty()
        && p.options.manual_skew_degrees.is_none()
    {
        if let Some(ev) = compatible_evidence {
            halves.retain(|&half| {
                ev["outputs"][half.key()]["blankVerdict"] != "blank"
                    || content_box_for_half(p, half, Some(ev)).is_some()
            });
        }
    }
    let produced_count = halves.len();
    let mut crop_vote_weight = 0;
    let mut outputs = Vec::new();
    if p.options.crop_content {
        let margins = p.options.margins_mm.unwrap_or_default();
        let dx = (margins.left_mm + margins.right_mm) * 72. / 25.4;
        let dy = (margins.top_mm + margins.bottom_mm) * 72. / 25.4;
        let scale = placement_scale(sheet_width.max(y), p.geometry.source_dpi);
        outputs.reserve(halves.len());
        for half in halves {
            if let Some((whole, printed)) = content_box_for_half(p, half, compatible_evidence) {
                crop_vote_weight += 1;
                let size = |(w, h): Size| (sheet_width * w + dx * scale, y * h + dy * scale);
                let (cw, ch) = size(printed);
                if cw.is_finite() && ch.is_finite() && cw > 0. && ch > 0. {
                    outputs.push(CroppedOutput {
                        uncut: compatible.then(|| Uncut {
                            intact: intact(p, record),
                            ink: (sheet_width * printed.0, y * printed.1),
                        }),
                        margin_scale: Some(scale),
                        page_number: (p.index + 1) as u32,
                        half,
                        width_points: cw,
                        height_points: ch,
                        annotated: size(whole),
                    });
                }
            } else if !p.options.experimental.auto_dewarp {
                // No crop geometry is needed for a retained leaf to count
                // towards its paper cohort. Legacy evidence abstains.
                let verdict = compatible_evidence
                    .and_then(|ev| ev["outputs"][half.key()]["blankVerdict"].as_str());
                if matches!(verdict, Some("kept" | "blank")) {
                    crop_vote_weight += 1;
                }
            }
        }
    }
    Some(ClassifiedPage {
        key,
        size: (x, y),
        produced_count,
        crop_vote_weight,
        outputs,
    })
}

/// The matched document canvas and any shared cropped-paper margin scale.
#[derive(Clone, Copy, Debug)]
pub struct MatchedCanvas {
    pub canvas: DocumentCanvas,
    pub cropped_margin_scale: Option<f64>,
    pub papers: Papers,
}

fn sheet_size(p: &Page) -> Size {
    let g = p.geometry;
    let unit = g.user_unit.unwrap_or(1.);
    let (mut x, mut y) = (g.width_points * unit, g.height_points * unit);
    let rotation = i64::from(p.options.rotation.degrees());
    if (g.rotation + rotation) % 180 != 0 {
        std::mem::swap(&mut x, &mut y);
    }
    (x, y)
}

// Only replay a plan on the same leaves. A forced layout can name the same
// halves while replacing the detected cut with another one.
fn compatible_plan(p: &Page, record: &V) -> bool {
    use evb_scan_cleanup::LayoutMode;
    let evidence = &record["pagePlanEvidence"];
    let layout_matches = match (p.options.layout, record["classification"].as_str()) {
        (LayoutMode::Single, Some("single-uncut-page")) => true,
        (LayoutMode::TwoPage, Some("two-page-spread"))
        | (LayoutMode::PageWithOffcut, Some("page-with-offcut")) => {
            p.options.automatic_split.is_some_and(|cut| {
                cut.rotation == p.options.rotation
                    && evidence["automaticSplit"]["rotationDegrees"] == cut.rotation.degrees()
                    && evidence["automaticSplit"]["xNormalized"] == cut.x
            })
        }
        _ => false,
    };
    layout_matches
        && evidence["pageNumber"] == p.index + 1
        && evidence["rotationDegrees"] == p.options.rotation.degrees()
        && evidence["layoutClassification"] == record["classification"]
        && p.options.manual_split_x.is_none()
        && !p.options.experimental.auto_dewarp
}

fn compatible_sheet(p: &Page, record: &V, settings: &V) -> bool {
    if settings["layoutMode"] != "auto" || settings["pageAlignment"] != "ink" {
        return false;
    }
    let choice = override_for(settings, p.index + 1);
    if choice["layoutOverride"] != "auto" {
        return false;
    }
    record["classification"] == "single-uncut-page"
        && compatible_plan(p, record)
        && placement_scale(
            p.geometry.width_points.max(p.geometry.height_points)
                * p.geometry.user_unit.unwrap_or(1.),
            p.geometry.source_dpi,
        ) == 1.
        && p.options.crop_content
        && p.options.match_page_size
}

fn automatic_border(p: &Page) -> bool {
    p.options
        .margins_mm
        .is_some_and(|m| [m.left_mm, m.top_mm, m.right_mm, m.bottom_mm] == [5.; 4])
}

fn crop_size(p: &Page, record: &V, (w, h): Size) -> Size {
    let content = &record["pagePlanEvidence"]["outputs"]["full"]["contentBox"];
    let (cw, ch) = p.options.manual_content_boxes.full.map_or_else(
        || {
            (
                content["widthNormalized"].as_f64().unwrap_or(1.),
                content["heightNormalized"].as_f64().unwrap_or(1.),
            )
        },
        |b| (b.width, b.height),
    );
    (cw * w, ch * h)
}

fn intact(p: &Page, record: &V) -> bool {
    automatic_border(p)
        && p.options.rotation.degrees() == 0
        && p.options.manual_skew_degrees.is_none()
        && p.options.placement_overrides.full.is_none()
        && p.options.manual_content_boxes.full.is_none()
        && !record["pagePlanEvidence"]["outputs"]["full"]["paperTurn"].is_null()
        && p.options
            .source_cleanup_geometry
            .as_ref()
            .is_some_and(|g| g.leaf_boundaries.is_none())
}

fn paper_extent(p: &Page, record: &V, size: Size) -> Size {
    let (mut w, mut h) = size;
    if !automatic_border(p) {
        // Detached ink stays in the rendered crop. Only the sizing box, including
        // protected annotations or a manual crop, can enlarge the shared paper.
        let (cw, ch) = content_box_for_half(p, CanvasHalf::Full, Some(&record["pagePlanEvidence"]))
            .map_or_else(|| crop_size(p, record, size), |((x, y), _)| (x * w, y * h));
        let m = p.options.margins_mm.unwrap_or_default();
        w = w.max(cw + (m.left_mm + m.right_mm) * 72. / 25.4);
        h = h.max(ch + (m.top_mm + m.bottom_mm) * 72. / 25.4);
    }
    (w, h)
}

type Papers = [Option<(Cell, Size)>; 2];

fn paper_for(papers: &Papers, key: Cell) -> Option<usize> {
    papers
        .iter()
        .position(|slot| slot.is_some_and(|(reference, _)| near(reference, key)))
}

impl MatchedCanvas {
    pub fn fits(&self, p: &Page, record: &V, settings: &V) -> bool {
        let size = sheet_size(p);
        let Some((_, (w, h))) = paper_for(&self.papers, cell(size)).and_then(|i| self.papers[i])
        else {
            return true;
        };
        let (x, y) = paper_extent(p, record, size);
        // A supplied preview size can round down on its JSON round trip.
        const TOLERANCE_PT: f64 = 0.01;
        !compatible_sheet(p, record, settings) || (x <= w + TOLERANCE_PT && y <= h + TOLERANCE_PT)
    }

    pub fn place(&self, p: &mut Page, record: &V, settings: &V) {
        p.options.cropped_margin_scale = self.cropped_margin_scale;
        if !compatible_sheet(p, record, settings) {
            return;
        }
        let (w, h) = sheet_size(p);
        let shared = paper_for(&self.papers, cell((w, h))).and_then(|i| self.papers[i]);
        let keep_frame = intact(p, record);
        let sheet = Uncut {
            intact: keep_frame,
            ink: content_box_for_half(p, CanvasHalf::Full, Some(&record["pagePlanEvidence"]))
                .map_or((0., 0.), |(_, (x, y))| (x * w, y * h)),
        };
        if !sheet.keeps_paper(
            shared.is_some(),
            (self.canvas.width_points, self.canvas.height_points),
        ) {
            return;
        }
        let size = shared.map_or_else(|| paper_extent(p, record, (w, h)), |(_, size)| size);
        let dpi = bounded(size, p.options.dpi, p.options.max_pixels);
        let (width, height) = dimensions(size, dpi);
        p.options.original_paper = Some(DocumentCanvas {
            width_points: size.0,
            height_points: size.1,
            width_px: width as usize,
            height_px: height as usize,
        });
        // All compatible sheets share paper, even when an edge still needs cleanup.
        if !keep_frame {
            if automatic_border(p) {
                let (cw, ch) = crop_size(p, record, (w, h));
                let spare = (size.0 - cw).min(size.1 - ch).max(0.);
                p.options.cropped_margin_scale = Some((spare * 25.4 / 72. / 10.).min(1.));
            } else {
                p.options.cropped_margin_scale = Some(1.);
            }
            return;
        }
        let full = &record["pagePlanEvidence"]["outputs"]["full"];
        let crop = p.options.automatic_content_boxes.full;
        p.options.margins_mm = crop.filter(|_| full["trimMarginSpecks"] == true).map(|b| {
            evb_scan_cleanup::MarginsMm {
                left_mm: b.x * w * 25.4 / 72.,
                top_mm: b.y * h * 25.4 / 72.,
                right_mm: 0.,
                bottom_mm: 0.,
            }
        });
        p.options.crop_content = p.options.margins_mm.is_some();
        p.options.cropped_margin_scale = Some(1.);
        p.options.page_alignment = evb_scan_cleanup::PageAlignment::TopLeft;
        // Only a certified angle may turn a fixed sheet, even if rendering finds fresh skew.
        p.options.automatic_skew_degrees.full = Some(full["paperTurn"].as_f64().unwrap_or(0.));
    }
}

pub struct CanvasAccumulator {
    w: f64,
    h: f64,
    formats: PaperTally,
    extents: std::collections::BTreeMap<Cell, Size>,
    compatible_count: usize,
    votes: PaperTally,
    cropped_votes: PaperTally,
    cropped_cohorts: std::collections::BTreeMap<Option<Cell>, CroppedCohort>,
    /// Every cropped output in page order. Naming them needs the totals first.
    outputs: Vec<(Cell, CroppedOutput)>,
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
            formats: PaperTally::default(),
            extents: std::collections::BTreeMap::new(),
            compatible_count: 0,
            votes: PaperTally::default(),
            cropped_votes: PaperTally::default(),
            cropped_cohorts: std::collections::BTreeMap::new(),
            outputs: Vec::new(),
            dpi: 1.,
            detection_open,
        }
    }
    fn needs_resolution(&self, p: &Page, record: &V) -> bool {
        let g = p.geometry;
        oversized(g.width_points.max(g.height_points) * g.user_unit.unwrap_or(1.))
            && classify_page(p, record, self.detection_open, false)
                .is_some_and(|page| !page.outputs.is_empty())
    }
    pub fn add(&mut self, p: &Page, record: &V, settings: &V) {
        let compatible = compatible_sheet(p, record, settings);
        let Some(page) = classify_page(p, record, self.detection_open, compatible) else {
            return;
        };
        if page.produced_count == 0 {
            return;
        }
        self.votes.add(page.key, page.size, page.produced_count);
        let full = &record["pagePlanEvidence"]["outputs"]["full"];
        if compatible {
            self.compatible_count += 1;
            // Only body text establishes a format. Its paper must accommodate
            // the full extent of every compatible sheet on both axes.
            let vote = full["paperTurn"].is_number()
                && full["printLandmarks"]["bodyRows"].as_u64().unwrap_or(0) >= 4;
            self.formats.add(page.key, page.size, usize::from(vote));
            // The bounded vote tally can discard a sparse sheet that still needs paper.
            let (w, h) = paper_extent(p, record, page.size);
            let (x, y) = self.extents.entry(page.key).or_default();
            *x = x.max(w);
            *y = y.max(h);
        }
        if page.crop_vote_weight > 0 {
            self.cropped_votes
                .add(page.key, page.size, page.crop_vote_weight);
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
                .push(output);
            self.outputs.push((page.key, output));
        }
        if is_larger_rect(page.size, (self.w, self.h)) {
            (self.w, self.h) = page.size;
        }
        self.dpi = self.dpi.max(p.options.dpi);
    }
    /// Sizes and names the cropped outputs against the totals of the whole document.
    fn review(&mut self, papers: &Papers) -> Option<ReviewTracker> {
        if self.cropped_cohorts.is_empty() {
            return None;
        }
        // A foldout must not set the paper for the other sheets. Count
        // original pages, including blank backs, even when scanning jitter
        // scattered a single format across several neighbouring cells.
        let mut foldouts = std::collections::BTreeSet::new();
        for (&key, crop) in &self.cropped_cohorts {
            let Some((key, &(w, h))) = key.and_then(|k| self.extents.get_key_value(&k)) else {
                continue;
            };
            let size = (crop.width_points.min(w), crop.height_points.min(h));
            let smaller: usize = self
                .votes
                .cohorts
                .values()
                .filter(|(_, paper)| material_axes(size, *paper).is_some())
                .map(|(n, _)| n)
                .sum();
            if smaller * 4 >= self.votes.total * 3 {
                foldouts.insert(*key);
            }
        }
        if !foldouts.is_empty() && foldouts.len() < self.cropped_cohorts.len() {
            self.cropped_cohorts
                .retain(|k, _| !k.is_some_and(|k| foldouts.contains(&k)));
            self.outputs.retain(|(k, _)| !foldouts.contains(k));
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
        let annotated_limit = (
            annotated_limit(sizing.iter().map(|c| &c.annotated_widths)),
            annotated_limit(sizing.iter().map(|c| &c.annotated_heights)),
        );
        let largest = |extent: fn(&CroppedCohort) -> f64, limit: f64| {
            sizing.iter().map(|c| extent(c)).fold(limit, f64::max)
        };
        let dominant_target = (
            largest(|c| c.width_points, annotated_limit.0),
            largest(|c| c.height_points, annotated_limit.1),
        );
        let mut tracker = ReviewTracker {
            dominant: dom_key.filter(|_| has_dominant),
            dominant_target,
            canvas: dominant_target,
            ref_size,
            annotated_limit,
            ..Default::default()
        };
        // A later peer can enlarge the canvas. Decide which warnings to
        // count and name against the same final target used by placement.
        let entries: Vec<_> = std::mem::take(&mut self.outputs)
            .into_iter()
            .filter_map(|(key, output)| {
                let cohort = self.cropped_cohorts.contains_key(&Some(key)).then_some(key);
                tracker.measure(cohort, output).map(|entry| (key, entry))
            })
            .collect();
        for (key, entry) in entries {
            if entry.role == ReviewRole::FittedToCanvas
                && entry.output.uncut.is_some_and(|sheet| {
                    sheet.keeps_paper(paper_for(papers, key).is_some(), tracker.canvas)
                })
            {
                continue;
            }
            tracker.name(entry);
        }
        Some(tracker)
    }
    /// Finalizes the matched canvas and its review.
    pub fn finish_with_review(mut self, settled: bool) -> (Option<MatchedCanvas>, Option<V>) {
        if self.votes.total == 0 {
            return (None, None);
        }
        // Three pages cannot establish a format. Abstain if several competing
        // repeated sizes leave the physical scale ambiguous (e.g. mixed DPI).
        let mut papers = [None; 2];
        // Group in cell order. The reference stays fixed even when another
        // sheet extends the paper or needs wider margins.
        let mut groups: Vec<(Cell, usize)> = Vec::new();
        for (&key, &(votes, _)) in &self.formats.cohorts {
            if let Some((_, n)) = groups
                .iter_mut()
                .find(|(reference, _)| near(*reference, key))
            {
                *n += votes;
            } else {
                groups.push((key, votes));
            }
        }
        groups.retain(|(_, n)| *n >= 2);
        if settled
            && self.compatible_count * 4 >= self.votes.total * 3
            && groups.len() <= papers.len()
        {
            groups.retain(|&(_, n)| n >= 4);
            for (slot, (key, _)) in papers.iter_mut().zip(groups) {
                *slot = Some((key, (0., 0.)));
            }
        }
        // A rejected group's neighbour may now belong to a surviving format.
        let mut uniform = self.compatible_count == self.votes.total;
        for (&key, &(w, h)) in &self.extents {
            let slot = paper_for(&papers, key);
            uniform &= slot == Some(0);
            if let Some((_, (x, y))) = slot.and_then(|i| papers[i].as_mut()) {
                *x = x.max(w);
                *y = y.max(h);
            }
        }
        let uniform = papers[0].filter(|_| uniform).map(|(_, size)| size);
        let (applied_policy, reference, named, total_count, width_driver, height_driver) =
            if let Some(tracker) = uniform.is_none().then(|| self.review(&papers)).flatten() {
                let ref_size = tracker.ref_size;
                let (canvas_size, entries, count, width_driver, height_driver) = tracker.finish();
                (self.w, self.h) = canvas_size;
                (
                    "cropped-matched",
                    Some(ref_size),
                    entries,
                    count,
                    width_driver,
                    height_driver,
                )
            } else {
                if let Some(size) = uniform.or_else(|| self.votes.dominant().map(|(_, size)| size))
                {
                    (self.w, self.h) = size;
                }
                ("paper-matched", None, Vec::new(), 0, None, None)
            };
        if self.w <= 0. || self.h <= 0. {
            return (None, None);
        }
        // A cropped canvas can be much smaller than the source paper. Preserve
        // the margin units used to size it only if both maxima and all ties agree.
        let cropped_margin_scale = width_driver
            .and_then(|d| d.margin_scale)
            .filter(|&scale| height_driver.and_then(|d| d.margin_scale) == Some(scale));
        let dpi = bounded((self.w, self.h), self.dpi, 80_000_000);
        let (width, height) = dimensions((self.w, self.h), dpi);
        let canvas = DocumentCanvas {
            width_points: self.w,
            height_points: self.h,
            width_px: width as usize,
            height_px: height as usize,
        };
        let mut review = json!({
            "originalPapers":papers,
            "appliedPolicy": applied_policy,
            "settled": settled,
            "targetWidthPoints": canvas.width_points,
            "targetHeightPoints": canvas.height_points,
            "entries": named.into_iter().map(|e| json!({
                "pageNumber": e.output.page_number,
                "half": e.output.half.review_label(),
                "axes": e.axes.as_str(),
                "role": e.role.as_str(),
                "widthPoints": e.output.width_points,
                "heightPoints": e.output.height_points,
            })).collect::<Vec<_>>(),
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
        if let Some(scale) = cropped_margin_scale {
            review["croppedMarginScale"] = json!(scale);
        }
        if let Some((rw, rh)) = reference {
            if rw > 0. && rh > 0. {
                review["referenceWidthPoints"] = json!(rw);
                review["referenceHeightPoints"] = json!(rh);
            }
        }
        (
            Some(MatchedCanvas {
                papers,
                canvas,
                cropped_margin_scale,
            }),
            Some(review),
        )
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
/// A page's pixels, or all that a worker needs to draw them without the source.
pub enum PageRaster {
    Pixels(Vec<u8>),
    Slice {
        page_number: u32,
        region: SliceRegion,
        native: Option<NativeSamples>,
    },
}
/// The page's own image samples, to be used before drawing when the page allows it.
pub struct NativeSamples {
    dpi: f64,
    media: bool,
    max_pixels: u64,
}
fn partial_slice_error() -> Box<dyn std::error::Error> {
    Box::new(NativeError::new(
        evb_native_support::NativeErrorCode::DamagedImage,
        "A picture on the page lacks a part of its data",
    ))
}
fn named_page_error(number: u32, error: Box<dyn std::error::Error>) -> NativeError {
    if evb_native_support::job::is_io_failure(error.as_ref()) {
        return NativeError::new(evb_native_support::NativeErrorCode::Io, error.to_string());
    }
    let NativeErrorEnvelope { mut code, message } = NativeErrorEnvelope::from_error(error.as_ref());
    // An I/O envelope from a page decoder (not a tagged host read) is page data.
    if code == evb_native_support::NativeErrorCode::Io {
        code = evb_native_support::NativeErrorCode::DamagedImage;
    }
    let prefix = format!("Page {number}: ");
    if message.starts_with(&prefix) {
        NativeError::new(code, message)
    } else {
        NativeError::new(code, format!("{prefix}{message}"))
    }
}
fn page_raster_error(number: u32, error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
    if evb_native_support::job::is_io_failure(error.as_ref()) {
        error
    } else {
        Box::new(named_page_error(number, error))
    }
}
impl PageRaster {
    pub fn pixels_cancellable(
        self,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<u8>> {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        match self {
            Self::Pixels(bytes) => Ok(bytes),
            Self::Slice {
                page_number,
                region,
                native,
            } => {
                if !region.complete {
                    return Err(page_raster_error(page_number, partial_slice_error()));
                }
                if let Some(native) = native {
                    if let Some(bytes) = ScanSource::open(&region.slice)
                        .and_then(|mut src| {
                            src.raster(1, native.dpi, native.media, native.max_pixels)
                        })
                        .map_err(|error| page_raster_error(page_number, error))?
                    {
                        return Ok(bytes);
                    }
                }
                if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
                }
                region
                    .draw()
                    .map_err(|error| page_raster_error(page_number, error))
            }
        }
    }
}

fn full_page_region(
    picture_bytes: usize,
    slice: std::sync::Arc<Vec<u8>>,
    v: &V,
    size: (f64, f64),
    dpi: u32,
    max_pixels: u64,
) -> Result<SliceRegion> {
    let (w, h) = dimensions(size, dpi);
    if w == 0 || h == 0 || w > EDGE || h > EDGE || w * h > max_pixels {
        return Err("Scan raster exceeds admission limits".into());
    }
    let scale = dpi as f64 / 72.;
    let width = (size.0 * scale).round().max(1.) as u64;
    let height = (size.1 * scale).round().max(1.) as u64;
    if width == 0 || height == 0 || width > EDGE || height > EDGE || width * height > limit("bw") {
        return Err("Invalid scan tile size".into());
    }
    let matrix = affine(|x, y| point(v, width as f64, height as f64, x, y));
    Ok(SliceRegion {
        picture_bytes,
        slice,
        complete: true,
        width: width as u32,
        height: height as u32,
        matrix,
    })
}

pub fn raster(
    source: &mut ScanSource<'_>,
    s: &Sheet,
    number: u32,
    dpi: u32,
    media: bool,
    max_pixels: u64,
) -> Result<PageRaster> {
    let (primary, _) = raster_pair(source, s, number, dpi, media, max_pixels, None)?;
    Ok(primary)
}

/// Cut one single-page slice and reuse it for both the primary render and an
/// optional secondary canonical analysis raster at `secondary_dpi`.
pub fn raster_pair(
    source: &mut ScanSource<'_>,
    s: &Sheet,
    number: u32,
    dpi: u32,
    media: bool,
    max_pixels: u64,
    secondary: Option<(u32, u64)>,
) -> Result<(PageRaster, Option<PageRaster>)> {
    let uncrop = media && s.media.is_some();
    let v = s.view(media);
    let size = physical(v);
    let (w, h) = dimensions(size, dpi);
    if w == 0 || h == 0 || w > EDGE || h > EDGE || w * h > max_pixels {
        return Err("the scanned picture is too large to process".into());
    }
    if let Some((sec_dpi, sec_max)) = secondary {
        let (sw, sh) = dimensions(size, sec_dpi);
        if sw == 0 || sh == 0 || sw > EDGE || sh > EDGE || sw * sh > sec_max {
            return Err("Scan raster exceeds admission limits".into());
        }
    }
    let named = |error: Box<dyn std::error::Error>| page_raster_error(number, error);
    // Analysis of a reduced tonal page uses the desktop renderer's sampling
    // kernel. Native sample extraction remains valuable on the source grid
    // and for aligned bilevel layers.
    let allows_native = source.allows_native_samples();
    let primary_native = (s.binary || dpi as f64 >= s.dpi) && allows_native;
    let picture_bytes = source.picture_bytes();
    let limit = ImageBudget::for_job(picture_bytes).slice_bytes();
    match source.slice_view(number, uncrop, limit) {
        Ok(sliced) => {
            if !sliced.complete {
                return Err(named(partial_slice_error()));
            }
            let shared = std::sync::Arc::new(sliced.bytes);
            let primary_region =
                full_page_region(picture_bytes, shared.clone(), v, size, dpi, max_pixels)
                    .map_err(named)?;
            let primary = PageRaster::Slice {
                page_number: number,
                region: primary_region,
                native: primary_native.then_some(NativeSamples {
                    dpi: dpi as f64,
                    media,
                    max_pixels,
                }),
            };
            let secondary_raster = match secondary {
                Some((sec_dpi, sec_max)) => {
                    let sec_native = (s.binary || sec_dpi as f64 >= s.dpi) && allows_native;
                    let sec_region =
                        full_page_region(picture_bytes, shared, v, size, sec_dpi, sec_max)
                            .map_err(named)?;
                    Some(PageRaster::Slice {
                        page_number: number,
                        region: sec_region,
                        native: sec_native.then_some(NativeSamples {
                            dpi: sec_dpi as f64,
                            media,
                            max_pixels: sec_max,
                        }),
                    })
                }
                None => None,
            };
            Ok((primary, secondary_raster))
        }
        // Do not recover from a host failure by reading a different raster.
        Err(error) if evb_native_support::job::is_io_failure(error.as_ref()) => Err(error),
        // A page too large to cut out may still have samples to read in place.
        Err(error) if primary_native => {
            let Some(primary_bytes) = source
                .raster(number, dpi as f64, media, max_pixels)
                .map_err(named)?
            else {
                return Err(named(error));
            };
            let primary = PageRaster::Pixels(primary_bytes);
            let secondary_raster = match secondary {
                Some((sec_dpi, sec_max)) => {
                    let sec_native = (s.binary || sec_dpi as f64 >= s.dpi) && allows_native;
                    if sec_native {
                        match source
                            .raster(number, sec_dpi as f64, media, sec_max)
                            .map_err(named)?
                        {
                            Some(bytes) => Some(PageRaster::Pixels(bytes)),
                            None => return Err(named(error)),
                        }
                    } else {
                        return Err(named(error));
                    }
                }
                None => None,
            };
            Ok((primary, secondary_raster))
        }
        Err(error) => Err(named(error)),
    }
}

/// One page cut out of the source, and the rectangle of it to draw.
pub struct SliceRegion {
    picture_bytes: usize,
    slice: std::sync::Arc<Vec<u8>>,
    complete: bool,
    width: u32,
    height: u32,
    matrix: [f64; 6],
}

/// Select only the requested source rectangle, preserving the page transform.
pub fn region(
    source: &mut ScanSource<'_>,
    number: u32,
    v: &V,
    (full_width, full_height): (u64, u64),
    (left, top_px, w, h): (u64, u64, u64, u64),
    media: bool,
) -> Result<SliceRegion> {
    if w == 0 || h == 0 || w > EDGE || h > EDGE || w * h > limit("bw") {
        return Err("Invalid scan tile size".into());
    }
    let mut matrix = affine(|x, y| point(v, full_width as f64, full_height as f64, x, y));
    matrix[4] -= left as f64;
    matrix[5] -= top_px as f64;
    let picture_bytes = source.picture_bytes();
    let limit = ImageBudget::for_job(picture_bytes).slice_bytes();
    let sliced = source.slice_view(number, media, limit)?;
    if !sliced.complete {
        return Err(partial_slice_error());
    }
    Ok(SliceRegion {
        picture_bytes,
        slice: std::sync::Arc::new(sliced.bytes),
        complete: true,
        width: w as u32,
        height: h as u32,
        matrix,
    })
}

impl SliceRegion {
    pub fn draw(self) -> Result<Vec<u8>> {
        let Self {
            picture_bytes,
            slice,
            complete: _,
            width,
            height,
            matrix,
        } = self;
        let slice = std::sync::Arc::try_unwrap(slice).unwrap_or_else(|arc| (*arc).clone());
        let mut slice =
            SinglePageSlice::open_with_image_budget(slice, ImageBudget::for_job(picture_bytes))?;
        let mut data = format!("P6\n{width} {height}\n255\n").into_bytes();
        data.try_reserve_exact(width as usize * height as usize * 3)?;
        slice.render_rows(width, height, TileBackground::OpaqueWhite, matrix, |rows| {
            for px in rows.chunks_exact(4) {
                data.extend_from_slice(&px[..3]);
            }
            Ok::<_, NativeError>(())
        })?;
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sheets_resolution_and_options_ignore_other_pages_overrides() {
        let sheet = Sheet::new(
            &json!({"widthPoints":612,"heightPoints":792,
            "mediaWidthPoints":1224,"mediaHeightPoints":1584}),
            true,
        )
        .unwrap();
        for (mode, lossless, media) in [
            ("auto", false, true),
            ("bw", false, false),
            ("grayscale", true, true),
            ("color", false, false),
        ] {
            let record = json!({"recommendedOutputMode":"grayscale","alternateView":media});
            let mut settings = json!({"outputMode":"auto","preserveOriginalQuality":lossless,
                "pageOverrides":{"1":{"outputModeOverride":mode},"2":{"outputModeOverride":"bw"}}});
            let first = sheet.page(0, &settings, &record, false).unwrap();
            for n in 3..=301 {
                settings["pageOverrides"][n.to_string()] = json!({"outputModeOverride":"color"});
            }
            let page = sheet.page(0, &settings, &record, false).unwrap();
            let choice = override_for(&settings, 1);
            let (dpi, _, _) = sheet.resolution(
                physical(sheet.view(media)),
                &settings,
                &record,
                &choice,
                false,
            );
            assert_eq!(f64::from(dpi), page.options.dpi);
            assert_eq!(
                serde_json::to_value(first.options).unwrap(),
                serde_json::to_value(page.options).unwrap()
            );
        }
    }

    #[test]
    fn review_emits_width_and_height_drivers_without_outliers() {
        let output = |page_number, half, width_points, height_points| CroppedOutput {
            uncut: None,
            margin_scale: Some(1.),
            page_number,
            half,
            width_points,
            height_points,
            annotated: (width_points, height_points),
        };
        let key = (0, 0);
        let mut acc = CanvasAccumulator::new(false);
        acc.dpi = 150.0;
        acc.votes.total = 3;
        for output in [
            output(1, CanvasHalf::Full, 400.0, 600.0),
            output(2, CanvasHalf::Left, 440.0, 610.0), // the widest, below 1.2x
            output(3, CanvasHalf::Right, 410.0, 650.0), // the tallest, below 1.2x
        ] {
            acc.cropped_cohorts
                .entry(Some(key))
                .or_default()
                .push(output);
            acc.outputs.push((key, output));
        }
        let (_canvas, review) = acc.finish_with_review(true);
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

    #[test]
    fn retained_leaf_without_a_crop_votes_for_its_paper() {
        let mut page = synthetic_page(0, (500., 700.), None, None);
        page.options.skip_blank_pages = true;
        let mut record = json!({"classification":"single-uncut-page","pagePlanEvidence":{"pageNumber":1,"rotationDegrees":0, "layoutClassification":"single-uncut-page","outputs":{"full":{}}}});
        for (verdict, weight) in [
            (V::Null, 0),
            (json!("unknown"), 0),
            (json!("blank"), 0),
            (json!("kept"), 1),
        ] {
            record["pagePlanEvidence"]["outputs"]["full"]["blankVerdict"] = verdict;
            let classified = classify_page(&page, &record, false, false).unwrap();
            assert_eq!(classified.crop_vote_weight, weight);
            assert!(classified.outputs.is_empty());
        }
    }

    #[test]
    fn edited_geometry_and_content_invalidate_a_cached_blank_vote() {
        use evb_scan_cleanup::{
            LayoutMode, NormalizedRect, NormalizedSplit, NormalizedZonePoint,
            NormalizedZonePolygon, OrthogonalRotation, PictureZone, PictureZoneLayer,
        };
        let mut spread = synthetic_page(0, (1100., 750.), None, None);
        spread.options.layout = LayoutMode::TwoPage;
        spread.options.skip_blank_pages = true;
        let rotation = OrthogonalRotation::None;
        spread.options.automatic_split = Some(NormalizedSplit { x: 0.5, rotation });
        let record = json!({"classification":"two-page-spread", "pagePlanEvidence":{"pageNumber":1,"rotationDegrees":0,
            "layoutClassification":"two-page-spread","automaticSplit":{"xNormalized":0.5,"rotationDegrees":0},
            "outputs":{"left":{"blankVerdict":"kept"},"right":{"blankVerdict":"blank"}}}});
        let votes = |page: &Page| {
            classify_page(page, &record, false, false)
                .unwrap()
                .crop_vote_weight
        };
        assert_eq!(votes(&spread), 1);
        spread.options.manual_split_x = Some(NormalizedSplit { x: 0.42, rotation });
        assert_eq!(votes(&spread), 2);
        spread.options.manual_split_x = None;
        spread.options.automatic_split = Some(NormalizedSplit { x: 0.48, rotation });
        assert_eq!(votes(&spread), 2);
        spread.options.automatic_split = Some(NormalizedSplit { x: 0.5, rotation });
        let polygon = NormalizedZonePolygon {
            rotation,
            points: [(0.6, 0.2), (0.8, 0.2), (0.8, 0.5), (0.6, 0.5)]
                .map(|(x, y)| NormalizedZonePoint { x, y })
                .to_vec(),
        };
        spread.options.manual_zones.fill.push(polygon.clone());
        assert_eq!(votes(&spread), 2);
        spread.options.manual_zones.fill.clear();
        spread.options.manual_zones.picture.push(PictureZone {
            layer: PictureZoneLayer::Painter2,
            polygon,
        });
        assert_eq!(votes(&spread), 2);
        spread.options.manual_zones.picture.clear();
        spread.options.annotation_rects.push(NormalizedRect {
            rotation,
            x: 0.6,
            y: 0.2,
            width: 0.2,
            height: 0.3,
        });
        assert_eq!(votes(&spread), 2);
    }

    #[test]
    fn skipped_half_cannot_outvote_the_books_paper() {
        for skip in [true, false] {
            for blank in ["left", "right"] {
                let mut acc = CanvasAccumulator::new(false);
                for i in 0..3 {
                    let page = synthetic_page(i, (400., 600.), None, None);
                    acc.add(&page, &V::Null, &V::Null);
                }
                let mut spread = synthetic_page(3, (1100., 750.), None, None);
                spread.options.layout = evb_scan_cleanup::LayoutMode::TwoPage;
                spread.options.skip_blank_pages = skip;
                spread.options.automatic_split = Some(evb_scan_cleanup::NormalizedSplit {
                    x: 0.5,
                    rotation: spread.options.rotation,
                });
                let mut record = json!({"classification":"two-page-spread","pagePlanEvidence":{"pageNumber":4,"rotationDegrees":0,
                    "layoutClassification":"two-page-spread","automaticSplit":{"xNormalized":0.5,"rotationDegrees":0},
                    "outputs":{"left":{"blankVerdict":"kept"},"right":{"blankVerdict":"kept"}}}});
                record["pagePlanEvidence"]["outputs"][blank]["blankVerdict"] = json!("blank");
                acc.add(&spread, &record, &V::Null);
                // Three of four votes establish a dominant format. Three of five do not.
                assert_eq!(acc.cropped_votes.total, if skip { 1 } else { 2 });
                let canvas = acc.finish_with_review(true).0.unwrap().canvas;
                assert_eq!(canvas.width_points, if skip { 400. } else { 550. });
            }
        }
    }

    fn synthetic_page(
        index: usize,
        paper: (f64, f64),
        auto_box: Option<(f64, f64, f64, f64)>,
        manual_box: Option<(f64, f64, f64, f64)>,
    ) -> Page {
        use evb_scan_cleanup::{
            CleanupOptions, LayoutMode, ManualContentBoxes, MarginsMm, NormalizedRect,
            OrthogonalRotation,
        };
        let to_box = |(x, y, width, height): (f64, f64, f64, f64)| NormalizedRect {
            rotation: OrthogonalRotation::None,
            x,
            y,
            width,
            height,
        };
        let options = CleanupOptions {
            dpi: 150.0,
            layout: LayoutMode::Single,
            crop_content: true,
            match_page_size: true,
            margins_mm: Some(MarginsMm {
                left_mm: 0.0,
                top_mm: 0.0,
                right_mm: 0.0,
                bottom_mm: 0.0,
            }),
            automatic_content_boxes: ManualContentBoxes {
                full: auto_box.map(to_box),
                left: None,
                right: None,
            },
            manual_content_boxes: ManualContentBoxes {
                full: manual_box.map(to_box),
                left: None,
                right: None,
            },
            ..CleanupOptions::default()
        };
        Page {
            index,
            geometry: PdfPageGeometry {
                x_points: 0.0,
                y_points: 0.0,
                width_points: paper.0,
                height_points: paper.1,
                rotation: 0,
                source_dpi: 150.0,
                user_unit: Some(1.0),
            },
            options,
            alternate: None,
            document_prior: None,
        }
    }

    fn synthetic_record(
        page_number: usize,
        content_box: (f64, f64, f64, f64),
        size_voting_box: Option<(f64, f64, f64, f64)>,
    ) -> V {
        let rect = |(x, y, w, h): (f64, f64, f64, f64)| {
            json!({
                "rotationDegrees": 0,
                "xNormalized": x,
                "yNormalized": y,
                "widthNormalized": w,
                "heightNormalized": h,
            })
        };
        let mut out = json!({ "contentBox": rect(content_box) });
        if let Some(sv) = size_voting_box {
            out["sizeVotingContentBox"] = rect(sv);
        }
        json!({
            "pageNumber": page_number,
            "classification": "single-uncut-page",
            "pagePlanEvidence": {
                "pageNumber": page_number,
                "rotationDegrees": 0,
                "outputs": { "full": out }
            }
        })
    }

    fn leaf(i: usize, width: f64, rows: usize) -> (Page, V) {
        let area = (0.1, 0.15, 0.7, 0.65);
        let mut p = synthetic_page(i, (width, 720.), Some(area), None);
        p.options.margins_mm = Some(evb_scan_cleanup::MarginsMm {
            left_mm: 5.,
            top_mm: 5.,
            right_mm: 5.,
            bottom_mm: 5.,
        });
        p.options.source_cleanup_geometry = Some(
            serde_json::from_value(json!({
                "schemaVersion":1,"rotationDegrees":0,"gridWidthPx":500,
                "gridHeightPx":720,"verticalOwnership":[]
            }))
            .unwrap(),
        );
        let mut r = synthetic_record(i + 1, area, None);
        r["pagePlanEvidence"]["layoutClassification"] = r["classification"].clone();
        let full = &mut r["pagePlanEvidence"]["outputs"]["full"];
        full["paperTurn"] = json!(0.);
        full["printLandmarks"]["bodyRows"] = json!(rows);
        (p, r)
    }

    fn book(mut edit: impl FnMut(&mut Page)) -> MatchedCanvas {
        let mut acc = CanvasAccumulator::new(false);
        for i in 0..10 {
            let (mut p, r) = leaf(i, 600., 20);
            p.geometry.height_points = 800.;
            edit(&mut p);
            acc.add(&p, &r, &json!({"layoutMode":"auto","pageAlignment":"ink"}));
        }
        acc.finish_with_review(true).0.unwrap()
    }

    #[test]
    fn automatic_paper_replaces_only_trimmed_speck_margins_at_the_same_origin() {
        let (mut p, mut record) = leaf(0, 600., 20);
        p.geometry.height_points = 800.;
        record["pagePlanEvidence"]["outputs"]["full"]["trimMarginSpecks"] = json!(true);
        book(|_| {}).place(
            &mut p,
            &record,
            &json!({"layoutMode":"auto","pageAlignment":"ink"}),
        );
        let margins = p.options.margins_mm.unwrap();
        assert!(p.options.crop_content);
        assert_eq!(
            p.options.page_alignment,
            evb_scan_cleanup::PageAlignment::TopLeft
        );
        // The automatic box begins at (10%, 15%) of the 600 × 800 pt sheet.
        assert_eq!(margins.left_mm, 60. * 25.4 / 72.);
        assert_eq!(margins.top_mm, 120. * 25.4 / 72.);
        assert_eq!((margins.right_mm, margins.bottom_mm), (0., 0.));
    }

    #[test]
    fn automatic_paper_accepts_rounding_in_supplied_preview_size() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        let (mut p, r) = leaf(0, 600., 20);
        p.geometry.height_points = 800.;
        let mut plan = book(|_| {});
        let (_, size) = plan.papers[0].as_mut().unwrap();
        *size = (600_f64.next_down(), 800_f64.next_down());
        assert!(plan.fits(&p, &r, &settings));
        for size in [(599.98, 800.), (600., 799.98)] {
            plan.papers[0].as_mut().unwrap().1 = size;
            assert!(!plan.fits(&p, &r, &settings));
        }
    }

    #[test]
    fn foldouts_keep_their_scale_without_widening_the_book() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        let mut acc = CanvasAccumulator::new(false);
        let mut pages = Vec::new();
        for (i, width) in [460., 470., 480., 490., 470., 450., 1500., 460.]
            .into_iter()
            .enumerate()
        {
            let (mut p, mut r) = leaf(i, width, 0);
            if i == 7 {
                p.geometry.height_points = 2100.;
            }
            r["pagePlanEvidence"]["outputs"]["full"]["paperTurn"] = V::Null;
            acc.add(&p, &r, &settings);
            pages.push((p, r));
        }
        let plan = acc.finish_with_review(true).0.unwrap();
        for (mut p, r) in pages {
            plan.place(&mut p, &r, &settings);
            let paper = p.options.original_paper.unwrap_or(plan.canvas);
            if p.index < 6 {
                assert!(paper.width_points < 400. && paper.height_points < 500.);
            } else {
                assert_eq!((paper.width_points, paper.height_points), sheet_size(&p));
            }
        }
    }

    #[test]
    fn only_pages_reduced_to_the_final_canvas_get_a_fit_warning() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        for (turn, later) in [(json!(0.), false), (V::Null, false), (V::Null, true)] {
            let mut acc = CanvasAccumulator::new(false);
            for i in 0..9 {
                let (p, r) = leaf(i, 500., 20);
                acc.add(&p, &r, &settings);
            }
            let (mut p, mut r) = leaf(9, 560., 0);
            let full = &mut r["pagePlanEvidence"]["outputs"]["full"];
            full["contentBox"]["widthNormalized"] = json!(0.88);
            full["paperTurn"] = turn;
            acc.add(&p, &r, &settings);
            if later {
                let (peer, record) = leaf(10, 570., 0);
                acc.add(&peer, &record, &settings);
            }
            let (plan, review) = acc.finish_with_review(true);
            plan.unwrap().place(&mut p, &r, &settings);
            let review = review.unwrap();
            assert_eq!(p.options.original_paper.is_none(), later);
            assert_eq!(review["totalCount"], usize::from(later));
            assert_eq!(review["entries"][0]["role"] == "fitted-to-canvas", later);
        }
    }

    #[test]
    fn automatic_paper_keeps_plate_extent_after_vote_eviction() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        let mut acc = CanvasAccumulator::new(false);
        for i in 0..10 {
            let (mut p, r) = leaf(i, 600., 20);
            p.geometry.height_points = 840.;
            acc.add(&p, &r, &settings);
        }
        let (mut plate, record) = leaf(10, 604., 0);
        plate.geometry.height_points = 845.;
        let mut crop = plate.options.automatic_content_boxes.full.unwrap();
        crop.x = 0.;
        crop.y = 0.;
        crop.width = 0.99;
        crop.height = 0.99;
        plate.options.manual_content_boxes.full = Some(crop);
        plate.options.margins_mm.as_mut().unwrap().left_mm = 10.;
        acc.add(&plate, &record, &settings);
        for i in 0..=MAX_COHORTS {
            let (p, r) = leaf(i + 11, 150. + 5. * i as f64, 0);
            acc.add(&p, &r, &settings);
        }
        let plan = acc.finish_with_review(true).0.unwrap();
        assert!(plan.fits(&plate, &record, &settings));
        plan.place(&mut plate, &record, &settings);
        let paper = plate.options.original_paper.unwrap();
        assert_eq!(paper.width_points, 604. * 0.99 + 15. * 72. / 25.4);
        assert_eq!(paper.height_points, 845. * 0.99 + 10. * 72. / 25.4);
    }

    #[test]
    fn automatic_paper_reassigns_extents_after_rejecting_a_group() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        let mut acc = CanvasAccumulator::new(false);
        let mut pages = Vec::new();
        for i in 0..10 {
            let (mut p, r) = leaf(i, [590., 595., 600.][i.min(2)], if i == 1 { 0 } else { 20 });
            p.geometry.height_points = if i == 1 { 850. } else { 840. };
            if i == 1 {
                let mut b = p.options.automatic_content_boxes.full.unwrap();
                b.x = 0.;
                b.y = 0.;
                b.width = 0.99;
                b.height = 0.99;
                p.options.manual_content_boxes.full = Some(b);
                p.options.margins_mm.as_mut().unwrap().left_mm = 10.;
            }
            acc.add(&p, &r, &settings);
            pages.push((p, r));
        }
        let plan = acc.finish_with_review(true).0.unwrap();
        let stale = book(|p| p.geometry.height_points = 840.);
        assert!(!stale.fits(&pages[1].0, &pages[1].1, &settings));
        for (mut p, r) in pages.into_iter().skip(1) {
            assert!(plan.fits(&p, &r, &settings));
            plan.place(&mut p, &r, &settings);
            let paper = p.options.original_paper.unwrap();
            assert_eq!(paper.width_points, 595. * 0.99 + 15. * 72. / 25.4);
            assert_eq!(paper.height_points, 850. * 0.99 + 10. * 72. / 25.4);
        }
    }

    #[test]
    fn automatic_paper_turns_single_sheets_without_bypassing_processing() {
        use evb_scan_cleanup::OrthogonalRotation::{Clockwise180, Clockwise90};
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        for turn in [Clockwise180, Clockwise90] {
            let (mut p, mut r) = leaf(9, 600., 20);
            p.geometry.height_points = 805.;
            if turn == Clockwise90 {
                std::mem::swap(&mut p.geometry.width_points, &mut p.geometry.height_points);
            }
            p.options.rotation = turn;
            let mut acc = CanvasAccumulator::new(false);
            for i in 0..9 {
                let (mut q, s) = leaf(i, 600., 20);
                q.geometry.height_points = 800.;
                acc.add(&q, &s, &settings);
            }
            assert!(!compatible_sheet(&p, &r, &settings));
            r["pagePlanEvidence"]["rotationDegrees"] = json!(turn.degrees());
            acc.add(&p, &r, &settings);
            let plan = acc.finish_with_review(true).0.unwrap();
            plan.place(&mut p, &r, &settings);
            assert_eq!(p.options.original_paper.unwrap().height_points, 805.);
            assert!(p.options.crop_content);
            assert_eq!(p.options.rotation, turn);
        }
    }

    #[test]
    fn automatic_paper_keeps_corrected_sheets() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        for placement in [false, true] {
            let correct = |p: &mut Page| {
                p.geometry.width_points = 595.;
                p.geometry.height_points = 842.;
                if p.index == 9 {
                    if placement {
                        p.options.placement_overrides.full =
                            Some(evb_scan_cleanup::PageAlignment::TopLeft);
                    } else {
                        p.options.manual_skew_degrees = Some(0.5);
                    }
                }
            };
            let plan = book(correct);
            for i in 0..10 {
                let (mut p, r) = leaf(i, 600., 20);
                correct(&mut p);
                plan.place(&mut p, &r, &settings);
                assert_eq!(
                    p.options
                        .original_paper
                        .map(|c| (c.width_points, c.height_points)),
                    Some((595., 842.))
                );
                assert_eq!(p.options.crop_content, i == 9);
            }
        }
    }

    #[test]
    fn automatic_paper_fits_borders_to_manual_crop() {
        let crop = |p: &mut Page| {
            let mut b = p.options.automatic_content_boxes.full.unwrap();
            b.x = 0.;
            b.y = 0.;
            b.width = 590. / 600.;
            b.height = 790. / 800.;
            p.options.manual_content_boxes.full = Some(b);
        };
        for explicit in [false, true] {
            let edit = |p: &mut Page| {
                if p.index == 9 {
                    crop(p);
                    if explicit {
                        p.options.margins_mm.as_mut().unwrap().left_mm = 10.;
                    }
                }
            };
            let plan = book(edit);
            for i in [0, 9] {
                let (mut p, r) = leaf(i, 600., 20);
                p.geometry.height_points = 800.;
                edit(&mut p);
                plan.place(
                    &mut p,
                    &r,
                    &json!({"layoutMode":"auto","pageAlignment":"ink"}),
                );
                let c = p.options.original_paper.unwrap();
                if explicit {
                    assert!(
                        c.width_points >= 590. + 15. * 72. / 25.4
                            && c.height_points >= 790. + 10. * 72. / 25.4
                    );
                } else if i == 9 {
                    assert!(
                        p.options.cropped_margin_scale.unwrap_or(1.) * 10. * 72. / 25.4 <= 10.0001
                    );
                }
            }
        }
    }

    #[test]
    fn automatic_paper_keeps_single_sheets_without_a_winning_format() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        for count in [1, 2, 3, 12] {
            let mut acc = CanvasAccumulator::new(false);
            let mut pages = Vec::new();
            for i in 0..count {
                let (p, r) = leaf(i, [420., 500., 600.][i % 3], 20);
                acc.add(&p, &r, &settings);
                pages.push((p, r));
            }
            let plan = acc.finish_with_review(true).0.unwrap();
            assert!(plan.papers.iter().all(Option::is_none));
            for (mut p, r) in pages {
                let width = p.geometry.width_points;
                plan.place(&mut p, &r, &settings);
                assert_eq!(
                    p.options
                        .original_paper
                        .map(|c| (c.width_points, c.height_points)),
                    Some((width, 720.))
                );
                assert_eq!(
                    p.options.page_alignment,
                    evb_scan_cleanup::PageAlignment::TopLeft
                );
                assert!(!p.options.crop_content);
            }
        }
    }

    #[test]
    fn automatic_paper_joins_adjacent_cells_without_chaining() {
        let plan = book(|p| {
            p.geometry.width_points = if p.index < 5 { 597. } else { 598. };
            if p.index < 5 {
                p.geometry.height_points = 801.;
            }
        });
        for w in [597., 598., 605.] {
            let (mut p, r) = leaf(0, w, 20);
            p.geometry.height_points = 800.;
            plan.place(
                &mut p,
                &r,
                &json!({"layoutMode":"auto","pageAlignment":"ink"}),
            );
            assert_eq!(
                p.options
                    .original_paper
                    .map(|c| (c.width_points, c.height_points)),
                Some(if w < 605. { (598., 801.) } else { (605., 800.) })
            );
        }
    }

    #[test]
    fn automatic_paper_abstains_on_placeholder_dpi() {
        let plan = book(|p| {
            p.geometry.width_points = 3000.;
            p.geometry.height_points = 4000.;
            p.geometry.source_dpi = 72.;
        });
        assert!(plan.papers.iter().all(Option::is_none));
    }

    #[test]
    fn unknown_paper_turn_keeps_fixed_paper_unturned_without_voting() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        let mut acc = CanvasAccumulator::new(false);
        let (mut p, mut r) = leaf(0, 500., 20);
        r["pagePlanEvidence"]["outputs"]["full"]["paperTurn"] = json!("unknown");
        for _ in 0..4 {
            acc.add(&p, &r, &settings);
        }
        let plan = acc.finish_with_review(true).0.unwrap();
        assert!(plan.papers.iter().all(Option::is_none));
        plan.place(&mut p, &r, &settings);
        assert!(p.options.original_paper.is_some());
        assert_eq!(p.options.automatic_skew_degrees.full, Some(0.));
    }

    #[test]
    fn blocked_turn_retains_paper_without_establishing_a_format() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        let mut acc = CanvasAccumulator::new(false);
        for i in 0..4 {
            let (p, mut r) = leaf(i, 500., 20);
            if i == 3 {
                r["pagePlanEvidence"]["outputs"]["full"]["paperTurn"] = json!("held");
            }
            acc.add(&p, &r, &settings);
        }
        let plan = acc.finish_with_review(true).0.unwrap();
        assert!(plan.papers.iter().all(Option::is_none));
    }

    #[test]
    fn automatic_paper_keeps_two_formats_and_sparse_marks_without_training_on_them() {
        let settings = json!({"layoutMode":"auto","pageAlignment":"ink"});
        for count in [3, 4] {
            let mut acc = CanvasAccumulator::new(false);
            for width in [500., 600.] {
                for i in 0..=count {
                    let (p, mut r) = leaf(i, width, if i == count { 1 } else { 20 });
                    // A safe small turn still establishes the physical format.
                    if i == 0 {
                        r["pagePlanEvidence"]["outputs"]["full"]["paperTurn"] = json!(0.5);
                    }
                    acc.add(&p, &r, &settings);
                }
            }
            let plan = acc.finish_with_review(true).0.unwrap();
            for width in [500., 600.] {
                let (mut p, r) = leaf(count, width, 1);
                plan.place(&mut p, &r, &settings);
                assert_eq!(
                    p.options.automatic_skew_degrees.full,
                    Some(0.),
                    "abstention must hold the retained frame unturned"
                );
                assert_eq!(
                    p.options.original_paper.map(|c| c.width_points),
                    Some(width)
                );
            }
            let (mut p, mut r) = leaf(0, 500., 20);
            plan.place(
                &mut p,
                &r,
                &json!({"layoutMode":"auto","pageAlignment":"top-center"}),
            );
            assert!(p.options.original_paper.is_none());
            let manual = p.options.automatic_content_boxes.full;
            p.options.manual_content_boxes.full = manual;
            plan.place(&mut p, &r, &settings);
            assert_eq!(p.options.original_paper.is_some(), count == 4);
            assert!(p.options.crop_content);
            assert_eq!(
                p.options.manual_content_boxes.full.unwrap().width,
                manual.unwrap().width
            );
            p.options.manual_content_boxes.full = None;
            r["pagePlanEvidence"]["outputs"]["full"]["paperTurn"] = V::Null;
            r["pagePlanEvidence"]["outputs"]["full"]["contentBox"]["widthNormalized"] = json!(0.98);
            plan.place(&mut p, &r, &settings);
            assert_eq!(p.options.original_paper.is_some(), count == 4);
            if count == 4 {
                assert!(p.options.cropped_margin_scale.unwrap() < 0.36);
            }
            assert!(p.options.crop_content);
        }
    }

    #[test]
    fn outlier_with_likely_edge_line_does_not_widen_book_and_keeps_full_crop() {
        let paper = (500.0, 700.0);
        let mut acc = CanvasAccumulator::new(false);
        let mut pages = Vec::new();
        for i in 0..10 {
            let is_edge_outlier = i == 3;
            let content = if is_edge_outlier {
                (0.05, 0.1, 0.85, 0.75) // 425 pt raw box because of left edge line
            } else {
                (0.20, 0.1, 0.60, 0.75) // 300 pt typical content
            };
            let voting = is_edge_outlier.then_some((0.20, 0.1, 0.60, 0.75));
            let page = synthetic_page(i, paper, Some(content), None);
            let record = synthetic_record(i + 1, content, voting);
            acc.add(&page, &record, &V::Null);
            pages.push(page);
        }
        let (matched, review) = acc.finish_with_review(true);
        let matched = matched.expect("expected matched canvas");
        let review = review.expect("expected review");
        assert!((matched.canvas.width_points - 300.0).abs() < 0.01);
        assert!((matched.canvas.height_points - 525.0).abs() < 0.01);
        assert_eq!(review["entries"].as_array().map(Vec::len), Some(0));
        // The outlier's crop box is never trimmed; placement preserves every pixel.
        let kept = pages[3].options.automatic_content_boxes.full.unwrap();
        assert!((kept.x - 0.05).abs() < 1e-6);
        assert!((kept.width - 0.85).abs() < 1e-6);
    }

    #[test]
    fn outlier_with_wide_table_drives_matched_size() {
        let paper = (500.0, 700.0);
        let mut acc = CanvasAccumulator::new(false);
        for i in 0..10 {
            let content = if i == 4 {
                (0.05, 0.1, 0.85, 0.75) // 425 pt real wide table (no excluded surplus)
            } else {
                (0.20, 0.1, 0.60, 0.75) // 300 pt typical
            };
            let page = synthetic_page(i, paper, Some(content), None);
            let record = synthetic_record(i + 1, content, None);
            acc.add(&page, &record, &V::Null);
        }
        let (matched, review) = acc.finish_with_review(true);
        let matched = matched.expect("expected matched canvas");
        let review = review.expect("expected review");
        assert!((matched.canvas.width_points - 425.0).abs() < 0.01);
        assert_eq!(review["widthDriver"]["pageNumber"], 5);
    }

    #[test]
    fn outlier_with_marginal_note_drives_size_without_cutting() {
        let paper = (500.0, 700.0);
        let mut acc = CanvasAccumulator::new(false);
        for i in 0..10 {
            // Page 2 has both a marginal note (x=0.14..0.80 -> 330 pt) and an outer edge line (x=0.04..0.80 -> 380 pt).
            let content = if i == 1 {
                (0.04, 0.1, 0.76, 0.75)
            } else {
                (0.20, 0.1, 0.60, 0.75)
            };
            let voting = (i == 1).then_some((0.14, 0.1, 0.66, 0.75));
            let page = synthetic_page(i, paper, Some(content), None);
            let record = synthetic_record(i + 1, content, voting);
            acc.add(&page, &record, &V::Null);
        }
        let (matched, review) = acc.finish_with_review(true);
        let matched = matched.expect("expected matched canvas");
        let review = review.expect("expected review");
        // Matched width keeps the marginal note (330 pt) while excluding the outer edge line (380 pt).
        assert!((matched.canvas.width_points - 330.0).abs() < 0.01);
        assert_eq!(review["widthDriver"]["pageNumber"], 2);
    }

    #[test]
    fn book_of_two_real_sizes_preserves_both_without_edge_exclusion() {
        let mut acc = CanvasAccumulator::new(false);
        for i in 0..10 {
            let (paper, content) = if i < 5 {
                ((400.0, 600.0), (0.1, 0.1, 0.75, 0.8)) // 300 x 480
            } else {
                ((550.0, 750.0), (0.1, 0.1, 0.80, 0.8)) // 440 x 600
            };
            let page = synthetic_page(i, paper, Some(content), None);
            let record = synthetic_record(i + 1, content, None);
            acc.add(&page, &record, &V::Null);
        }
        let (matched, _review) = acc.finish_with_review(true);
        let matched = matched.expect("expected matched canvas");
        assert!((matched.canvas.width_points - 440.0).abs() < 0.01);
        assert!((matched.canvas.height_points - 600.0).abs() < 0.01);
    }

    #[test]
    fn three_page_book_uses_no_population_exclusion() {
        let paper = (500.0, 700.0);
        // 3 pages with 1 genuinely wider plate: no population exclusion drops it.
        let mut acc = CanvasAccumulator::new(false);
        for (i, w) in [0.60, 0.85, 0.60].into_iter().enumerate() {
            let content = (0.10, 0.10, w, 0.75);
            let page = synthetic_page(i, paper, Some(content), None);
            let record = synthetic_record(i + 1, content, None);
            acc.add(&page, &record, &V::Null);
        }
        let (matched, _) = acc.finish_with_review(true);
        assert!((matched.unwrap().canvas.width_points - 425.0).abs() < 0.01);

        // 3 pages where 1 has likely edge surplus: page-local voting still excludes it.
        let mut acc = CanvasAccumulator::new(false);
        for i in 0..3 {
            let content = if i == 1 {
                (0.05, 0.10, 0.85, 0.75)
            } else {
                (0.20, 0.10, 0.60, 0.75)
            };
            let voting = (i == 1).then_some((0.20, 0.10, 0.60, 0.75));
            let page = synthetic_page(i, paper, Some(content), None);
            let record = synthetic_record(i + 1, content, voting);
            acc.add(&page, &record, &V::Null);
        }
        let (matched, _) = acc.finish_with_review(true);
        assert!((matched.unwrap().canvas.width_points - 300.0).abs() < 0.01);
    }

    #[test]
    fn manual_box_overrides_size_voting_and_missing_record_never_zeros() {
        let paper = (500.0, 700.0);
        let mut acc = CanvasAccumulator::new(false);
        // Page 1: older record without sizeVotingContentBox -> falls back to contentBox (300 pt), never 0.
        let p1 = synthetic_page(0, paper, Some((0.20, 0.10, 0.60, 0.75)), None);
        let r1 = synthetic_record(1, (0.20, 0.10, 0.60, 0.75), None);
        // Page 2: manual box (410 pt) overrides automatic sizeVotingContentBox (300 pt).
        let p2 = synthetic_page(
            1,
            paper,
            Some((0.05, 0.10, 0.85, 0.75)),
            Some((0.08, 0.10, 0.82, 0.75)),
        );
        let r2 = synthetic_record(2, (0.05, 0.10, 0.85, 0.75), Some((0.20, 0.10, 0.60, 0.75)));
        acc.add(&p1, &r1, &V::Null);
        acc.add(&p2, &r2, &V::Null);
        let (matched, _) = acc.finish_with_review(true);
        let matched = matched.unwrap();
        assert!((matched.canvas.width_points - 410.0).abs() < 0.01);
        assert!((p2.options.manual_content_boxes.full.unwrap().width - 0.82).abs() < 1e-6);
    }

    #[test]
    fn partial_slice_refuses_native_sample_shortcut_before_decoding() {
        use std::io::Write;
        // Build a valid 64x64 grayscale scan page whose /Contents array has a
        // valid first member drawing the scan and a cyclic second member.
        let gray = vec![0x80u8; 64 * 64];
        let mut img_stream = format!(
            "<</Type/XObject/Subtype/Image/Width 64/Height 64/BitsPerComponent 8\
             /ColorSpace/DeviceGray/Length {}>>stream\n",
            gray.len()
        )
        .into_bytes();
        img_stream.extend_from_slice(&gray);
        img_stream.extend_from_slice(b"\nendstream");
        let draw = b"q 72 0 0 72 0 0 cm /I Do Q";
        let mut content_stream = format!("<</Length {}>>stream\n", draw.len()).into_bytes();
        content_stream.extend_from_slice(draw);
        content_stream.extend_from_slice(b"\nendstream");
        let objects: Vec<Vec<u8>> = vec![
            b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
            b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
            b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 72 72]/Contents[4 0 R 6 0 R]\
              /Resources<</XObject<</I 5 0 R>>>>>>"
                .to_vec(),
            content_stream,
            img_stream,
            b"[6 0 R]".to_vec(),
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj", i + 1).unwrap();
            pdf.extend_from_slice(obj);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let start = pdf.len();
        write!(pdf, "xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).unwrap();
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        write!(
            pdf,
            "trailer<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n",
            objects.len() + 1
        )
        .unwrap();

        // Display slicing drops the cyclic second member and reports complete = false.
        let mut src = ScanSource::open(&pdf).unwrap();
        let sliced = src.slice_view(1, false, MAX_PDF_BYTES).unwrap();
        assert!(
            !sliced.complete,
            "partial slice must report complete = false"
        );

        // PageRaster::Slice with native shortcut refuses an incomplete slice before decoding samples.
        let raster = PageRaster::Slice {
            page_number: 1,
            region: SliceRegion {
                picture_bytes: src.picture_bytes(),
                slice: std::sync::Arc::new(sliced.bytes),
                complete: sliced.complete,
                width: 64,
                height: 64,
                matrix: [64.0 / 72.0, 0.0, 0.0, -64.0 / 72.0, 0.0, 64.0],
            },
            native: Some(NativeSamples {
                dpi: 64.0,
                media: false,
                max_pixels: 16_000_000,
            }),
        };
        let err = raster.pixels_cancellable(None).unwrap_err();
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(evb_native_support::NativeErrorCode::DamagedImage)
        );
    }
}
