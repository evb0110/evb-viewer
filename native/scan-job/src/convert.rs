use crate::{
    detect, export, policy::*, source::*, ConvertOptions, PreviewStage, Report, Result, Summary,
    WINDOW,
};
use evb_native_support::{
    batch::{decoded_batch_budget, run_ordered_stream, BatchOutput, BatchStep},
    job::Host,
    page_error, NativeError,
};
use evb_pdf_page_ops::ScanSource;
use evb_scan_cleanup::{
    domain::source_geometry::SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
    ink_consistency::PageInkConsistencyContext,
    io::{png, raster::decode_image_bytes},
    job::{self, sendable, Page, Rasters},
    protocol::manifest_v3::DocumentCanvas,
    LayoutMode,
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
        || !matches!(
            p.options.output_mode,
            OutputMode::Auto | OutputMode::Bw | OutputMode::Mixed
        )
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

struct PageRasters {
    analysis_dpi: u32,
    input: PageRaster,
    canonical: Option<PageRaster>,
    layers: Option<(Vec<u8>, Vec<u8>)>,
}

struct PreparedPage<'a> {
    page: &'a Page,
    sheet: &'a Sheet,
    view: &'a V,
    record: &'a V,
    rasters: PageRasters,
    ink: Option<PageInkConsistencyContext>,
}

struct RenderedPageOutput {
    page_pos: usize,
    key: String,
    receipt: V,
    leaf_files: Vec<(String, Vec<u8>)>,
    diagnostic_masks: Vec<(usize, Vec<u8>)>,
}

struct ReadyPageOutput {
    page_pos: usize,
    key: String,
    receipt: V,
}

type TrustedMask = Option<(Vec<u8>, usize)>;

fn page_working_set_bytes(width_px: u64, height_px: u64, dewarp: bool) -> u64 {
    let mut weight = width_px
        .saturating_mul(height_px)
        .saturating_mul(8)
        .max(24 * 1024 * 1024);
    if dewarp {
        weight = weight.saturating_mul(2);
    }
    weight
}

fn fetch_page_rasters(
    source: &mut ScanSource<'_>,
    s: &Sheet,
    p: &Page,
    settings: &V,
    media: bool,
    cached_mask: Option<TrustedMask>,
) -> Result<PageRasters> {
    let n = (p.index + 1) as u32;
    let view = s.view(media);
    let analysis_dpi = analysis(physical(view), s.dpi);
    let secondary = (p.options.dpi != analysis_dpi as f64).then_some((analysis_dpi, ANALYSIS));
    let (input, canonical) = raster_pair(
        source,
        s,
        n,
        p.options.dpi as u32,
        media,
        p.options.max_pixels,
        secondary,
    )?;
    let mask = match cached_mask {
        Some(already) => already,
        None => trusted_mask(source, s, p, settings)?,
    };
    let layers = match mask {
        Some((mask, _)) => source
            .layer(n, false, physical(view))?
            .map(|(background, _)| (mask, background)),
        None => None,
    };
    Ok(PageRasters {
        analysis_dpi,
        input,
        canonical,
        layers,
    })
}

const ANNOTATED_DEWARP_SKIPPED_WARNING: &str =
    "Page flattening was skipped to keep this page's annotations";
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn append_warning(metadata: &mut V, message: &str) {
    match metadata.get_mut("warnings") {
        Some(V::Array(warnings)) => warnings.push(json!(message)),
        _ => metadata["warnings"] = json!([message]),
    }
}

/// Renders one page and, when automatic page flattening reshaped a page that
/// carries annotations, re-renders that page without flattening and attaches a
/// per-page warning so annotations stay placed while the rest of the file can
/// still be flattened.
#[allow(clippy::too_many_arguments)]
fn render_page_for_annotations(
    page: &Page,
    annotated: bool,
    rasters: &Rasters<'_>,
    analysis_dpi: Option<f64>,
    canvas: Option<DocumentCanvas>,
    ink: Option<PageInkConsistencyContext>,
    destination: job::Destination,
    is_canceled: &std::sync::atomic::AtomicBool,
) -> Result<(V, Vec<evb_scan_cleanup::job::Output>, Option<Page>)> {
    let borrowed = || Rasters {
        input: rasters.input,
        analysis: rasters.analysis,
        mask: rasters.mask,
        background: rasters.background,
    };
    let (meta, outputs) = job::render_cancellable(
        page,
        borrowed(),
        analysis_dpi,
        canvas,
        ink,
        destination,
        is_canceled,
    )?;
    if annotated
        && page.options.experimental.auto_dewarp
        && outputs
            .iter()
            .any(|output| !output.metadata["dewarpMapping"].is_null())
    {
        drop((meta, outputs));
        let mut options = page.options.clone();
        options.experimental.auto_dewarp = false;
        let flat = Page {
            index: page.index,
            geometry: page.geometry,
            options,
            alternate: page.alternate.clone(),
            document_prior: page.document_prior,
        };
        let (meta, outputs) = job::render_cancellable(
            &flat,
            borrowed(),
            analysis_dpi,
            canvas,
            ink,
            destination,
            is_canceled,
        )?;
        return Ok((meta, outputs, Some(flat)));
    }
    Ok((meta, outputs, None))
}
/// Whether the user chose to leave one half of the sheet out. Every other cut is
/// automatic or keeps both halves, so it may lose no comment.
fn keeps_one_half(layout: &LayoutMode) -> bool {
    matches!(layout, LayoutMode::KeepLeft | LayoutMode::KeepRight)
}
fn render_and_export_page(
    page_pos: usize,
    work: PreparedPage<'_>,
    options: &ConvertOptions,
    canvas: Option<DocumentCanvas>,
    export_workers: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> std::result::Result<RenderedPageOutput, NativeError> {
    let PreparedPage {
        page: p,
        sheet: s,
        view,
        record,
        rasters:
            PageRasters {
                analysis_dpi,
                input,
                canonical,
                layers,
            },
        ink,
    } = work;
    let index = p.index;
    let n = index + 1;
    let on_page = |error| page_error(n, error);
    let key = format!("page-{n}");
    let settings = &options.settings;
    let input = input.pixels_cancellable(cancel).map_err(on_page)?;
    let canonical = canonical
        .map(|r| r.pixels_cancellable(cancel))
        .transpose()
        .map_err(on_page)?;
    let rasters = Rasters {
        input: &input,
        analysis: Some(canonical.as_deref().unwrap_or(&input)),
        mask: layers.as_ref().map(|l| l.0.as_slice()),
        background: layers.as_ref().map(|l| l.1.as_slice()),
    };
    let (page, mut outputs, effective_page) = render_page_for_annotations(
        p,
        s.annotated,
        &rasters,
        Some(analysis_dpi as f64),
        canvas,
        ink,
        job::Destination::Pdf,
        cancel.unwrap_or(&RUNNING),
    )
    .map_err(on_page)?;
    // Release full-resolution source rasters immediately before PDF encoding.
    drop(input);
    drop(canonical);
    drop(layers);

    let mut receipt = json!({
        "outputs": [],
        "excluded": p.options.excluded,
        "layout": page["layoutClassification"],
        "blank": page["blankOutputsSkipped"],
    });
    if settings["readingOrder"] == "rtl" {
        outputs.reverse();
    }
    let sole_output = outputs.len() == 1 && !keeps_one_half(&p.options.layout);
    let mut leaves = Vec::with_capacity(outputs.len());
    let mut leaf_files = Vec::new();
    let mut diagnostic_masks = Vec::new();
    let want_diagnostic_masks = options.diagnostic_mask_pages.is_some();
    for (ordinal, o) in outputs.into_iter().enumerate() {
        let m = &o.metadata;
        let keep = export::preserved(s, settings, n, &page, m, &record["pagePlanEvidence"]);
        let mut leaf = json!({
            "half": m["half"],
            "rotationDegrees": m["rotationDegrees"],
            "deskewSkipped": m["skewApplied"] != true,
            "cropSkipped": settings["crop"] == true && m["contentBox"].is_null(),
            "mode": m["outputMode"],
            "renderDpi": m["renderDpi"],
        });
        if options.diagnostics == Some(true) {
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
            for gkey in [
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
                if let Some(value) = m.get(gkey) {
                    geometry[gkey] = value.clone();
                }
            }
            let reason = keep.then_some(if m["outputMode"] == "mixed" {
                "auto-mixed-trusted-mrc-tone-preserved"
            } else {
                "auto-color-compact-layered-no-raster-change"
            });
            leaf["diagnostics"] = json!({
                "sourcePageNumber": n,
                "semanticMode": m["outputMode"],
                "representation": representation,
                "preservationReason": reason,
                "sourceDpi": s.dpi,
                "sourceBackgroundDpi": s.background,
                "renderDpi": p.options.dpi,
                "illuminationNormalized": m["illuminationNormalized"] == true,
                "textToneApplied": m["textToneDiagnostics"]["applied"] == true,
                "binarizationMode": m["binarizationMode"],
                "half": m["half"],
                "rotationDegrees": m["rotationDegrees"],
                "excluded": false,
                "blank": false,
                "renderGeometry": geometry,
                "streamBytes": sizes,
            });
        }
        if !keep && want_diagnostic_masks {
            if let Some(mask) = ["bilevelPath", "foregroundMaskPath", "path"]
                .iter()
                .find_map(|k| o.planes.get(k).filter(|bytes| bytes.starts_with(b"P4")))
            {
                diagnostic_masks.push((ordinal, mask.clone()));
            }
        }
        leaf["warnings"] = m["warnings"].clone();
        if ordinal == 0 && effective_page.is_some() {
            leaf["flatteningSkipped"] = json!(true);
            append_warning(&mut leaf, ANNOTATED_DEWARP_SKIPPED_WARNING);
        }
        leaf["warningEvents"] = m["warningEvents"].clone();
        if keep {
            let placement = &m["sourcePdfPlacement"];
            leaf["split"] = export::split(index, &m["half"], &m["rotationDegrees"], placement)
                .map_err(on_page)?;
            leaf["overlay"] = export::link(index, placement);
        } else {
            if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(sendable(
                    std::io::Error::from(std::io::ErrorKind::Interrupted).into(),
                ));
            }
            let (pdf, size) = export::write(&o, export_workers).map_err(on_page)?;
            leaf["overlay"] =
                export::overlay(index, view, s.annotated, m, &size).map_err(on_page)?;
            if sole_output && !leaf["overlay"]["sourceRegion"].is_null() {
                leaf["overlay"]["sourceRegion"]["soleOutput"] = json!(true);
            }
            let file = format!("leaf-{n}-{ordinal}.pdf");
            leaf["file"] = json!(file);
            leaf_files.push((file, pdf));
        }
        leaves.push(leaf);
    }
    receipt["outputs"] = V::Array(leaves);
    Ok(RenderedPageOutput {
        page_pos,
        key,
        receipt,
        leaf_files,
        diagnostic_masks,
    })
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
    fn preview(
        &mut self,
        p: &Page,
        ink: Option<PageInkConsistencyContext>,
        cached_mask: Option<TrustedMask>,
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
        let cancel = self.host.cancel_flag();
        let cancel_ref = cancel.as_deref();
        if self.options.preview_stage == Some(PreviewStage::Raw) {
            let input = raster(
                &mut self.source,
                s,
                n as u32,
                p.options.dpi as u32,
                media,
                p.options.max_pixels,
            )?
            .pixels_cancellable(cancel_ref)?;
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
        let PageRasters {
            analysis_dpi,
            input,
            canonical,
            layers,
        } = fetch_page_rasters(&mut self.source, s, p, settings, media, cached_mask)?;
        let input = input.pixels_cancellable(cancel_ref)?;
        let canonical = canonical
            .map(|r| r.pixels_cancellable(cancel_ref))
            .transpose()?;
        let rasters = Rasters {
            input: &input,
            analysis: Some(canonical.as_deref().unwrap_or(&input)),
            mask: layers.as_ref().map(|l| l.0.as_slice()),
            background: layers.as_ref().map(|l| l.1.as_slice()),
        };
        let (page, mut outputs, effective_page) = render_page_for_annotations(
            p,
            s.annotated,
            &rasters,
            Some(analysis_dpi as f64),
            self.canvas,
            ink,
            job::Destination::Preview,
            cancel_ref.unwrap_or(&RUNNING),
        )?;
        let p = effective_page.as_ref().unwrap_or(p);
        drop(canonical);
        drop(layers);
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
                if let Some(tile) = job::detail(p, base, &input, viewport, dpi, |geometry| {
                    let r = &geometry.source_crop;
                    region(
                        &mut self.source,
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
                    )?
                    .draw()
                })? {
                    *base = tile;
                }
            }
        }
        if let Some(first) = outputs.first_mut().filter(|_| effective_page.is_some()) {
            append_warning(&mut first.metadata, ANNOTATED_DEWARP_SKIPPED_WARNING);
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
        Ok(
            json!({"pageNumber":n,"totalPages":self.sheets.len(),"rawWidthPx":raw.rgb.width(),"rawHeightPx":raw.rgb.height(),"rawLength":raw_len,"pageMetadata":page,"outputs":descriptors}),
        )
    }
    fn assemble_to_scratch(
        &self,
        leaves: &[V],
        summary: &mut Summary,
        stamp: &str,
        output_name: &str,
    ) -> Result<()> {
        if leaves.is_empty() {
            return Err("Scan cleanup produced no output pages".into());
        }
        let mut part_names: Vec<String> = vec![];
        let mut temp_files: Vec<String> = vec![];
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
        let cleanup_temps = |temps: &[String]| {
            for name in temps {
                let _ = self.host.remove(name);
            }
        };
        let flush_split = |split_pages: &mut Vec<V>,
                           part_names: &mut Vec<String>,
                           temp_files: &mut Vec<String>,
                           summary: &mut Summary|
         -> Result<()> {
            if split_pages.is_empty() {
                return Ok(());
            }
            let name = format!("split-{}.pdf", temp_files.len());
            temp_files.push(name.clone());
            let report = self.source.split_to_scratch(
                self.host,
                &serde_json::to_vec(&json!({"catalog":"assembly","pages": split_pages}))?,
                &name,
            )?;
            if serde_json::from_slice::<V>(&report)?["accessibilityTagsRemoved"] == true {
                summary.accessibility_tags_removed = Some(true);
            }
            part_names.push(name);
            split_pages.clear();
            Ok(())
        };
        let build = (|| -> Result<Vec<u8>> {
            for (idx, leaf) in leaves.iter().enumerate() {
                if let Some(split) = leaf.get("split") {
                    push_split(&mut split_pages, split)?;
                    if all_preserved {
                        continue;
                    }
                } else {
                    flush_split(&mut split_pages, &mut part_names, &mut temp_files, summary)?;
                    let file = leaf["file"]
                        .as_str()
                        .ok_or("Missing page checkpoint name")?;
                    if self.host.scratch_len(file)?.is_none() {
                        return Err("Missing scan output checkpoint".into());
                    }
                    part_names.push(file.to_owned());
                }
                let mut overlay = leaf["overlay"].clone();
                overlay["outputPageIndex"] = json!(idx);
                if overlay["unmappedGeometry"] == true {
                    omitted.insert(num(&overlay["sourcePageIndex"]) as u32 + 1);
                }
                overlays.push(overlay);
            }
            if all_preserved {
                let report = self.source.split_to_scratch(
                    self.host,
                    &serde_json::to_vec(&json!({"pages":split_pages,"provenanceStampHex":stamp}))?,
                    output_name,
                )?;
                summary.accessibility_tags_removed =
                    (serde_json::from_slice::<V>(&report)?["accessibilityTagsRemoved"] == true)
                        .then_some(true);
                return Ok(Vec::new());
            }
            flush_split(&mut split_pages, &mut part_names, &mut temp_files, summary)?;
            let combined_name = if part_names.len() == 1 {
                part_names[0].clone()
            } else {
                let name = "assembled.pdf".to_string();
                temp_files.push(name.clone());
                ScanSource::join_scratch(self.host, &part_names, &name)?;
                name
            };
            self.source.overlay_scratch(
                self.host,
                &combined_name,
                &serde_json::to_vec(&json!({"pages":overlays,"provenanceStampHex":stamp}))?,
                output_name,
            )
        })();
        cleanup_temps(&temp_files);
        let report = build?;
        if all_preserved {
            return Ok(());
        }
        let report: V = if report.is_empty() {
            V::Null
        } else {
            serde_json::from_slice(&report)?
        };
        if report["accessibilityTagsRemoved"] == true {
            summary.accessibility_tags_removed = Some(true);
        }
        summary.omitted_attachments = serde_json::from_value(report["omittedAttachments"].clone())?;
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
                    p["evbOcrLayer"] == true
                        || p["paintedText"] == true
                        || p["hiddenText"] == true
                        || p["uncertain"].is_string()
                })
                .map(|p| num(&p["pageNumber"]) as u32)
                .collect();
            if !pages.is_empty() {
                summary.source_text_omission = Some(
                    json!({"count":pages.len(),"pages":pages.iter().take(20).collect::<Vec<_>>()}),
                );
            }
        }
        Ok(())
    }
}

/// The source pages, out of `kept`, with an annotation that the output pages
/// made from it do not show in full.
fn annotations_outside_crop(
    sheets: &[Sheet],
    alternate_views: &[bool],
    kept: impl Iterator<Item = usize>,
    leaves: &[V],
    host: &impl Host,
    staged_output: &str,
) -> Result<Option<V>> {
    let annotated: Vec<_> = kept
        .filter(|&index| {
            !sheets[index].annotations.is_empty() || !sheets[index].hidden_answers.is_empty()
        })
        .collect();
    if annotated.is_empty() {
        return Ok(None);
    }
    let views = ScanSource::scratch_outline(host, staged_output)?;
    let page_box = |view: &V| {
        let [x, y, w, h] =
            ["xPoints", "yPoints", "widthPoints", "heightPoints"].map(|key| num(&view[key]));
        [x, y, x + w, y + h]
    };
    let mut by_source = std::collections::HashMap::<usize, Vec<(&V, [f64; 4])>>::new();
    for (leaf, view) in leaves.iter().zip(&views) {
        // An annotation may touch the edge by less than a rendered pixel.
        let [x1, y1, x2, y2] = page_box(view);
        let shown = [x1 - 1., y1 - 1., x2 + 1., y2 + 1.];
        by_source
            .entry(num(&leaf["overlay"]["sourcePageIndex"]) as usize)
            .or_default()
            .push((leaf, shown));
    }
    let mut pages = Vec::new();
    for index in annotated {
        let view =
            page_box(sheets[index].view(alternate_views.get(index).copied().unwrap_or(false)));
        let outputs = by_source.get(&index).map(Vec::as_slice).unwrap_or_default();
        let outside = sheets[index].annotations.iter().any(|rect| {
            // Off the source page it was never visible.
            let Some(rect) = overlap(*rect, view) else {
                return false;
            };
            let mut uncovered = vec![rect];
            for (leaf, page) in outputs {
                if let Some(shown) = shown_rect(leaf, rect, *page) {
                    uncovered = uncovered
                        .into_iter()
                        .flat_map(|piece| subtract_rect(piece, shown))
                        .collect();
                    if uncovered.is_empty() {
                        break;
                    }
                }
            }
            !uncovered.is_empty()
        });
        let lost_answer = sheets[index].hidden_answers.iter().any(|rect| {
            if *rect == [0.; 4] {
                return outputs.is_empty()
                    || (outputs.len() == 1 && outputs[0].0["half"] != "full");
            }
            !outputs
                .iter()
                .any(|(leaf, page)| shown_rect(leaf, *rect, *page).is_some())
        });
        if outside || lost_answer {
            pages.push(index + 1);
        }
    }
    Ok((!pages.is_empty())
        .then(|| json!({"count":pages.len(),"pages":pages.iter().take(20).collect::<Vec<_>>()})))
}

/// The source-space sub-rectangle of `rect` that one output shows on `page`.
fn shown_rect(leaf: &V, rect: [f64; 4], page: [f64; 4]) -> Option<[f64; 4]> {
    let overlay = &leaf["overlay"];
    let array_matrix = |matrix: &V| -> [f64; 6] { std::array::from_fn(|i| num(&matrix[i])) };
    let sized = |r: &V| {
        let [x, y, w, h] = ["x", "y", "width", "height"].map(|key| num(&r[key]));
        [x, y, x + w, y + h]
    };
    let pad = |r: [f64; 4], p: f64| [r[0] - p, r[1] - p, r[2] + p, r[3] + p];
    let mut cur = rect;
    // Matched-size or padded lossless leaves clip paint and annotations to
    // `sourceClipRect` even when `half == "full"`.
    let clip = &leaf["split"]["outputs"][0]["sourceClipRect"];
    if !clip.is_null() {
        cur = overlap(cur, pad(sized(clip), 1.))?;
    }
    // A half shows only its own side of the cut: raster leaves store it in
    // `overlay["sourceRegion"]`, while lossless kept-half leaves store it in
    // `split["keptRegion"]` (which already applies source and cleanup rotation).
    if leaf["half"] != "full" {
        let region = if !overlay["sourceRegion"].is_null() {
            &overlay["sourceRegion"]
        } else {
            &leaf["split"]["keptRegion"]
        };
        if !region.is_null() {
            let rm = array_matrix(&region["matrix"]);
            let scale = rm[0].hypot(rm[1]).max(rm[2].hypot(rm[3])).max(1.);
            cur = clip_source_rect(cur, rm, pad(sized(&region["rect"]), scale))?;
        }
    }
    // Lossless split leaves keep unrotated PDF user space for MediaBox, CropBox,
    // sourceClipRect and annotation rects (applying page rotation via /Rotate),
    // and transform paint and annotations by split `contentTransform` (or
    // identity). Raster leaves map source user space directly into the rendered
    // (already rotated) page box via `overlay["matrix"]`.
    let matrix = if let Some(split) = leaf.get("split") {
        let t = &split["outputs"][0]["contentTransform"];
        let scale = t["scale"].as_f64().unwrap_or(1.);
        [
            scale,
            0.,
            0.,
            scale,
            num(&t["translateX"]),
            num(&t["translateY"]),
        ]
    } else {
        array_matrix(&overlay["matrix"])
    };
    clip_source_rect(cur, matrix, page)
}

/// Source-space sub-rectangle of `cur` guaranteed to map inside `dst` under `m`.
fn clip_source_rect(cur: [f64; 4], m: [f64; 6], dst: [f64; 4]) -> Option<[f64; 4]> {
    let all_in = [(0, 1), (2, 1), (2, 3), (0, 3)]
        .into_iter()
        .all(|(ix, iy)| {
            let (x, y) = (cur[ix], cur[iy]);
            let (tx, ty) = (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
            (dst[0]..=dst[2]).contains(&tx) && (dst[1]..=dst[3]).contains(&ty)
        });
    if all_in {
        return Some(cur);
    }
    let axis = |c: f64, k: f64, klo: f64, khi: f64, off: f64, lo: f64, hi: f64| {
        let (a, b) = (k * klo, k * khi);
        let (smin, smax) = (a.min(b), a.max(b));
        if c > 1e-9 {
            Some(((lo - off - smin) / c, (hi - off - smax) / c))
        } else if c < -1e-9 {
            Some(((hi - off - smax) / c, (lo - off - smin) / c))
        } else {
            None
        }
    };
    let ((x1, x2), (y1, y2)) = if m[0].abs() >= m[1].abs() {
        (
            axis(m[0], m[2], cur[1], cur[3], m[4], dst[0], dst[2])?,
            axis(m[3], m[1], cur[0], cur[2], m[5], dst[1], dst[3])?,
        )
    } else {
        (
            axis(m[1], m[3], cur[1], cur[3], m[5], dst[1], dst[3])?,
            axis(m[2], m[0], cur[0], cur[2], m[4], dst[0], dst[2])?,
        )
    };
    overlap(cur, [x1, y1, x2, y2])
}

fn subtract_rect(a: [f64; 4], b: [f64; 4]) -> Vec<[f64; 4]> {
    let Some(k) = overlap(a, b) else {
        return vec![a];
    };
    [
        [a[0], a[1], k[0], a[3]],
        [k[2], a[1], a[2], a[3]],
        [k[0], a[1], k[2], k[1]],
        [k[0], k[3], k[2], a[3]],
    ]
    .into_iter()
    .filter(|r| r[2] - r[0] > 1e-3 && r[3] - r[1] > 1e-3)
    .collect()
}

fn overlap(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let shared = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (shared[2] > shared[0] && shared[3] > shared[1]).then_some(shared)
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
    // Android continues a paused run with its stored records, also after an
    // update. A page measured by an older version counts as not measured.
    let outdated = |plan: &V| {
        let version = &plan["sourceCleanupGeometry"]["schemaVersion"];
        !version.is_null() && *version != SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION
    };
    if outdated(&record["pagePlanEvidence"])
        || outdated(&record["alternateViewProposal"]["pagePlanEvidence"])
    {
        record = V::Null;
    }
    // Earlier detection records could carry an automatically widened view
    // as the sole plan. Recompute the cropped page unless explicitly accepted.
    if record["alternateView"] == true
        && review["sourcePageMetadataByPage"][&key]["renderBox"] != "mediabox"
    {
        record = V::Null;
    }
    if let Some(view) = review["sourcePageMetadataByPage"].get(&key) {
        if view["renderBox"] == "mediabox" && record["alternateViewProposal"].is_object() {
            record = record["alternateViewProposal"].take();
        }
        record["alternateView"] = json!(view["renderBox"] == "mediabox");
        if record["sourcePageMetadata"].is_null() && view.is_object() {
            record["sourcePageMetadata"] = view.clone();
        }
    }
    if options.preview == Some(n) && !review["documentPrior"].is_null() {
        record["documentPrior"] = review["documentPrior"].clone();
    }
    if outdated(&review["pagePlanEvidenceByPage"][&key]) {
        return Ok(record);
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

/// The matched page size of a finished detection. The caller vouches that it was
/// measured on these records under these settings. A preview sets its own pixels.
fn supplied_canvas(review: &V) -> Option<MatchedCanvas> {
    let positive = |key: &str| {
        review["matchedPageSize"][key]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.)
    };
    if review["layoutDetectionComplete"] != true {
        return None;
    }
    let plan = MatchedCanvas {
        canvas: DocumentCanvas {
            width_points: positive("widthPoints")?,
            height_points: positive("heightPoints")?,
            width_px: 0,
            height_px: 0,
        },
        papers: match review["matchedPageSize"].get("originalPapers") {
            Some(value) => serde_json::from_value(value.clone()).ok()?,
            None => Default::default(),
        },
        cropped_margin_scale: positive("croppedMarginScale"),
    };
    plan.papers
        .iter()
        .flatten()
        .all(|&(_, (w, h))| w.is_finite() && h.is_finite() && w > 0. && h > 0.)
        .then_some(plan)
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
                if record["inspectionError"].is_null() {
                    visit(n, &record, None)?;
                }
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
    // Preview returns physical halves. The panel already has the stored decision
    // and arranges them without fetching a different page's record.
    let mut resolved;
    let options = if options.preview.is_none()
        && options.settings["readingOrder"] == "auto"
        && options.detection == Some(true)
    {
        resolved = options.clone();
        let count = detect::record_count(host)?;
        let rtl = count > 0 && detect::read(host, count, 0)?["bookReadingOrder"] == "rtl";
        resolved.settings["readingOrder"] = json!(if rtl { "rtl" } else { "ltr" });
        &resolved
    } else {
        options
    };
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
    let lossless = options.settings["preserveOriginalQuality"] == true && options.preview.is_none();
    let included_total = if options.preview.is_some() {
        total
    } else {
        numbers
            .iter()
            .filter(|&&n| override_for(&options.settings, n as usize)["excluded"] != true)
            .count() as u32
    };
    if options.preview.is_some() {
        host.progress(0, total)?;
    } else if lossless {
        host.progress_detail(0, total, Some("analyzing"), None)?;
    } else {
        host.progress_detail(0, included_total, Some("converting"), None)?;
    }
    let mut sheets = match options.preview {
        Some(number) => inspect_one(&mut source, number)?,
        None => inspect(&mut source)?,
    };
    let review = options.review.as_ref().unwrap_or(&V::Null);
    let raw_only = options.preview.is_some() && options.preview_stage == Some(PreviewStage::Raw);
    // The original of one page depends on no other page. What the document
    // decides together (anchors, matched size) shapes a cleaned page, and the
    // resolution of a detail.
    let own_page_only = raw_only && review["detail"].is_null();
    let anchor_summary = if !own_page_only && crate::anchors::uses_ink_alignment(&options.settings)
    {
        match supplied_summary(review)? {
            Some(summary) => Some(summary),
            None => Some(crate::anchors::calibrate(&options.settings, |visit| {
                for n in 1..=count {
                    let index = n as usize - 1;
                    let record = load_record(host, options, review, count, n)?;
                    if sheets[index].inspection_error.is_some()
                        || !record["inspectionError"].is_null()
                    {
                        continue;
                    }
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
    let match_page_size = !own_page_only && options.settings["matchPageSize"] == true;
    // A preview need not measure the document again for a size its caller knows.
    let mut supplied_canvas = (match_page_size && options.preview.is_some())
        .then(|| supplied_canvas(review))
        .flatten();

    let mut records = vec![V::Null; count as usize];
    let mut pages = Vec::with_capacity(numbers.len());
    // Only a preview says detection is still running. A run always has
    // every sheet's layout.
    let detection_open = review["layoutDetectionComplete"] == false;
    let mut canvas_acc = CanvasAccumulator::new(detection_open);
    // Try the supplied preview first. If it no longer fits, measure in book order.
    let trial = supplied_canvas.and(options.preview);
    for n in trial.into_iter().chain(1..=count) {
        let keep = selected.contains(&n);
        if !keep && !match_page_size {
            continue;
        }
        let index = n as usize - 1;
        let s = &mut sheets[index];
        let mut record = load_record(host, options, review, count, n)?;
        if s.inspection_error.is_some() || !record["inspectionError"].is_null() {
            if !keep {
                continue;
            }
            if override_for(&options.settings, n as usize)["excluded"] != true {
                if let Some(error) = s.inspection_error.take() {
                    return Err(error.into());
                }
                return Err(record["inspectionError"]
                    .as_str()
                    .unwrap_or("Page inspection failed")
                    .to_owned()
                    .into());
            }
        }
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
        }
        let page = s
            .counted_page(&mut source, index, &options.settings, &record, &canvas_acc)
            .map_err(|error| page_error(index + 1, error))?;
        if keep
            && !page.options.excluded
            && options.preview.is_none()
            && total == count
            && options.settings["outputMode"] == "auto"
            && !s.complete
            && options.settings["preserveOriginalQuality"] != true
        {
            return Err(format!("Page {n} has pictures that could not be read").into());
        }
        if supplied_canvas.is_some_and(|plan| !plan.fits(&page, &record, &options.settings)) {
            supplied_canvas = None;
            continue;
        }
        if !own_page_only && supplied_canvas.is_none() {
            canvas_acc.add(&page, &record, &options.settings);
        }
        if keep {
            records[index] = record;
            pages.push(page);
            if supplied_canvas.is_some() {
                break;
            }
        }
    }
    let is_detail_preview = options.preview.is_some() && !review["detail"].is_null();
    let review_settled = review["layoutDetectionComplete"]
        .as_bool()
        .unwrap_or(options.detection == Some(true));
    let (matched, matched_size_review) = canvas_acc.finish_with_review(review_settled);
    let matched = matched.or(supplied_canvas);
    if let Some(plan) = matched {
        for page in &mut pages {
            plan.place(page, &records[page.index], &options.settings);
        }
    }
    let mut canvas = matched.map(|m| m.canvas);
    if canvas.is_none() && detection_open {
        // Open detection has classified no sheet yet. Pages keep their own
        // size until one can say what the matched page size is.
        for page in &mut pages {
            page.options.match_page_size = false;
        }
    }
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
        let preview_canvas = page.options.original_paper.as_mut().or(canvas.as_mut());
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
            if let Some(c) = preview_canvas.as_deref() {
                w = w.max(c.width_points);
                h = h.max(c.height_points);
            }
            dpi = dpi.max(bounded((w, h), requested, 3_920_000));
        }
        page.options.dpi = f64::from(dpi);
        page.options.requested_render_dpi = Some(page.options.dpi);
        if let Some(c) = preview_canvas {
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
    let mut analyzed = 0u32;
    let budget = decoded_batch_budget(host.memory_mb());
    let mask_cache_budget = (budget / 8) as usize;
    let cancel = host.cancel_flag();
    for window in pages.chunks(WINDOW) {
        let plans = if lossless {
            let cancel_for_analyze = cancel.clone();
            let plans = job::analyze(
                host,
                window,
                canvas,
                false,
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
                move |page_raster: PageRaster| {
                    page_raster.pixels_cancellable(cancel_for_analyze.as_deref())
                },
                |c| {
                    Ok(host.progress_detail(analyzed + c as u32, total, Some("analyzing"), None)?)
                },
            )?;
            analyzed += window.len() as u32;
            if done == 0 {
                host.progress_detail(0, included_total, Some("converting"), None)?;
            }
            plans
        } else {
            vec![]
        };
        let mut samples = Vec::with_capacity(window.len());
        let mut cached_masks: Vec<Option<TrustedMask>> = Vec::with_capacity(window.len());
        let mut cached_mask_bytes = 0usize;
        for p in window {
            let on_page = |error| page_error(p.index + 1, error);
            let (sample, cached_mask) = if !p.options.excluded
                && !lossless
                && !raw_only
                && matches!(
                    p.options.output_mode,
                    evb_scan_cleanup::OutputMode::Auto | evb_scan_cleanup::OutputMode::Bw
                )
                && p.options.thickness == 0
            {
                let fetched = trusted_mask(
                    &mut conversion.source,
                    &conversion.sheets[p.index],
                    p,
                    &options.settings,
                )
                .map_err(on_page)?;
                let sample = match &fetched {
                    Some((mask, width)) => {
                        job::sample(&p.options, mask, *width).map_err(on_page)?
                    }
                    None => None,
                };
                let mask_len = fetched.as_ref().map_or(0, |(mask, _)| mask.len());
                if cached_mask_bytes.saturating_add(mask_len) <= mask_cache_budget {
                    cached_mask_bytes = cached_mask_bytes.saturating_add(mask_len);
                    (sample, Some(fetched))
                } else {
                    (sample, None)
                }
            } else {
                (None, None)
            };
            samples.push(sample);
            cached_masks.push(cached_mask);
        }
        let ink_contexts = job::calibrate(&samples);
        let mut record_receipt = |p: &Page,
                                  receipt: &V,
                                  diagnostic_masks: &[(usize, Vec<u8>)]|
         -> Result<()> {
            let offset = leaves.len();
            if let Some(mask_pages) = options.diagnostic_mask_pages.as_ref() {
                for (ordinal, mask) in diagnostic_masks {
                    let output_number = (offset + ordinal + 1) as u32;
                    if mask_pages.contains(&output_number) {
                        host.checkpoint(&format!("mask-{output_number}.pbm"), mask)?;
                    }
                }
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
            if !excluded {
                done += 1;
                host.progress_detail(
                    done,
                    included_total,
                    Some("converting"),
                    Some(p.index as u32 + 1),
                )?;
            }
            Ok(())
        };
        if lossless || options.preview.is_some() {
            for (position, (p, ink)) in window.iter().zip(ink_contexts).enumerate() {
                let receipt = if lossless {
                    let plan = &plans[position];
                    let mut outputs = vec![];
                    for out in plan["outputs"].as_array().into_iter().flatten() {
                        let placement = &out["pdfPlacement"];
                        let mut split = export::split(
                            p.index,
                            &out["half"],
                            &plan["rotationDegrees"],
                            placement,
                        )?;
                        if keeps_one_half(&p.options.layout) {
                            let media = conversion.records[p.index]["alternateView"] == true;
                            let view = conversion.sheets[p.index].view(media);
                            split["keptRegion"] =
                                export::region(view, out, &plan["rotationDegrees"]);
                        }
                        let mut leaf = json!({
                            "half": out["half"],
                            "rotationDegrees": plan["rotationDegrees"],
                            "split": split,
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
                    conversion
                        .preview(p, ink, cached_masks[position].take())
                        .map_err(|error| page_error(p.index + 1, error))?
                };
                if options.preview.is_some() {
                    host.progress(1, 1)?;
                    return Ok(Report {
                        page_count: count,
                        preview: Some(receipt),
                        matched_size_review: if is_detail_preview {
                            None
                        } else {
                            matched_size_review
                        },
                        ..Default::default()
                    });
                }
                record_receipt(p, &receipt, &[])?;
            }
        } else {
            // Streaming page-level parallelism: keep ScanSource and Host on the
            // calling thread while overlapping full-page render + PDF export
            // across pages within a pixel-aware memory budget (including 600 dpi
            // pages) without wave barriers.
            let batch_canvas = conversion.canvas;
            let sheets_ref = &conversion.sheets;
            let records_ref = &conversion.records;
            let source_ref = &mut conversion.source;
            let cancel_ref = cancel.as_deref();
            run_ordered_stream(
                0..window.len(),
                || host.workers(),
                budget,
                cancel_ref,
                |idx| -> Result<BatchStep<(usize, PreparedPage<'_>, usize), ReadyPageOutput>> {
                    if cancel_ref
                        .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
                    {
                        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
                    }
                    let p = &window[idx];
                    let index = p.index;
                    let s = &sheets_ref[index];
                    let media = records_ref[index]["alternateView"] == true;
                    let key = format!("page-{}", index + 1);
                    let cached_mask = cached_masks[idx].take();
                    if let Some(bytes) = host.scratch(&key)? {
                        return Ok(BatchStep::Ready(ReadyPageOutput {
                            page_pos: idx,
                            key: String::new(),
                            receipt: serde_json::from_slice(&bytes)?,
                        }));
                    }
                    if p.options.excluded {
                        return Ok(BatchStep::Ready(ReadyPageOutput {
                            page_pos: idx,
                            key,
                            receipt: json!({"outputs":[],"excluded":true}),
                        }));
                    }
                    let (pw, ph) = dimensions(physical(s.view(media)), p.options.dpi as u32);
                    let weight = page_working_set_bytes(
                        pw,
                        ph,
                        p.options.dewarp.is_some() || p.options.experimental.auto_dewarp,
                    );
                    let rasters =
                        fetch_page_rasters(source_ref, s, p, &options.settings, media, cached_mask)
                            .map_err(|error| page_error(index + 1, error))?;
                    let solo_workers = host.workers().max(1);
                    Ok(BatchStep::Work {
                        input: (
                            idx,
                            PreparedPage {
                                page: p,
                                sheet: s,
                                view: s.view(media),
                                record: &records_ref[index],
                                rasters,
                                ink: ink_contexts[idx],
                            },
                            solo_workers,
                        ),
                        weight,
                    })
                },
                |(idx, prepared, solo_workers), in_parallel| {
                    let export_workers = if in_parallel { 1 } else { solo_workers };
                    render_and_export_page(
                        idx,
                        prepared,
                        options,
                        batch_canvas,
                        export_workers,
                        cancel_ref,
                    )
                },
                |outcome| {
                    let leaf_bytes: u64 = outcome
                        .leaf_files
                        .iter()
                        .map(|(_, pdf)| pdf.len() as u64)
                        .sum();
                    let mask_bytes: u64 = outcome
                        .diagnostic_masks
                        .iter()
                        .map(|(_, mask)| mask.len() as u64)
                        .sum();
                    leaf_bytes.saturating_add(mask_bytes)
                },
                |outcome| -> Result<()> {
                    match outcome {
                        BatchOutput::Ready(ready) => {
                            if !ready.key.is_empty() {
                                host.checkpoint(&ready.key, &serde_json::to_vec(&ready.receipt)?)?;
                            }
                            record_receipt(&window[ready.page_pos], &ready.receipt, &[])
                        }
                        BatchOutput::Worked(worked) => {
                            for (file, pdf) in worked.leaf_files {
                                host.checkpoint(&file, &pdf)?;
                            }
                            if !worked.key.is_empty() {
                                host.checkpoint(
                                    &worked.key,
                                    &serde_json::to_vec(&worked.receipt)?,
                                )?;
                            }
                            record_receipt(
                                &window[worked.page_pos],
                                &worked.receipt,
                                &worked.diagnostic_masks,
                            )
                        }
                    }
                },
            )?;
        }
    }
    warnings.finish(&mut summary);
    summary.signed_source = conversion.source.signed()?.then_some(true);
    summary.output_pages = leaves.len() as u32;
    let (stamp, digest) =
        crate::stamp::build(host, options, &pages, &conversion.records, &mappings)?;
    let alternate_views: Vec<bool> = conversion
        .records
        .iter()
        .map(|record| record["alternateView"] == true)
        .collect();
    drop(pages);
    conversion.records.clear();
    conversion.records.shrink_to_fit();
    let staged_output = "assembled-out.pdf";
    if let Err(err) = conversion.assemble_to_scratch(&leaves, &mut summary, &stamp, staged_output) {
        let _ = host.remove(staged_output);
        return Err(err);
    }
    if ScanSource::scratch_page_count(host, staged_output)? != summary.output_pages {
        let _ = host.remove(staged_output);
        return Err("Scan PDF page count mismatch".into());
    }
    let kept = numbers
        .iter()
        .filter(|&&n| override_for(&options.settings, n as usize)["excluded"] != true)
        .map(|&n| n as usize - 1);
    summary.annotations_outside_crop = match annotations_outside_crop(
        &conversion.sheets,
        &alternate_views,
        kept,
        &leaves,
        host,
        staged_output,
    ) {
        Ok(omission) => omission,
        Err(err) => {
            let _ = host.remove(staged_output);
            return Err(err);
        }
    };
    // A job stopped while the file was assembled writes nothing.
    if let Err(err) = host.progress_detail(done, included_total, Some("converting"), None) {
        let _ = host.remove(staged_output);
        return Err(err.into());
    }
    host.rename(staged_output, "output")?;
    Ok(Report {
        page_count: count,
        summary: Some(summary),
        resolved_plan_sha256: Some(digest),
        matched_size_review,
        output_mappings: mappings,
        per_page_stream_sizes,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_paper_rejects_invalid_supplied_formats() {
        use serde_json::json;
        let accepts = |size: &V| {
            supplied_canvas(&json!({"layoutDetectionComplete":true,"matchedPageSize":size}))
                .is_some()
        };
        let mut size = json!({"widthPoints":600,"heightPoints":840});
        assert!(accepts(&size));
        size["originalPapers"] = json!([[[642, 677], [595.2, 841.92]], null]);
        assert!(accepts(&size));
        for bad in [
            json!([[595.2, 841.92], null]),
            json!(null),
            json!([[[642, 677], [0, 842]], null]),
            json!([null, [[642, 677], [595, -1]]]),
        ] {
            size["originalPapers"] = bad;
            assert!(!accepts(&size), "{size}");
        }
    }

    #[test]
    fn high_dpi_pages_overlap_within_budget_and_stay_serial_on_small_memory() {
        // 600 dpi A5 page (3500x4958 = 17.35 MP > old 16 MP serial cliff).
        let weight_600 = page_working_set_bytes(3500, 4958, false);
        let budget_4g = decoded_batch_budget(Some(4096));
        assert!(
            weight_600 * 4 <= budget_4g,
            "600 dpi A5 pages should allow 4 concurrent workers on 4 GiB: weight={weight_600}, budget={budget_4g}"
        );
        // On a 512 MiB host, the same 600 dpi page exceeds the batch budget and must run solo.
        let budget_512m = decoded_batch_budget(Some(512));
        assert!(
            weight_600 >= budget_512m,
            "600 dpi page must run solo on 512 MiB: weight={weight_600}, budget={budget_512m}"
        );
        // Dewarp doubles working-set weight so concurrent pages stay bounded.
        assert_eq!(page_working_set_bytes(3500, 4958, true), weight_600 * 2);
    }

    #[test]
    fn preview_cancels_before_rasterizing_pixels() {
        use std::io;
        use std::sync::{atomic::AtomicBool, Arc};

        struct CancelledHost {
            pdf: Vec<u8>,
            cancel: Arc<AtomicBool>,
        }
        impl Host for CancelledHost {
            fn input_len(&self, _: usize) -> io::Result<u64> {
                Ok(self.pdf.len() as u64)
            }
            fn read_at(&self, _: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
                let start = offset as usize;
                let end = start
                    .checked_add(buf.len())
                    .filter(|&e| e <= self.pdf.len())
                    .ok_or(io::ErrorKind::UnexpectedEof)?;
                buf.copy_from_slice(&self.pdf[start..end]);
                Ok(())
            }
            fn create(&self, _: &str) -> io::Result<Box<dyn Write + '_>> {
                Ok(Box::new(io::sink()))
            }
            fn scratch(&self, _: &str) -> io::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn rename(&self, _: &str, _: &str) -> io::Result<()> {
                Ok(())
            }
            fn remove(&self, _: &str) -> io::Result<()> {
                Ok(())
            }
            fn progress(&self, _: u32, _: u32) -> io::Result<()> {
                Ok(())
            }
            fn workers(&self) -> usize {
                1
            }
            fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
                Some(Arc::clone(&self.cancel))
            }
        }

        use lopdf::dictionary;

        // Minimal valid 1-page PDF (no streams needed; cancellation stops before pixel render).
        let mut doc = lopdf::Document::with_version("1.4");
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
        });
        doc.objects.insert(
            pages_id,
            lopdf::Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut pdf = Vec::new();
        doc.save_to(&mut pdf).unwrap();

        let host = CancelledHost {
            pdf,
            cancel: Arc::new(AtomicBool::new(true)),
        };
        for stage in [Some(PreviewStage::Raw), None] {
            let options = ConvertOptions {
                settings: json!({"layoutMode": "force-single", "outputMode": "grayscale"}),
                preview: Some(1),
                preview_stage: stage,
                ..Default::default()
            };
            let err = convert(&host, &options).unwrap_err();
            assert!(
                err.to_string().contains("interrupted")
                    || err
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted)
                    || err
                        .downcast_ref::<NativeError>()
                        .is_some_and(|e| e.to_string().contains("interrupted")),
                "stage {stage:?} should stop with Interrupted when cancel flag is set, got: {err}"
            );
        }
    }
}
