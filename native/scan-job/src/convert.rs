use crate::{
    detect, export, policy::*, source::*, ConvertOptions, PreviewStage, Report, Result, Summary,
    WINDOW,
};
use evb_native_support::job::Host;
use evb_pdf_page_ops::ScanSource;
use evb_scan_cleanup::{
    ink_consistency::PageInkConsistencyContext,
    io::{png, raster::decode_image_bytes},
    job::{self, Page, Rasters},
    protocol::manifest_v3::DocumentCanvas,
};
use serde_json::{json, Value as V};
use std::collections::BTreeSet;
use std::io::Write;

fn trusted_mask(
    source: &mut ScanSource<'_>,
    s: &Sheet,
    p: &Page,
    settings: &V,
) -> Result<Option<(Vec<u8>, usize)>> {
    use evb_scan_cleanup::OutputMode;
    let page = override_for(settings, p.index + 1);
    let mode = page["outputModeOverride"]
        .as_str()
        .or(settings["outputMode"].as_str());
    let v = &s.view;
    let same = |k: &str, x: f64| {
        v[k].as_f64()
            .is_some_and(|value| (value - x).abs() <= 0.001)
    };
    let (w, h) = (num(&v["widthPoints"]), num(&v["heightPoints"]));
    if !s.binary
        || s.background.is_none()
        || p.options.excluded
        || !matches!(mode, Some("auto" | "bw"))
        || !matches!(p.options.output_mode, OutputMode::Bw | OutputMode::Mixed)
        || p.options.thickness != 0
        || settings["autoDewarp"] == true
        || p.options.rotation.degrees() != 0
        || ["picture", "fill"].iter().any(|k| {
            page["manualZones"][k]
                .as_array()
                .is_some_and(|zones| !zones.is_empty())
        })
        || v["allImagesPageAligned"] != true
        || num(&v["rotation"]) != 0.
        || num(&v["xPoints"]) != 0.
        || num(&v["yPoints"]) != 0.
        || !same("mediaXPoints", 0.)
        || !same("mediaYPoints", 0.)
        || !same("mediaWidthPoints", w)
        || !same("mediaHeightPoints", h)
        || (!v["cropWidthPoints"].is_null()
            && (!same("cropXPoints", 0.)
                || !same("cropYPoints", 0.)
                || !same("cropWidthPoints", w)
                || !same("cropHeightPoints", h)))
        || !same("dominantImageWidthPoints", w)
        || !same("dominantImageHeightPoints", h)
        || num(&v["dominantImageWidthPx"]) <= 0.
        || num(&v["dominantImageHeightPx"]) <= 0.
    {
        return Ok(None);
    }
    source.layer(p.index as u32 + 1, true, physical(v))
}
struct Conversion<'a, 'b, H> {
    host: &'a H,
    source: ScanSource<'b>,
    sheets: Vec<Sheet>,
    options: &'a ConvertOptions,
    records: Vec<V>,
    canvas: Option<DocumentCanvas>,
}
impl<H: Host> Conversion<'_, '_, H> {
    fn process(
        &mut self,
        p: &Page,
        ink: Option<PageInkConsistencyContext>,
        offset: usize,
    ) -> Result<V> {
        let index = p.index;
        let n = index + 1;
        let key = format!("page-{n}");
        if let Some(bytes) = self.host.scratch(&key)? {
            return Ok(serde_json::from_slice(&bytes)?);
        }
        let s = &self.sheets[index];
        let settings = &self.options.settings;
        let media = self.records[index]["alternateView"] == true;
        let view = s.view(media);
        let mut receipt = json!({"outputs":[],"excluded":p.options.excluded});
        if !p.options.excluded || self.options.preview.is_some() {
            let a = analysis(physical(view), s.dpi);
            let input = raster(
                &mut self.source,
                s,
                n as u32,
                p.options.dpi as u32,
                media,
                p.options.max_pixels,
            )?;
            let preview = self.options.preview.is_some();
            if preview && self.options.preview_stage == Some(PreviewStage::Raw) {
                let raw = decode_image_bytes(&input, ANALYSIS, EDGE as u32)?;
                let bytes = png::encode_rgb(&raw.rgb)?;
                let mut file = self.host.create("output")?;
                file.write_all(&bytes)?;
                file.flush()?;
                return Ok(json!({
                    "pageNumber": n,
                    "totalPages": self.sheets.len(),
                    "rawWidthPx": raw.rgb.width(),
                    "rawHeightPx": raw.rgb.height(),
                    "rawLength": bytes.len(),
                    "outputs": [],
                }));
            }
            let canonical = if p.options.dpi != a as f64 {
                Some(raster(&mut self.source, s, n as u32, a, media, ANALYSIS)?)
            } else {
                None
            };
            let mask = trusted_mask(&mut self.source, s, p, settings)?;
            let layers = match mask {
                Some((mask, _)) => self
                    .source
                    .layer(n as u32, false, physical(view))?
                    .map(|(background, _)| (mask, background)),
                None => None,
            };
            let rasters = Rasters {
                input: &input,
                analysis: Some(canonical.as_deref().unwrap_or(&input)),
                mask: layers.as_ref().map(|l| l.0.as_slice()),
                background: layers.as_ref().map(|l| l.1.as_slice()),
            };
            let (page, mut outputs) = job::render(
                p,
                rasters,
                Some(a as f64),
                self.canvas,
                ink,
                if preview {
                    job::Destination::Preview
                } else {
                    job::Destination::Pdf
                },
            )?;
            receipt["layout"] = page["layoutClassification"].clone();
            receipt["blank"] = page["blankOutputsSkipped"].clone();
            if preview {
                let detail = &self.options.review.as_ref().unwrap_or(&V::Null)["detail"];
                if !detail.is_null() && !whole_page_detail(p, detail) {
                    for base in &mut outputs {
                        let half = base.metadata["half"]
                            .as_str()
                            .ok_or("Missing preview half")?;
                        let Some(viewport) = detail["viewports"].get(half) else {
                            continue;
                        };
                        let dpi = requested(
                            s.dpi.max(p.options.dpi),
                            base.metadata["outputMode"] == "bw",
                            s.detected,
                        );
                        if let Some(tile) =
                            job::detail(p, base, &input, viewport, dpi, |geometry| {
                                let r = &geometry.source_crop;
                                region(
                                    &self.source,
                                    n as u32,
                                    view,
                                    (
                                        geometry.full_source_width_px as u64,
                                        geometry.full_source_height_px as u64,
                                    ),
                                    (
                                        r.x_px as u64,
                                        r.y_px as u64,
                                        r.width_px as u64,
                                        r.height_px as u64,
                                    ),
                                    media && s.media.is_some(),
                                )
                            })?
                        {
                            *base = tile;
                        }
                    }
                }
                let raw = decode_image_bytes(&input, ANALYSIS, EDGE as u32)?;
                let mut file = self.host.create("output")?;
                let raw_len = if self.options.preview_stage == Some(PreviewStage::Cleaned) {
                    0
                } else {
                    let bytes = png::encode_rgb(&raw.rgb)?;
                    file.write_all(&bytes)?;
                    bytes.len()
                };
                let mut descriptors = vec![];
                for output in outputs {
                    let data = output.planes.get("path").ok_or("Missing preview image")?;
                    file.write_all(data)?;
                    descriptors.push(json!({"length":data.len(),"metadata":output.metadata}));
                }
                file.flush()?;
                return Ok(
                    json!({"pageNumber":n,"totalPages":self.sheets.len(),"rawWidthPx":raw.rgb.width(),"rawHeightPx":raw.rgb.height(),"rawLength":raw_len,"pageMetadata":page,"outputs":descriptors}),
                );
            }
            if settings["readingOrder"] == "rtl" {
                outputs.reverse();
            }
            let mut leaves = vec![];
            for (ordinal, o) in outputs.into_iter().enumerate() {
                let m = &o.metadata;
                let keep = export::preserved(
                    s,
                    settings,
                    n,
                    &page,
                    m,
                    &self.records[index]["pagePlanEvidence"],
                );
                let mut leaf = json!({"half":m["half"],"rotationDegrees":m["rotationDegrees"],"deskewSkipped":m["skewApplied"]!=true,"cropSkipped":settings["crop"]==true&&m["contentBox"].is_null(),"mode":m["outputMode"],"renderDpi":m["renderDpi"]});
                if self.options.diagnostics == Some(true) {
                    let representation = if keep {
                        "preserved-compact-source"
                    } else if o.planes.contains_key("bilevelPath") {
                        "bilevel"
                    } else if o.planes.contains_key("backgroundPath") {
                        "mixed"
                    } else {
                        m["outputMode"].as_str().unwrap_or("image")
                    };
                    let mut sizes = json!({});
                    for (name, data) in &o.planes {
                        let role = match *name {
                            "path" => "composite",
                            "bilevelPath" => "bilevel",
                            "backgroundPath" => "background",
                            "foregroundMaskPath" => "foregroundMask",
                            "foregroundAlphaPath" => "foregroundAlpha",
                            _ => continue,
                        };
                        sizes[role] = json!(data.len());
                    }
                    let mut geometry = json!({"dewarped": !m["dewarpMapping"].is_null()});
                    for key in [
                        "canvasHeightPx",
                        "canvasWidthPx",
                        "cropRect",
                        "dewarpMapping",
                        "foldClipLeftPx",
                        "foldClipRightPx",
                        "forwardTransform",
                        "inputHeightPx",
                        "inputWidthPx",
                        "intrinsicRasterHeightPx",
                        "intrinsicRasterWidthPx",
                        "matchedCanvasContentHeightPx",
                        "matchedCanvasContentWidthPx",
                        "matchedCanvasIntrinsicOverflowLeftPx",
                        "matchedCanvasIntrinsicOverflowRightPx",
                        "matchedCanvasIntrinsicOverflowTopPx",
                        "outputHeightPx",
                        "outputWidthPx",
                        "pdfImagePlacement",
                        "placementOffsetXPx",
                        "placementOffsetYPx",
                        "sourceRegion",
                    ] {
                        if let Some(value) = m.get(key) {
                            geometry[key] = value.clone();
                        }
                    }
                    let reason = keep.then_some(if m["outputMode"] == "mixed" {
                        "auto-mixed-trusted-mrc-tone-preserved"
                    } else {
                        "auto-color-compact-layered-no-raster-change"
                    });
                    leaf["diagnostics"] = json!({
                        "sourcePageNumber": n, "semanticMode": m["outputMode"],
                        "representation": representation, "preservationReason": reason,
                        "sourceDpi": s.dpi, "sourceBackgroundDpi": s.background,
                        "renderDpi": p.options.dpi, "illuminationNormalized": m["illuminationNormalized"] == true,
                        "textToneApplied": m["textToneDiagnostics"]["applied"] == true,
                        "binarizationMode": m["binarizationMode"], "half": m["half"],
                        "rotationDegrees": m["rotationDegrees"], "excluded": false, "blank": false,
                        "renderGeometry": geometry, "streamBytes": sizes,
                    });
                }
                let output_number = (offset + ordinal + 1) as u32;
                if !keep
                    && self
                        .options
                        .diagnostic_mask_pages
                        .as_ref()
                        .is_some_and(|pages| pages.contains(&output_number))
                {
                    if let Some(mask) = ["bilevelPath", "foregroundMaskPath", "path"]
                        .iter()
                        .find_map(|key| o.planes.get(key).filter(|bytes| bytes.starts_with(b"P4")))
                    {
                        self.host
                            .checkpoint(&format!("mask-{output_number}.pbm"), mask)?;
                    }
                }
                leaf["warnings"] = m["warnings"].clone();
                leaf["warningEvents"] = m["warningEvents"].clone();
                if keep {
                    let placement = &m["sourcePdfPlacement"];
                    leaf["split"] = export::split(index, &m["rotationDegrees"], placement)?;
                    leaf["overlay"] = export::link(index, placement);
                } else {
                    let (pdf, size) = export::write(&o, self.host.workers())?;
                    leaf["overlay"] = export::overlay(index, view, s.annotated, m, &size)?;
                    let file = format!("leaf-{n}-{ordinal}.pdf");
                    self.host.checkpoint(&file, &pdf)?;
                    leaf["file"] = json!(file);
                }
                leaves.push(leaf);
            }
            receipt["outputs"] = V::Array(leaves);
        }
        self.host.checkpoint(&key, &serde_json::to_vec(&receipt)?)?;
        Ok(receipt)
    }
    fn assemble(&self, leaves: &[V], summary: &mut Summary, stamp: &str) -> Result<Vec<u8>> {
        if leaves.is_empty() {
            return Err("Scan cleanup produced no output pages".into());
        }
        let mut parts = vec![];
        let mut overlays = vec![];
        let mut omitted = BTreeSet::new();
        let all_preserved = leaves.iter().all(|l| l.get("split").is_some());
        let mut split_pages: Vec<V> = vec![];
        let push_split = |split_pages: &mut Vec<V>, split: &V| -> Result<()> {
            if let Some(previous) = split_pages
                .last_mut()
                .filter(|v| v["sourcePageIndex"] == split["sourcePageIndex"])
            {
                previous["outputs"]
                    .as_array_mut()
                    .ok_or("Missing split leaves")?
                    .push(split["outputs"][0].clone());
            } else {
                split_pages.push(split.clone());
            }
            Ok(())
        };
        let flush_split = |split_pages: &mut Vec<V>,
                           parts: &mut Vec<Vec<u8>>,
                           summary: &mut Summary|
         -> Result<()> {
            if split_pages.is_empty() {
                return Ok(());
            }
            let (pdf, report) = self.source.split(&serde_json::to_vec(
                &json!({"catalog":"assembly","pages": split_pages}),
            )?)?;
            if serde_json::from_slice::<V>(&report)?["accessibilityTagsRemoved"] == true {
                summary.accessibility_tags_removed = Some(true);
            }
            parts.push(pdf);
            split_pages.clear();
            Ok(())
        };
        for (idx, leaf) in leaves.iter().enumerate() {
            if let Some(split) = leaf.get("split") {
                push_split(&mut split_pages, split)?;
                if all_preserved {
                    continue;
                }
            } else {
                flush_split(&mut split_pages, &mut parts, summary)?;
                parts.push(
                    self.host
                        .scratch(
                            leaf["file"]
                                .as_str()
                                .ok_or("Missing page checkpoint name")?,
                        )?
                        .ok_or("Missing scan output checkpoint")?,
                );
            }
            let mut overlay = leaf["overlay"].clone();
            overlay["outputPageIndex"] = json!(idx);
            if overlay["unmappedGeometry"] == true {
                omitted.insert(num(&overlay["sourcePageIndex"]) as u32 + 1);
            }
            overlays.push(overlay);
        }
        if all_preserved {
            let (pdf, report) = self.source.split(&serde_json::to_vec(
                &json!({"pages":split_pages,"provenanceStampHex":stamp}),
            )?)?;
            summary.accessibility_tags_removed =
                (serde_json::from_slice::<V>(&report)?["accessibilityTagsRemoved"] == true)
                    .then_some(true);
            return Ok(pdf);
        }
        flush_split(&mut split_pages, &mut parts, summary)?;
        let combined = if parts.len() == 1 {
            parts.remove(0)
        } else {
            ScanSource::join(&parts)?
        };
        drop(parts);
        let (output, report) = self.source.overlay(
            &combined,
            &serde_json::to_vec(&json!({"pages":overlays,"provenanceStampHex":stamp}))?,
        )?;
        let report: V = if report.is_empty() {
            V::Null
        } else {
            serde_json::from_slice(&report)?
        };
        if report["accessibilityTagsRemoved"] == true {
            summary.accessibility_tags_removed = Some(true);
        }
        for n in report["textOmittedSourcePages"]
            .as_array()
            .into_iter()
            .flatten()
        {
            omitted.insert(num(n) as u32);
        }
        if !omitted.is_empty() {
            let visibility: V = serde_json::from_slice(
                &self
                    .source
                    .visibility(&omitted.into_iter().collect::<Vec<_>>())?,
            )?;
            let pages: Vec<_> = visibility["pages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| {
                    p["evbOcrLayer"] == true || p["paintedText"] == true || p["hiddenText"] == true
                })
                .map(|p| num(&p["pageNumber"]) as u32)
                .collect();
            if !pages.is_empty() {
                summary.source_text_omission = Some(
                    json!({"count":pages.len(),"pages":pages.iter().take(20).collect::<Vec<_>>()}),
                );
            }
        }
        Ok(output)
    }
}

fn whole_page_detail(p: &Page, detail: &V) -> bool {
    detail["outputMode"] == "mixed"
        || !p.options.manual_zones.fill.is_empty()
        || !p.options.manual_zones.picture.is_empty()
}

fn load_record(
    host: &impl Host,
    options: &ConvertOptions,
    review: &V,
    count: u32,
    n: u32,
) -> Result<V> {
    let index = n as usize - 1;
    let key = n.to_string();
    let mut record = if options.detection == Some(true) {
        detect::read(host, count, index)?
    } else {
        V::Null
    };
    if options.preview == Some(n) && !review["documentPrior"].is_null() {
        record["documentPrior"] = review["documentPrior"].clone();
    }
    if let Some(view) = review["sourcePageMetadataByPage"].get(&key) {
        record["alternateView"] = json!(view["renderBox"] == "mediabox");
        if record["sourcePageMetadata"].is_null() && view.is_object() {
            record["sourcePageMetadata"] = view.clone();
        }
    }
    for (src, dst) in [
        ("layoutByPage", "classification"),
        ("documentPriorByPage", "documentPrior"),
        ("pagePlanEvidenceByPage", "pagePlanEvidence"),
        ("outputModeRecommendations", "recommendedOutputMode"),
        (
            "softAlphaForegroundRecommendations",
            "softAlphaForegroundRecommendation",
        ),
        ("placementAnchorsByPage", "placementAnchors"),
    ] {
        if let Some(v) = review[src].get(&key) {
            record[dst] = v.clone();
        }
    }
    Ok(record)
}

fn supplied_summary(review: &V) -> Result<Option<crate::anchors::PlacementAnchorSummary>> {
    let raw = &review["placementAnchorSummary"];
    if raw.is_null() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_value(raw.clone())?))
}

fn calibrate_only(host: &impl Host, options: &ConvertOptions) -> Result<Report> {
    if options.detection != Some(true) {
        return Err("Scan calibration requires detection records".into());
    }
    let count = detect::record_count(host)?;
    let review = options.review.as_ref().unwrap_or(&V::Null);
    let page = match options.pages.as_deref() {
        None => None,
        Some([n]) if *n >= 1 && *n <= count => Some(*n),
        _ => return Err("Invalid scan calibration page selection".into()),
    };
    let summary = match supplied_summary(review)? {
        Some(summary) if page.is_some() => summary,
        _ => crate::anchors::calibrate(&options.settings, |visit| {
            for n in 1..=count {
                let record = load_record(host, options, review, count, n)?;
                visit(n, &record, None)?;
            }
            Ok(())
        })?,
    };
    let placement_anchors = match page {
        Some(n) => {
            let record = load_record(host, options, review, count, n)?;
            Some(V::Object(crate::anchors::resolve_sheet(
                &summary,
                &options.settings,
                n,
                &record,
                None,
            )))
        }
        None => None,
    };
    Ok(Report {
        page_count: count,
        placement_anchor_summary: Some(serde_json::to_value(&summary)?),
        placement_anchors,
        ..Default::default()
    })
}

pub fn convert(host: &impl Host, options: &ConvertOptions) -> Result<Report> {
    if options.calibrate == Some(true) {
        return calibrate_only(host, options);
    }
    let mut source = ScanSource::snapshot(host)?;
    let count = source.page_count();
    if options.pages.is_some() && options.range.is_some() {
        return Err("Specify one scan page selection".into());
    }
    let numbers = if let Some(n) = options.preview {
        vec![n]
    } else if let Some([first, last]) = options.range {
        if first == 0 || first > last || last > count {
            return Err("Invalid scan page range".into());
        }
        (first..=last).collect()
    } else {
        options
            .pages
            .clone()
            .unwrap_or_else(|| (1..=count).collect())
    };
    if numbers.is_empty()
        || numbers.iter().any(|n| *n == 0 || *n > count)
        || numbers.windows(2).any(|w| w[0] >= w[1])
    {
        return Err("Invalid scan page selection".into());
    }
    let total = numbers.len() as u32;
    host.progress(0, total)?;
    let sheets = inspect(&mut source)?;
    let review = options.review.as_ref().unwrap_or(&V::Null);
    let anchor_summary = if crate::anchors::uses_ink_alignment(&options.settings) {
        match supplied_summary(review)? {
            Some(summary) => Some(summary),
            None => Some(crate::anchors::calibrate(&options.settings, |visit| {
                for n in 1..=count {
                    let index = n as usize - 1;
                    let record = load_record(host, options, review, count, n)?;
                    let fallback = sheets[index].view(record["alternateView"] == true);
                    visit(n, &record, Some(fallback))?;
                }
                Ok(())
            })?),
        }
    } else {
        None
    };
    let selected: BTreeSet<u32> = numbers.iter().copied().collect();
    let match_page_size = options.settings["matchPageSize"] == true;
    let mut records = vec![V::Null; count as usize];
    let mut pages = Vec::with_capacity(numbers.len());
    let mut canvas_acc = CanvasAccumulator::new();
    for n in 1..=count {
        let keep = selected.contains(&n);
        if !keep && !match_page_size {
            continue;
        }
        let index = n as usize - 1;
        let s = &sheets[index];
        let mut record = load_record(host, options, review, count, n)?;
        if keep {
            if let Some(summary) = &anchor_summary {
                let fallback = s.view(record["alternateView"] == true);
                crate::anchors::apply_sheet(
                    summary,
                    &options.settings,
                    n,
                    &mut record,
                    Some(fallback),
                );
            }
            if options.preview.is_none()
                && total == count
                && options.settings["outputMode"] == "auto"
                && !s.complete
                && options.settings["preserveOriginalQuality"] != true
            {
                return Err(format!("Page {n} has incomplete source raster inventory").into());
            }
        }
        let page = s.page(index, &options.settings, &record, false)?;
        canvas_acc.add(&page, &record);
        if keep {
            records[index] = record;
            pages.push(page);
        }
    }
    let is_detail_preview = options.preview.is_some() && !review["detail"].is_null();
    let review_settled = review["layoutDetectionComplete"]
        .as_bool()
        .unwrap_or(options.detection == Some(true));
    let (mut canvas, matched_size_review) = canvas_acc.finish_with_review(review_settled);
    let preview_matched_size_review = if options.preview.is_some() && !is_detail_preview {
        matched_size_review
    } else {
        None
    };
    if options.preview.is_some() {
        let mut page = pages.remove(0);
        let s = &sheets[page.index];
        let size = physical(s.view(records[page.index]["alternateView"] == true));
        let display = 150_f64.min(s.dpi);
        let desired = match page.options.output_mode {
            evb_scan_cleanup::OutputMode::Grayscale | evb_scan_cleanup::OutputMode::Color => {
                display
            }
            _ => s.dpi.min(display * 2.).floor().max(display),
        };
        let detail = !review["detail"].is_null() && whole_page_detail(&page, &review["detail"]);
        let mut dpi = bounded(
            size,
            options.preview_dpi.map(f64::from).unwrap_or(desired),
            4_000_000,
        );
        if detail {
            let requested = page.options.requested_render_dpi.unwrap_or(s.dpi);
            let margins = page.options.margins_mm.unwrap_or_default();
            let (mut w, mut h) = size;
            if page.options.rotation.degrees() % 180 != 0 {
                std::mem::swap(&mut w, &mut h);
            }
            w += (margins.left_mm + margins.right_mm) * 72. / 25.4;
            h += (margins.top_mm + margins.bottom_mm) * 72. / 25.4;
            if let Some(c) = canvas {
                w = w.max(c.width_points);
                h = h.max(c.height_points);
            }
            dpi = dpi.max(bounded((w, h), requested, 3_920_000));
        }
        page.options.dpi = f64::from(dpi);
        page.options.requested_render_dpi = Some(page.options.dpi);
        if let Some(c) = &mut canvas {
            let size = (c.width_points, c.height_points);
            let (w, h) = dimensions(
                size,
                bounded(
                    size,
                    if detail { f64::from(dpi) } else { display },
                    4_000_000,
                ),
            );
            c.width_px = w as usize;
            c.height_px = h as usize;
        }
        pages = vec![page];
    }
    let mut conversion = Conversion {
        host,
        source,
        sheets,
        records,
        canvas,
        options,
    };
    let mut summary = Summary {
        input_pages: total,
        ..Default::default()
    };
    let mut leaves = vec![];
    let mut mappings = vec![];
    let mut per_page_stream_sizes = vec![];
    let mut warnings = crate::warnings::Warnings::default();
    let mut done = 0;
    for window in pages.chunks(WINDOW) {
        let lossless =
            options.settings["preserveOriginalQuality"] == true && options.preview.is_none();
        let plans = if lossless {
            job::analyze(
                host,
                window,
                canvas,
                |p, _| {
                    raster(
                        &mut conversion.source,
                        &conversion.sheets[p.index],
                        p.index as u32 + 1,
                        p.options.dpi as u32,
                        conversion.records[p.index]["alternateView"] == true,
                        ANALYSIS,
                    )
                },
                |c| Ok(host.progress(done + c as u32, total)?),
            )?
        } else {
            vec![]
        };
        let raw_only =
            options.preview.is_some() && options.preview_stage == Some(PreviewStage::Raw);
        let mut samples = vec![];
        for p in window {
            let sample = if !lossless
                && !raw_only
                && p.options.output_mode == evb_scan_cleanup::OutputMode::Bw
                && p.options.thickness == 0
            {
                match trusted_mask(
                    &mut conversion.source,
                    &conversion.sheets[p.index],
                    p,
                    &options.settings,
                )? {
                    Some((mask, width)) => job::sample(&p.options, &mask, width)?,
                    None => None,
                }
            } else {
                None
            };
            samples.push(sample);
        }
        for (position, (p, ink)) in window.iter().zip(job::calibrate(&samples)).enumerate() {
            let receipt = if lossless {
                let plan = &plans[position];
                let mut outputs = vec![];
                for out in plan["outputs"].as_array().into_iter().flatten() {
                    let placement = &out["pdfPlacement"];
                    let mut leaf = json!({
                        "half": out["half"],
                        "rotationDegrees": plan["rotationDegrees"],
                        "split": export::split(p.index, &plan["rotationDegrees"], placement)?,
                        "overlay": export::link(p.index, placement),
                        "lossless": true,
                        "scaledRaster": placement["contentScaled"] == true && conversion.sheets[p.index].detected,
                        "warningEvents": placement["warningEvents"],
                    });
                    if options.diagnostics == Some(true) {
                        let sheet = &conversion.sheets[p.index];
                        leaf["diagnostics"] = json!({
                            "sourcePageNumber": p.index + 1,
                            "semanticMode": "color",
                            "representation": "source-preserved",
                            "preservationReason": "source-preserved",
                            "sourceDpi": sheet.dpi,
                            "sourceBackgroundDpi": sheet.background,
                            "renderDpi": sheet.dpi,
                            "illuminationNormalized": false,
                            "textToneApplied": false,
                            "binarizationMode": V::Null,
                            "half": out["half"],
                            "rotationDegrees": plan["rotationDegrees"],
                            "excluded": false,
                            "blank": false,
                            "renderGeometry": {},
                            "streamBytes": {},
                        });
                    }
                    outputs.push(leaf);
                }
                if options.settings["readingOrder"] == "rtl" {
                    outputs.reverse();
                }
                json!({"layout":plan["layoutClassification"],"excluded":p.options.excluded,"outputs":outputs})
            } else {
                conversion.process(p, ink, leaves.len())?
            };
            if options.preview.is_some() {
                host.progress(1, 1)?;
                return Ok(Report {
                    page_count: count,
                    preview: Some(receipt),
                    matched_size_review: preview_matched_size_review,
                    ..Default::default()
                });
            }
            let excluded = receipt["excluded"] == true;
            summary.excluded_pages += u32::from(excluded);
            summary.blank_pages_skipped += num(&receipt["blank"]) as u32;
            summary.spreads_split += u32::from(receipt["layout"] == "two-page-spread");
            summary.offcuts_discarded += u32::from(receipt["layout"] == "page-with-offcut");
            let outputs = receipt["outputs"].as_array().ok_or("Invalid checkpoint")?;
            if outputs.is_empty() {
                mappings.push(json!({"sourcePage":p.index+1,"half":"full","excluded":excluded,"blank":!excluded,"outputOrdinal":null,"rotationDegrees":p.options.rotation}));
            }
            for leaf in outputs {
                summary.deskew_skipped += u32::from(leaf["deskewSkipped"] == true);
                summary.crop_skipped += u32::from(leaf["cropSkipped"] == true);
                warnings.record(&mut summary, p.index + 1, leaf)?;
                if let Some(d) = leaf.get("diagnostics") {
                    let mut row = d.clone();
                    row["outputPageNumber"] = json!(leaves.len() + 1);
                    row["outputOrdinal"] = json!(leaves.len() + 1);
                    per_page_stream_sizes.push(row);
                }
                leaves.push(leaf.clone());
                mappings.push(json!({"sourcePage":p.index+1,"half":leaf["half"],"excluded":false,"blank":false,"outputOrdinal":leaves.len(),"rotationDegrees":leaf["rotationDegrees"]}));
            }
            done += 1;
            host.progress(done, total)?;
        }
    }
    warnings.finish(&mut summary);
    summary.output_pages = leaves.len() as u32;
    let (stamp, digest) =
        crate::stamp::build(host, options, &pages, &conversion.records, &mappings)?;
    drop(pages);
    conversion.records.clear();
    conversion.records.shrink_to_fit();
    let pdf = conversion.assemble(&leaves, &mut summary, &stamp)?;
    let source_bytes = host.input_len(0)?;
    let settings = &options.settings;
    if total == count
        && settings["outputMode"] == "auto"
        && settings["preserveOriginalQuality"] != true
        && settings["pageOverrideDefaults"]["outputModeOverride"].is_null()
        && settings["pageOverrides"]
            .as_object()
            .is_none_or(|m| m.values().all(|v| v["outputModeOverride"].is_null()))
        && conversion
            .sheets
            .iter()
            .filter(|s| s.binary && s.background.is_some())
            .count()
            * 2
            >= count as usize
    {
        let budget = source_bytes
            .saturating_mul(5)
            .div_ceil(2)
            .max(source_bytes.saturating_add(8 * 1024 * 1024));
        if pdf.len() as u64 > budget {
            return Err(format!("Automatic scan cleanup refused to publish a compact layered source that expanded from {source_bytes} to {} bytes (budget {budget} bytes)",pdf.len()).into());
        }
    }
    if ScanSource::open(&pdf)?.page_count() != summary.output_pages {
        return Err("Scan PDF page count mismatch".into());
    }
    host.progress(done, total)?;
    let mut file = host.create("output")?;
    file.write_all(&pdf)?;
    file.flush()?;
    Ok(Report {
        page_count: count,
        summary: Some(summary),
        resolved_plan_sha256: Some(digest),
        output_mappings: mappings,
        per_page_stream_sizes,
        ..Default::default()
    })
}
