use crate::{
    policy::num,
    source::{inspect, raster, CanvasAccumulator, PageRaster, Sheet},
    DetectOptions, Report, Result, WINDOW,
};
use evb_native_support::job::{is_io_failure, storage_error, Host, StorageFault};
use evb_pdf_page_ops::ScanSource;
use evb_scan_cleanup::job;
use serde_json::{json, Value as V};
use std::io::Write;

fn project(m: &V, s: &Sheet, number: usize, boxes: bool) -> V {
    let rotation = &m["rotationDegrees"];
    let swap = rotation == 90 || rotation == 270;
    let failed = s
        .inspection_error
        .as_ref()
        .map(ToString::to_string)
        .or_else(|| m["inspectionError"].as_str().map(str::to_owned));
    let wide = failed.is_none() && m["alternateView"] == true;
    let mut page = s.view(wide).clone();
    page["sourceDpi"] = json!(s.dpi);
    page["renderBox"] = json!(if wide { "mediabox" } else { "cropbox" });
    if let Some(error) = failed {
        return json!({"pageNumber":number,"revision":1,"classification":"single-uncut-page",
            "confidence":0,"inspectionError":error,"sourcePageMetadata":page});
    }
    let mut record = json!({"pageNumber":number,"revision":1,"classification":m["layoutClassification"],"confidence":m["layoutConfidence"],"cutterXPx":m["cutterXPx"],"documentPrior":m["documentPrior"],"sourcePageMetadata":page});
    for key in [
        "tier1Verdict",
        "reconciled",
        "clusterAgreement",
        "textAxis",
        "recommendedOutputMode",
        "recommendedOutputModeConfidence",
        "recommendedOutputModeReason",
        "softAlphaForegroundRecommendation",
        "outputModeDiagnostics",
        "splitDiagnostics",
        "layoutDecisionBasis",
        "firstPassConfidence",
        "cohortConflict",
        "suggestedKeepHalf",
        "alternateView",
    ] {
        if !m[key].is_null() {
            record[key] = m[key].clone();
        }
    }
    if record["tier1Verdict"].is_null() {
        record["tier1Verdict"] = m["layoutClassification"].clone();
    }
    if record["reconciled"].is_null() {
        record["reconciled"] = json!(false);
    }
    if record["clusterAgreement"].is_null() {
        record["clusterAgreement"] = json!(0);
    }
    if let Some(prior) = record["documentPrior"].as_object_mut() {
        prior.entry("cutterRatioMedian").or_insert(V::Null);
        for key in ["strokeWidthMedianPx", "xHeightMedianPx", "cutterCorridor"] {
            if prior.get(key).is_some_and(V::is_null) {
                prior.remove(key);
            }
        }
    }
    let annotations = s.normalized_annotations(s.view(m["alternateView"] == true), rotation);
    let mut plan = json!({"pageNumber":number,"rotationDegrees":rotation,"layoutClassification":m["layoutClassification"],"outputs":{}});
    for out in m["outputs"].as_array().into_iter().flatten() {
        let (mut w, mut h) = (num(&out["inputWidthPx"]), num(&out["inputHeightPx"]));
        if swap {
            std::mem::swap(&mut w, &mut h)
        }
        let x = num(&m["cutterXPx"]) / w;
        if x > 0. && x < 1. {
            plan["automaticSplit"] = json!({"xNormalized":x,"rotationDegrees":rotation});
        }
        let Some(half) = out["half"].as_str() else {
            continue;
        };
        let region = &out["sourceRegion"];
        if w > 0. && h > 0. {
            plan["outputs"][half]["leaf"] = json!([
                num(&region["xPx"]) / w,
                num(&region["yPx"]) / h,
                num(&region["widthPx"]) / w,
                num(&region["heightPx"]) / h
            ]);
        }
        let annotated = annotations.iter().any(|&[l, t, r, b]| {
            let x = num(&region["xPx"]);
            let y = num(&region["yPx"]);
            l * w < x + num(&region["widthPx"])
                && r * w > x
                && t * h < y + num(&region["heightPx"])
                && b * h > y
        });
        let printed = if !boxes {
            "unknown"
        } else {
            out["blankVerdict"].as_str().unwrap_or("unknown")
        };
        let verdict = if annotated || s.has_associated_files {
            if printed != "kept" {
                plan["outputs"][half]["printedBlankVerdict"] = json!(printed);
            }
            "kept"
        } else {
            printed
        };
        plan["outputs"][half]["blankVerdict"] = json!(verdict);
        for key in [
            "textToneDiagnostics",
            "printLandmarks",
            "paperTurn",
            "trimMarginSpecks",
        ] {
            if !out[key].is_null() {
                plan["outputs"][half][key] = out[key].clone();
            }
        }
        if boxes && !out["contentBox"].is_null() && w > 0. && h > 0. {
            let rect = &out["contentBox"];
            let edges = |origin: &str, length: &str, span: f64| {
                let start = num(&rect[origin]);
                let max = num(&region[length]);
                (
                    start.clamp(0., max) / span,
                    (start + num(&rect[length])).clamp(0., max) / span,
                )
            };
            let (l, r) = edges("xPx", "widthPx", w);
            let (t, b) = edges("yPx", "heightPx", h);
            if r > l && b > t {
                let area = |[l, t, r, b]: [f64; 4]| json!({"rotationDegrees":rotation,"xNormalized":l,"yNormalized":t,"widthNormalized":r-l,"heightNormalized":b-t});
                let printed = [l, t, r, b];
                // The crop the pages get (`CleanupOptions::content_over_annotations`).
                let leaf = [num(&region["xPx"]) / w, num(&region["yPx"]) / h];
                let size = [num(&region["widthPx"]) / w, num(&region["heightPx"]) / h];
                let whole = evb_scan_cleanup::annotation_bounds(
                    printed,
                    [leaf[0], leaf[1], size[0], size[1]],
                    annotations.iter().copied(),
                )
                .unwrap_or(printed);
                plan["outputs"][half]["contentBox"] = area(whole);
                if whole != printed {
                    plan["outputs"][half]["printedContentBox"] = area(printed);
                }
                let diag = &out["contentDiagnostics"];
                let (sv, sh) = (&diag["sizeVotingBounds"], &diag["shippedBounds"]);
                let (sv_w, sv_h, sh_w, sh_h) = (
                    num(&sv["widthPx"]),
                    num(&sv["heightPx"]),
                    num(&sh["widthPx"]),
                    num(&sh["heightPx"]),
                );
                if sv.is_object()
                    && sh.is_object()
                    && sv_w > 0.
                    && sv_h > 0.
                    && sh_w > 0.
                    && sh_h > 0.
                {
                    let (sv_x, sv_y, sh_x, sh_y) = (
                        num(&sv["xPx"]),
                        num(&sv["yPx"]),
                        num(&sh["xPx"]),
                        num(&sh["yPx"]),
                    );
                    let proj = |v: f64, s0: f64, span: f64, p0: f64, p1: f64| {
                        (p0 + (v - s0) / span * (p1 - p0)).clamp(p0, p1)
                    };
                    let vl = if (sv_x - sh_x).abs() < 0.5 {
                        printed[0]
                    } else {
                        proj(sv_x, sh_x, sh_w, printed[0], printed[2])
                    };
                    let vt = if (sv_y - sh_y).abs() < 0.5 {
                        printed[1]
                    } else {
                        proj(sv_y, sh_y, sh_h, printed[1], printed[3])
                    };
                    let vr = if ((sv_x + sv_w) - (sh_x + sh_w)).abs() < 0.5 {
                        printed[2]
                    } else {
                        proj(sv_x + sv_w, sh_x, sh_w, printed[0], printed[2]).max(vl)
                    };
                    let vb = if ((sv_y + sv_h) - (sh_y + sh_h)).abs() < 0.5 {
                        printed[3]
                    } else {
                        proj(sv_y + sv_h, sh_y, sh_h, printed[1], printed[3]).max(vt)
                    };
                    if vr > vl && vb > vt && [vl, vt, vr, vb] != printed {
                        plan["outputs"][half]["sizeVotingContentBox"] = area([vl, vt, vr, vb]);
                    }
                }
            }
        }
    }
    if !m["sourceCleanupGeometry"].is_null() {
        plan["sourceCleanupGeometry"] = m["sourceCleanupGeometry"].clone();
    }
    if let Some(proposal) = m.get("alternateViewProposal") {
        record["alternateViewProposal"] = project(proposal, s, number, boxes);
        record["alternateView"] = json!(false);
    }
    record["pagePlanEvidence"] = plan;
    record
}

fn preserved_record_len(host: &impl Host, index: usize) -> Result<Option<u64>> {
    let Some(bytes) = host
        .scratch(&format!("record-{index}"))
        .map_err(storage_error)?
    else {
        return Ok(None);
    };
    let Ok(record) = serde_json::from_slice::<V>(&bytes) else {
        return Ok(None);
    };
    if record["pageNumber"] == index + 1
        && record["inspectionError"].is_null()
        && record["pagePlanEvidence"].is_object()
        && record["alternateView"] != true
    {
        Ok(Some(bytes.len() as u64))
    } else {
        Ok(None)
    }
}

/// A little-endian u64 offset table followed by UTF-8 records. The first
/// offset equals (page_count + 1) * 8. Two adjacent offsets locate a page.
pub fn detect(host: &impl Host, options: &DetectOptions) -> Result<Report> {
    let fault = StorageFault::default();
    let mut source = ScanSource::snapshot_tracked(host, &fault)?;
    let count = source.page_count();
    host.progress(0, count)?;
    let sheets = fault.finish(inspect(&mut source))?;
    let mut offsets = vec![(count as u64 + 1) * 8];
    for (window, chunk) in sheets.chunks(WINDOW).enumerate() {
        let base = window * WINDOW;
        let mut preserved = Vec::with_capacity(chunk.len());
        let mut all_preserved = true;
        for i in 0..chunk.len() {
            if let Some(len) = preserved_record_len(host, base + i)? {
                preserved.push(len);
            } else {
                all_preserved = false;
                break;
            }
        }
        if all_preserved {
            for len in preserved {
                offsets.push(offsets.last().ok_or("Missing index")? + len);
            }
            host.progress((base + chunk.len()) as u32, count)?;
            continue;
        }
        let pages = chunk
            .iter()
            .enumerate()
            .map(|(i, s)| s.page(base + i, &options.settings, &V::Null, true))
            .collect::<Result<Vec<_>>>()?;
        let cancel = host.cancel_flag();
        let metadata = job::analyze(
            host,
            &pages,
            None,
            true,
            |p, alt| {
                let dpi = if alt {
                    p.alternate
                        .as_ref()
                        .ok_or("Missing media view")?
                        .options
                        .dpi
                } else {
                    p.options.dpi
                };
                fault.finish(raster(
                    &mut source,
                    &sheets[p.index],
                    p.index as u32 + 1,
                    dpi as u32,
                    alt,
                    crate::policy::ANALYSIS,
                ))
            },
            move |page_raster: PageRaster| page_raster.pixels_cancellable(cancel.as_deref()),
            |done| Ok(host.progress((base + done) as u32, count)?),
        )?;
        for (i, m) in metadata.iter().enumerate() {
            let index = base + i;
            let len = if let Some(existing_len) = preserved_record_len(host, index)? {
                existing_len
            } else {
                let mut record = project(
                    m,
                    &chunk[i],
                    index + 1,
                    options.settings["autoDewarp"] != true,
                );
                let turn = &record["pagePlanEvidence"]["outputs"]["full"]["paperTurn"];
                if let Some(a) = turn.as_f64().filter(|a| *a != 0.) {
                    let clear = match fault.finish(chunk[i].plain_perimeter(
                        host,
                        &mut source,
                        index,
                        &options.settings,
                        &record,
                        a,
                    )) {
                        Err(error) if is_io_failure(error.as_ref()) => return Err(error),
                        result => result.unwrap_or(false),
                    };
                    if !clear {
                        record["pagePlanEvidence"]["outputs"]["full"]["paperTurn"] = json!("held");
                    }
                    host.progress((base + chunk.len()) as u32, count)?;
                }
                let data = serde_json::to_vec(&record)?;
                host.checkpoint(&format!("record-{index}"), &data)?;
                data.len() as u64
            };
            offsets.push(offsets.last().ok_or("Missing index")? + len);
        }
    }
    let mut spreads = Vec::new();
    // Calibration may visit the records twice. Tally each sheet once.
    let mut collect_sizes = options.settings["matchPageSize"] == true;
    let mut canvas_acc = CanvasAccumulator::new(false);
    let summary = crate::anchors::calibrate(&options.settings, |visit| {
        for i in 0..count {
            let bytes = host
                .scratch(&format!("record-{i}"))
                .map_err(storage_error)?
                .ok_or("Missing record")?;
            let record: V = serde_json::from_slice(&bytes)?;
            if !record["inspectionError"].is_null() {
                continue;
            }
            if spreads.last().is_none_or(|(n, _)| *n < i + 1)
                && record["classification"] == "two-page-spread"
                && record["sourcePageMetadata"]["rotation"] == 0
                && record["pagePlanEvidence"]["rotationDegrees"] == 0
            {
                let page = &record["sourcePageMetadata"];
                spreads.push((
                    i + 1,
                    [
                        num(&page["xPoints"]),
                        num(&page["yPoints"]),
                        num(&page["widthPoints"]),
                        num(&page["heightPoints"]),
                    ],
                ));
            }
            if collect_sizes {
                let page =
                    sheets[i as usize].page(i as usize, &options.settings, &record, false)?;
                canvas_acc.add(&page, &record, &options.settings);
            }
            visit(i + 1, &record, None)?;
        }
        collect_sizes = false;
        Ok(())
    })?;
    // Record zero is the book header. Keep the resumable per-sheet checkpoints unchanged.
    let order = fault.finish(crate::order::detect(&mut source, &spreads))?;
    let mut first = None;
    if let Some(order) = order {
        let bytes = host
            .scratch("record-0")
            .map_err(storage_error)?
            .ok_or("Missing first record")?;
        let mut record: V = serde_json::from_slice(&bytes)?;
        record["bookReadingOrder"] = json!(order);
        let data = serde_json::to_vec(&record)?;
        for offset in offsets.iter_mut().skip(1) {
            *offset = *offset - bytes.len() as u64 + data.len() as u64;
        }
        first = Some(data);
    }
    let mut file = host.create("output").map_err(storage_error)?;
    for offset in offsets {
        file.write_all(&offset.to_le_bytes())
            .map_err(storage_error)?;
    }
    for i in 0..count {
        let data = match first.take() {
            Some(data) => data,
            None => host
                .scratch(&format!("record-{i}"))
                .map_err(storage_error)?
                .ok_or("Missing record")?,
        };
        file.write_all(&data).map_err(storage_error)?;
    }
    file.flush().map_err(storage_error)?;
    let (_, matched_size_review) = canvas_acc.finish_with_review(true);
    Ok(Report {
        page_count: count,
        placement_anchor_summary: Some(serde_json::to_value(&summary)?),
        matched_size_review,
        ..Default::default()
    })
}
pub fn record_count(host: &impl Host) -> Result<u32> {
    let len = host.input_len(1)?;
    if len < 8 {
        return Err("Invalid scan record index".into());
    }
    let mut first = [0u8; 8];
    host.read_at(1, 0, &mut first)?;
    let offset = u64::from_le_bytes(first);
    if offset < 8 || offset % 8 != 0 || offset > len {
        return Err("Invalid scan record index".into());
    }
    u32::try_from(offset / 8 - 1).map_err(|_| "Invalid scan record count".into())
}
pub fn read(host: &impl Host, count: u32, index: usize) -> Result<V> {
    let mut pair = [0u8; 16];
    host.read_at(1, index as u64 * 8, &mut pair)?;
    let start = u64::from_le_bytes(pair[..8].try_into()?);
    let end = u64::from_le_bytes(pair[8..].try_into()?);
    if start < (count as u64 + 1) * 8
        || end <= start
        || end > host.input_len(1)?
        || end - start > 32 * 1024 * 1024
    {
        return Err("Invalid scan record index".into());
    }
    let mut data = vec![0; (end - start) as usize];
    host.read_at(1, start, &mut data)?;
    let record: V = serde_json::from_slice(&data)?;
    if record["pageNumber"] != index + 1 {
        return Err("Scan record page mismatch".into());
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_keep_only_the_annotated_half_even_without_a_content_box() {
        let sheet = Sheet {
            view: json!({"widthPoints":600,"heightPoints":800}),
            media: None,
            inspected: true,
            inspection_error: None,
            annotated: true,
            has_associated_files: false,
            hidden_answers: Vec::new(),
            annotations: vec![[400., 300., 430., 320.]],
            complete: true,
            turn_pixels: Some(0),
            binary: false,
            facing: false,
            background: None,
            detected: true,
            dpi: 150.,
        };
        let leaf = |half: &str, x: u32| {
            json!({"half":half,"inputWidthPx":600,"inputHeightPx":800,
            "sourceRegion":{"xPx":x,"yPx":0,"widthPx":300,"heightPx":800},"blankVerdict":"blank"})
        };
        let m = json!({"rotationDegrees":0,"outputs":[leaf("left",0),leaf("right",300)]});
        let record = project(&m, &sheet, 2, true);
        let plan = &record["pagePlanEvidence"]["outputs"];
        assert_eq!(plan["left"]["blankVerdict"], "blank");
        assert_eq!(plan["right"]["blankVerdict"], "kept");
    }

    #[test]
    fn removing_the_last_note_removes_the_blank_sheets_size_vote() {
        let mut sheet = Sheet {
            view: json!({"widthPoints":600,"heightPoints":800}),
            media: None,
            inspected: true,
            inspection_error: None,
            annotated: true,
            has_associated_files: false,
            hidden_answers: Vec::new(),
            annotations: vec![[400., 300., 430., 320.]],
            complete: true,
            turn_pixels: Some(0),
            binary: false,
            facing: false,
            background: None,
            detected: true,
            dpi: 150.,
        };
        let metadata = json!({"rotationDegrees":0,"layoutClassification":"single-uncut-page",
            "outputs":[{"half":"full","inputWidthPx":600,"inputHeightPx":800,
            "sourceRegion":{"xPx":0,"yPx":0,"widthPx":600,"heightPx":800},"blankVerdict":"blank"}]});
        let record = project(&metadata, &sheet, 1, true);
        let settings = json!({"layoutMode":"force-single","skipBlankPages":true,"matchPageSize":true,"crop":false});
        let canvas = |sheet: &Sheet, record: &V| {
            let mut acc = CanvasAccumulator::new(false);
            let page = sheet.page(0, &settings, record, false).unwrap();
            acc.add(&page, record, &settings);
            acc.finish_with_review(true).0
        };
        // The original protection is still present, including on an edited note.
        let mut edited = record.clone();
        sheet.protect(&mut edited).unwrap();
        assert!(canvas(&sheet, &edited).is_some());
        sheet.annotated = false;
        sheet.annotations.clear();
        sheet.protect(&mut edited).unwrap();
        assert!(canvas(&sheet, &edited).is_none());

        // Old detection records cannot prove that the formerly kept page was blank.
        let mut legacy = record.clone();
        legacy["pagePlanEvidence"]["outputs"]["full"]
            .as_object_mut()
            .unwrap()
            .remove("printedBlankVerdict");
        sheet.protect(&mut legacy).unwrap();
        assert!(canvas(&sheet, &legacy).is_some());
    }
}
