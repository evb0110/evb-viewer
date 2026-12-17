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
fn cell((w, h): Size) -> Cell {
    let step = 1.01_f64.ln();
    (
        (w.ln() / step).round() as i32,
        (h.ln() / step).round() as i32,
    )
}
fn near(a: Cell, b: Cell) -> bool {
    a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1
}
fn dominant_paper(votes: &[(Cell, Size)]) -> Option<(Cell, Size)> {
    let mut cohorts = std::collections::BTreeMap::new();
    for &(key, size) in votes {
        if cohorts.len() >= 64 && !cohorts.contains_key(&key) {
            continue;
        }
        let (n, largest) = cohorts.entry(key).or_insert((0usize, size));
        *n += 1;
        if size.0 * size.1 > largest.0 * largest.1 {
            *largest = size;
        }
    }
    let mut best = None;
    for &key in cohorts.keys() {
        let mut n = 0;
        let mut size = (0., 0.);
        for (&other, &(count, rect)) in &cohorts {
            if near(key, other) {
                n += count;
                if rect.0 * rect.1 > size.0 * size.1 {
                    size = rect;
                }
            }
        }
        if n * 4 >= votes.len() * 3
            && best
                .is_none_or(|(count, _, area, _)| n > count || n == count && size.0 * size.1 > area)
        {
            best = Some((n, key, size.0 * size.1, size));
        }
    }
    best.map(|(_, k, _, s)| (k, s))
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
pub struct CanvasAccumulator {
    w: f64,
    h: f64,
    crops: Vec<(Cell, f64, f64)>,
    votes: Vec<(Cell, Size)>,
    dpi: f64,
}
impl CanvasAccumulator {
    pub fn new() -> Self {
        Self {
            w: 0.,
            h: 0.,
            crops: Vec::new(),
            votes: Vec::new(),
            dpi: 1.,
        }
    }
    pub fn add(&mut self, p: &Page, record: &V) {
        if !p.options.match_page_size || p.options.excluded {
            return;
        }
        let g = p.geometry;
        let unit = g.user_unit.unwrap_or(1.);
        let (mut x, mut y) = (g.width_points * unit, g.height_points * unit);
        let rotation = i64::from(p.options.rotation.degrees());
        if (g.rotation + rotation) % 180 != 0 {
            std::mem::swap(&mut x, &mut y)
        }
        let Ok(layout) = serde_json::to_value(p.options.layout) else {
            return;
        };
        let split = layout == "force-two-page"
            || layout == "keep-left"
            || layout == "keep-right"
            || (layout == "auto"
                && (p.options.manual_split_x.is_some()
                    || record["classification"] == "two-page-spread"));
        let sheet_width = x;
        if split {
            x /= 2.;
        }
        let key = cell((x, y));
        self.votes.push((key, (x, y)));
        if split && layout != "keep-left" && layout != "keep-right" {
            self.votes.push((key, (x, y)));
        }
        if p.options.crop_content {
            let manual = &p.options.manual_content_boxes;
            let automatic = &p.options.automatic_content_boxes;
            let margins = p.options.margins_mm.unwrap_or_default();
            let dx = (margins.left_mm + margins.right_mm) * 72. / 25.4;
            let dy = (margins.top_mm + margins.bottom_mm) * 72. / 25.4;
            let boxes = if split {
                [
                    None,
                    manual.left.or(automatic.left),
                    manual.right.or(automatic.right),
                ]
            } else {
                [manual.full.or(automatic.full), None, None]
            };
            let scale = placement_scale(sheet_width.max(y), g.source_dpi);
            for b in boxes.into_iter().flatten() {
                if b.rotation == p.options.rotation {
                    self.crops.push((
                        key,
                        sheet_width * b.width + dx * scale,
                        y * b.height + dy * scale,
                    ));
                }
            }
        }
        if x * y > self.w * self.h {
            (self.w, self.h) = (x, y);
        }
        self.dpi = self.dpi.max(p.options.dpi);
    }
    pub fn finish(mut self) -> Option<DocumentCanvas> {
        let paper = dominant_paper(&self.votes);
        if !self.crops.is_empty() {
            let mut target = (0_f64, 0_f64);
            if let Some((key, _)) = paper {
                for &(k, x, y) in &self.crops {
                    if near(k, key) {
                        target.0 = target.0.max(x);
                        target.1 = target.1.max(y);
                    }
                }
            }
            (self.w, self.h) = target;
            for (k, x, y) in self.crops {
                if target.0 > 0.
                    && paper.is_some_and(|(key, _)| !near(k, key))
                    && (x >= 1.2 * target.0 || y >= 1.2 * target.1)
                {
                    continue;
                }
                self.w = self.w.max(x);
                self.h = self.h.max(y);
            }
        } else if let Some((_, size)) = paper {
            (self.w, self.h) = size;
        }
        if self.w <= 0. || self.h <= 0. {
            return None;
        }
        let dpi = bounded((self.w, self.h), self.dpi, 80_000_000);
        let (width, height) = dimensions((self.w, self.h), dpi);
        Some(DocumentCanvas {
            width_points: self.w,
            height_points: self.h,
            width_px: width as usize,
            height_px: height as usize,
        })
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
    region(source, number, v, (width, height), (0, 0, width, height))
}

/// Render only the requested source rectangle, preserving the page transform.
pub fn region(
    source: &ScanSource<'_>,
    number: u32,
    v: &V,
    (full_width, full_height): (u64, u64),
    (left, top_px, w, h): (u64, u64, u64, u64),
) -> Result<Vec<u8>> {
    if w == 0 || h == 0 || w > EDGE || h > EDGE || w * h > limit("bw") {
        return Err("Invalid scan tile size".into());
    }
    let mut slice =
        SinglePageSlice::open(source.slice(number, MAX_PDF_BYTES)?).map_err(|e| e.to_string())?;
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
