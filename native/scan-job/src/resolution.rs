//! Whole-document resolution sampling and matched-canvas scale ownership for
//! `evb-scan-job`.
//!
//! Keeps placeholder-resolution sampling out of `source.rs`'s matched-size
//! accumulator while giving `detect` and `convert` one consistent resolution
//! decision across the whole document before windowing or canvas sizing.

use crate::{
    policy::{analysis, physical, ANALYSIS, EDGE},
    source::{raster, Sheet},
    Result,
};
use evb_pdf_page_ops::ScanSource;
use evb_scan_cleanup::{
    io::raster::decode_gray_bytes,
    protocol::manifest_v3::DocumentCanvas,
    resolution::{
        is_placeholder_candidate, measure_page_resolution, resolve_document_resolutions,
        resolve_single_page, single_leaf_dimensions, DocumentPageResolutionInput,
    },
};
use serde_json::Value as V;
use std::collections::{BTreeMap, BTreeSet};

const MAX_EVENLY_SPACED_SAMPLES: usize = 16;
const MAX_EXTRA_COHORT_SAMPLES: usize = 8;

/// Coarse log-size bucket for selecting representative pages across distinct
/// page sizes in a long document.
fn coarse_leaf_bucket(sheet: &Sheet) -> i32 {
    let (w_pt, h_pt) = physical(&sheet.view);
    let scale = sheet.dpi / 72.;
    let (leaf_long, _) = single_leaf_dimensions(w_pt * scale, h_pt * scale);
    (leaf_long.max(1.).ln() / 1.15_f64.ln()).round() as i32
}

/// Selects candidate ~72 DPI page indices to rasterize and measure.
/// Small documents (<= 16 candidates) sample every candidate page; longer books
/// sample 16 evenly spaced pages plus up to one representative per distinct
/// leaf-size bucket so mixed appendices/plates are still seen.
fn select_sample_indices(sheets: &[Sheet], candidates: &[usize]) -> Vec<usize> {
    if candidates.len() <= MAX_EVENLY_SPACED_SAMPLES {
        return candidates.to_vec();
    }
    let mut chosen = BTreeSet::new();
    let last = candidates.len() - 1;
    for slot in 0..MAX_EVENLY_SPACED_SAMPLES {
        let pos = slot * last / (MAX_EVENLY_SPACED_SAMPLES - 1);
        chosen.insert(candidates[pos]);
    }
    let mut covered_buckets = BTreeSet::new();
    for &idx in &chosen {
        covered_buckets.insert(coarse_leaf_bucket(&sheets[idx]));
    }
    let mut extra = 0usize;
    for &idx in candidates {
        if extra >= MAX_EXTRA_COHORT_SAMPLES {
            break;
        }
        let bucket = coarse_leaf_bucket(&sheets[idx]);
        if covered_buckets.insert(bucket) {
            chosen.insert(idx);
            extra += 1;
        }
    }
    chosen.into_iter().collect()
}

/// Resolves scan DPI across every inspected ~72 DPI candidate sheet in the
/// document. Does zero rasterization when no sheet is near 72 DPI.
pub fn resolve_document(source: &mut ScanSource<'_>, sheets: &mut [Sheet]) -> Result<()> {
    let candidates: Vec<usize> = sheets
        .iter()
        .enumerate()
        .filter(|(_, s)| s.inspected && is_placeholder_candidate(s.dpi) && s.scan_dpi.is_none())
        .map(|(i, _)| i)
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }

    let sample_indices = select_sample_indices(sheets, &candidates);
    let mut samples = BTreeMap::new();
    for idx in sample_indices {
        let sheet = &sheets[idx];
        let render_dpi = analysis(physical(&sheet.view), sheet.dpi);
        let bytes = raster(source, sheet, idx as u32 + 1, render_dpi, false, ANALYSIS)?;
        let gray = decode_gray_bytes(&bytes, ANALYSIS, EDGE as u32)?;
        samples.insert(
            idx,
            measure_page_resolution(&gray, f64::from(render_dpi), sheet.dpi),
        );
    }

    let inputs: Vec<DocumentPageResolutionInput> = sheets
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let (w_pt, h_pt) = physical(&s.view);
            let to_px = s.dpi / 72.;
            DocumentPageResolutionInput {
                source_dpi: s.dpi,
                native_width_px: (w_pt * to_px).max(1.),
                native_height_px: (h_pt * to_px).max(1.),
                sample: samples.get(&idx).copied(),
            }
        })
        .collect();

    let resolved = resolve_document_resolutions(&inputs);
    for idx in candidates {
        sheets[idx].scan_dpi = Some(resolved[idx]);
    }
    Ok(())
}

/// Resolves scan DPI for one inspected ~72 DPI sheet without reading any other
/// page (used by lazy single-page preview before detection records exist).
pub fn resolve_single(source: &mut ScanSource<'_>, sheet: &mut Sheet, number: u32) -> Result<()> {
    if !sheet.inspected || !is_placeholder_candidate(sheet.dpi) || sheet.scan_dpi.is_some() {
        return Ok(());
    }
    let render_dpi = analysis(physical(&sheet.view), sheet.dpi);
    let bytes = raster(source, sheet, number, render_dpi, false, ANALYSIS)?;
    let gray = decode_gray_bytes(&bytes, ANALYSIS, EDGE as u32)?;
    let dpi = resolve_single_page(&gray, f64::from(render_dpi), sheet.dpi);
    sheet.scan_dpi = Some(dpi);
    Ok(())
}

fn near_size((aw, ah): (f64, f64), (bw, bh): (f64, f64)) -> bool {
    let close = |a: f64, b: f64| {
        let hi = a.max(b);
        hi > 0. && (a - b).abs() / hi <= 0.03
    };
    close(aw, bw) && close(ah, bh)
}

/// Derives the matched document canvas's placement scale from the sheets that
/// sized it, avoiding any size-cutoff re-guessing on cropped canvases.
pub fn canvas_placement_scale(
    sheets: &[Sheet],
    canvas: DocumentCanvas,
    review: Option<&V>,
) -> f64 {
    if let Some(review) = review {
        let driver_scale = |key: &str| {
            review[key]["pageNumber"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| n.checked_sub(1))
                .and_then(|idx| sheets.get(idx))
                .map(Sheet::placement_scale)
        };
        match (driver_scale("widthDriver"), driver_scale("heightDriver")) {
            (Some(ws), Some(hs)) => {
                if (ws - hs).abs() <= 1e-6 {
                    return ws;
                }
                return if canvas.width_points >= canvas.height_points {
                    ws
                } else {
                    hs
                };
            }
            (Some(s), None) | (None, Some(s)) => return s,
            (None, None) => {}
        }
    }

    // Paper-matched canvas: vote across sheets whose uncropped or split leaf
    // size matches the canvas within 3%.
    let target = (canvas.width_points, canvas.height_points);
    let mut votes: BTreeMap<i64, (usize, f64)> = BTreeMap::new();
    for sheet in sheets {
        let (w, h) = physical(&sheet.view);
        let candidates = [(w, h), (h, w), (w * 0.5, h), (h * 0.5, w)];
        if candidates.into_iter().any(|size| near_size(size, target)) {
            let scale = sheet.placement_scale();
            let bucket = (scale * 1000.).round() as i64;
            let entry = votes.entry(bucket).or_insert((0, scale));
            entry.0 += 1;
        }
    }
    votes
        .into_values()
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.total_cmp(&a.1)))
        .map_or(1., |(_, scale)| scale)
}
