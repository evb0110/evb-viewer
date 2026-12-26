use crate::{
    policy::num,
    source::{inspect, raster, CanvasAccumulator, Sheet},
    DetectOptions, Report, Result, WINDOW,
};
use evb_native_support::job::Host;
use evb_pdf_page_ops::ScanSource;
use evb_scan_cleanup::job;
use serde_json::{json, Value as V};
use std::io::Write;

fn project(m: &V, s: &Sheet, number: usize, boxes: bool) -> V {
    let rotation = &m["rotationDegrees"];
    let swap = rotation == 90 || rotation == 270;
    let mut page = s.view(m["alternateView"] == true).clone();
    page["sourceDpi"] = json!(s.dpi);
    page["renderBox"] = json!(if m["alternateView"] == true {
        "mediabox"
    } else {
        "cropbox"
    });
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
        for key in ["textToneDiagnostics", "printLandmarks"] {
            if !out[key].is_null() {
                plan["outputs"][half][key] = out[key].clone();
            }
        }
        if boxes && !out["contentBox"].is_null() && w > 0. && h > 0. {
            let rect = &out["contentBox"];
            let region = &out["sourceRegion"];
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
                plan["outputs"][half]["contentBox"] = json!({"rotationDegrees":rotation,"xNormalized":l,"yNormalized":t,"widthNormalized":r-l,"heightNormalized":b-t});
            }
        }
    }
    if !m["sourceCleanupGeometry"].is_null() {
        plan["sourceCleanupGeometry"] = m["sourceCleanupGeometry"].clone();
    }
    record["pagePlanEvidence"] = plan;
    record
}

/// Measure just the visible sheet while the document check is still open.
/// Its original was sampled from the primary box. Only the document check
/// can switch both the original and the cleaned picture to the media box.
pub(super) fn preview_record(
    host: &impl Host,
    source: &mut ScanSource<'_>,
    sheet: &Sheet,
    number: u32,
    settings: &V,
    minimum_confidence: f64,
) -> Result<V> {
    let mut page = sheet.page(number as usize - 1, settings, &V::Null, true)?;
    page.alternate = None;
    let metadata = job::analyze(
        host,
        &[page],
        None,
        |p, _| {
            raster(
                source,
                sheet,
                number,
                p.options.dpi as u32,
                false,
                crate::policy::ANALYSIS,
            )
        },
        |_| Ok(()),
    )?;
    let measured = metadata.first().ok_or("Missing preview measurement")?;
    if measured["layoutConfidence"]
        .as_f64()
        .is_some_and(|score| score >= minimum_confidence)
    {
        Ok(project(
            measured,
            sheet,
            number as usize,
            settings["autoDewarp"] != true,
        ))
    } else {
        Ok(V::Null)
    }
}

fn preserved_record_len(host: &impl Host, index: usize) -> Result<Option<u64>> {
    let Some(bytes) = host.scratch(&format!("record-{index}"))? else {
        return Ok(None);
    };
    let Ok(record) = serde_json::from_slice::<V>(&bytes) else {
        return Ok(None);
    };
    if record["pageNumber"] == index + 1 {
        Ok(Some(bytes.len() as u64))
    } else {
        Ok(None)
    }
}

/// A little-endian u64 offset table followed by UTF-8 records. The first
/// offset equals (page_count + 1) * 8. Two adjacent offsets locate a page.
pub fn detect(host: &impl Host, options: &DetectOptions) -> Result<Report> {
    let mut source = ScanSource::snapshot(host)?;
    let count = source.page_count();
    host.progress(0, count)?;
    let sheets = inspect(&mut source)?;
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
        let metadata = job::analyze(
            host,
            &pages,
            None,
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
                raster(
                    &mut source,
                    &sheets[p.index],
                    p.index as u32 + 1,
                    dpi as u32,
                    alt,
                    crate::policy::ANALYSIS,
                )
            },
            |done| Ok(host.progress((base + done) as u32, count)?),
        )?;
        for (i, m) in metadata.iter().enumerate() {
            let index = base + i;
            let len = if let Some(existing_len) = preserved_record_len(host, index)? {
                existing_len
            } else {
                let record = project(
                    m,
                    &chunk[i],
                    index + 1,
                    options.settings["autoDewarp"] != true,
                );
                let data = serde_json::to_vec(&record)?;
                host.checkpoint(&format!("record-{index}"), &data)?;
                data.len() as u64
            };
            offsets.push(offsets.last().ok_or("Missing index")? + len);
        }
    }
    let mut file = host.create("output")?;
    for offset in offsets {
        file.write_all(&offset.to_le_bytes())?;
    }
    for i in 0..count {
        file.write_all(
            &host
                .scratch(&format!("record-{i}"))?
                .ok_or("Missing record")?,
        )?;
    }
    file.flush()?;
    // Calibration already visits the records twice. Tally each sheet once,
    // then use the second pass to size and name cropped outputs.
    let mut collect_sizes = options.settings["matchPageSize"] == true;
    let mut canvas_acc = CanvasAccumulator::new(false);
    let summary = crate::anchors::calibrate(&options.settings, |visit| {
        let review = !collect_sizes && canvas_acc.begin_review();
        for i in 0..count {
            let bytes = host
                .scratch(&format!("record-{i}"))?
                .ok_or("Missing record")?;
            let record: V = serde_json::from_slice(&bytes)?;
            if collect_sizes || review {
                let page =
                    sheets[i as usize].page(i as usize, &options.settings, &record, false)?;
                if collect_sizes {
                    canvas_acc.add(&page, &record);
                } else {
                    canvas_acc.add_review(&page, &record);
                }
            }
            visit(i + 1, &record, None)?;
        }
        collect_sizes = false;
        Ok(())
    })?;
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
