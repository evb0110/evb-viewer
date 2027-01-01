//! DjVu-to-PDF conversion metadata, policy, and lazy background size estimation,
//! matching Stable (`djvuConversionPolicy.ts`, `djvuConvertDialogPresets.ts`,
//! `electron/features/djvu/main/metadata.ts`, and `electron/features/djvu/main/estimateSizes.ts`).
use super::{Conversion, Source, process, run_job, snapshot};
use crate::{djvu, engine::Error, jobs::Stop};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

/// Effective-pixel cap for DjVu direct-raster PDF conversion, matching Stable
/// `DJVU_PDF_DIRECT_CONVERSION_EFFECTIVE_PIXEL_LIMIT` (`djvuConversionPolicy.ts`).
pub const DIRECT_EFFECTIVE_PIXEL_LIMIT: u128 = 8_000_000_000;
const FALLBACK_PAGE_AREA_SQ_IN: f64 = 8.5 * 11.0;
pub const DEFAULT_SOURCE_DPI: u32 = 300;
/// Maximum sample-page pixels per estimator probe (`DJVU_ESTIMATE_MAX_SAMPLE_PIXELS`).
const ESTIMATE_MAX_SAMPLE_PIXELS: f64 = 12_000_000.0;

pub const PRESET_SUBSAMPLES: [u32; 3] = [1, 2, 4];

/// Per-page upright dimensions and DPI reported by `djvu-read` (`page-sizes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageMetric {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub dpi: u32,
}

/// Snapshot of DjVu metadata loaded asynchronously when the Convert dialog opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DjvuConvertInfo {
    pub page_count: u32,
    pub source_dpi: u32,
    pub has_bookmarks: bool,
    pub page_sizes: Option<Vec<PageMetric>>,
}

/// Aggregated source pixels and minimum allowed direct subsample for one metrics snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceEstimate {
    pub source_pixels: u128,
    pub recommended_subsample: u32,
}

/// Policy decision for one direct-raster subsample (`evaluateDjvuPdfConversionPolicy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolicyDecision {
    pub subsample: u32,
    pub recommended_subsample: u32,
    pub effective_pixels: u128,
    pub is_allowed: bool,
}

/// Estimated output size for one direct-raster preset (`IDjvuSizeEstimate`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeEstimate {
    pub subsample: u32,
    /// Estimated total bytes for the full document (`page_count`).
    pub estimated_bytes: u64,
    /// Per-page scaled sample bytes so a page-range subset can rescale without re-probing.
    pub bytes_per_page: f64,
}

impl SizeEstimate {
    /// Scales the cached sample estimate to `selected_pages` (matching `estimated_bytes`
    /// when `selected_pages == total_pages`).
    pub fn bytes_for_pages(self, selected_pages: u32, total_pages: u32) -> u64 {
        if self.estimated_bytes == 0 || selected_pages == 0 {
            return 0;
        }
        if selected_pages == total_pages {
            return self.estimated_bytes;
        }
        (self.bytes_per_page * f64::from(selected_pages)).round() as u64
    }
}

pub fn normalize_subsample(subsample: u32) -> u32 {
    subsample.max(1)
}

pub fn resulting_dpi(source_dpi: u32, subsample: u32) -> u32 {
    let dpi = if source_dpi == 0 {
        DEFAULT_SOURCE_DPI
    } else {
        source_dpi
    };
    let s = normalize_subsample(subsample);
    ((f64::from(dpi) / f64::from(s)).round() as u32).max(1)
}

/// Computes total source pixels for the full document or a 1-based `selected_pages` subset.
pub fn source_pixels(
    page_count: u32,
    source_dpi: u32,
    page_sizes: Option<&[PageMetric]>,
    selected_pages: Option<&[u32]>,
) -> u128 {
    let effective_count = selected_pages
        .filter(|pages| !pages.is_empty())
        .map_or(page_count, |pages| pages.len() as u32)
        .max(1);
    if let Some(sizes) = page_sizes {
        let sum: u128 = match selected_pages.filter(|pages| !pages.is_empty()) {
            Some(pages) => pages
                .iter()
                .filter_map(|&p| p.checked_sub(1).and_then(|idx| sizes.get(idx as usize)))
                .filter(|m| m.width > 0 && m.height > 0)
                .map(|m| u128::from(m.width).saturating_mul(u128::from(m.height)))
                .sum(),
            None => sizes
                .iter()
                .filter(|m| m.width > 0 && m.height > 0)
                .map(|m| u128::from(m.width).saturating_mul(u128::from(m.height)))
                .sum(),
        };
        if sum > 0 {
            return sum;
        }
    }
    let count = f64::from(effective_count);
    let dpi = f64::from(if source_dpi == 0 {
        DEFAULT_SOURCE_DPI
    } else {
        source_dpi
    });
    (count * dpi * dpi * FALLBACK_PAGE_AREA_SQ_IN).round() as u128
}

pub fn effective_pixels(total_source_pixels: u128, subsample: u32) -> u128 {
    let s = u128::from(normalize_subsample(subsample));
    total_source_pixels.div_ceil(s * s)
}

/// Aggregates source pixels and the smallest allowed direct subsample (`estimateDjvuPdfConversionSource`).
pub fn estimate_source(
    page_count: u32,
    source_dpi: u32,
    page_sizes: Option<&[PageMetric]>,
    selected_pages: Option<&[u32]>,
) -> SourceEstimate {
    let pixels = source_pixels(page_count, source_dpi, page_sizes, selected_pages);
    let recommended_subsample = PRESET_SUBSAMPLES
        .into_iter()
        .find(|&s| effective_pixels(pixels, s) <= DIRECT_EFFECTIVE_PIXEL_LIMIT)
        .unwrap_or(*PRESET_SUBSAMPLES.last().unwrap());
    SourceEstimate {
        source_pixels: pixels,
        recommended_subsample,
    }
}

/// Evaluates whether a direct-raster subsample is permitted (`evaluateDjvuPdfConversionPolicy`).
pub fn evaluate_policy(source: SourceEstimate, subsample: u32) -> PolicyDecision {
    let normalized = normalize_subsample(subsample);
    let eff = effective_pixels(source.source_pixels, normalized);
    PolicyDecision {
        subsample: normalized,
        recommended_subsample: source.recommended_subsample,
        effective_pixels: eff,
        is_allowed: normalized >= source.recommended_subsample
            || eff <= DIRECT_EFFECTIVE_PIXEL_LIMIT,
    }
}

/// Whether `preset` is allowed under `source`. Compact presets are always allowed.
pub fn preset_allowed(source: SourceEstimate, preset: Conversion) -> bool {
    preset.is_compact() || evaluate_policy(source, preset.subsample()).is_allowed
}

/// Recommended direct-raster subsample matching Stable `resolveRecommendedAdvancedDirectPresetValue`:
/// combines page-count defaults (`>= 700 -> 4`, `>= 250 -> 2`, else `1`) with the pixel-cap minimum.
pub fn recommended_direct_subsample(page_count: u32, source: SourceEstimate) -> u32 {
    let page_default = if page_count >= 700 {
        4
    } else if page_count >= 250 {
        2
    } else {
        1
    };
    page_default.max(source.recommended_subsample)
}

/// Picks the middle-third sample page matching Stable `estimateSizes.ts`.
pub fn sample_page_number(page_count: u32) -> u32 {
    let count = page_count.max(1);
    let third = (f64::from(count) * 0.33).floor() as u32;
    third.clamp(1, count)
}

/// Bounds a single sample probe by `ESTIMATE_MAX_SAMPLE_PIXELS` even on oversized scans.
pub fn bounded_sample_subsample(preset_subsample: u32, width: u32, height: u32) -> u32 {
    let preset = normalize_subsample(preset_subsample);
    let pixels = f64::from(width) * f64::from(height);
    if !pixels.is_finite() || pixels <= 0.0 {
        return preset;
    }
    let min_for_budget = (pixels / ESTIMATE_MAX_SAMPLE_PIXELS).sqrt().ceil() as u32;
    preset.max(min_for_budget.max(1))
}

/// Scales one measured sample PDF size to per-page and full-document byte estimates.
pub fn scale_sample_estimate(
    sample_bytes: u64,
    page_count: u32,
    sample_subsample: u32,
    preset_subsample: u32,
) -> (u64, f64) {
    let ratio = f64::from(normalize_subsample(sample_subsample))
        / f64::from(normalize_subsample(preset_subsample));
    let per_page = (sample_bytes as f64) * ratio * ratio;
    let total = (per_page * f64::from(page_count.max(1))).round() as u64;
    (total, per_page)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocInfoValue {
    page_count: u32,
    #[serde(default)]
    has_outline: bool,
    #[serde(default)]
    source_dpi: u32,
}

fn djvu_read_job(task: Value, components: &[String]) -> Value {
    let mut job = json!({
        "kind": "djvu-read",
        "options": { "task": task }
    });
    if !components.is_empty() {
        job["options"]["components"] = json!(components);
    }
    job
}

pub(crate) fn parse_doc_info(report: &Value) -> Result<(u32, u32, bool), Error> {
    let info: DocInfoValue = serde_json::from_value(report["value"].clone())
        .map_err(|err| Error::new("protocol", format!("Invalid DjVu doc-info reply: {err}")))?;
    if info.page_count == 0 {
        return Err(Error::new("djvu", "Invalid DjVu page count: 0"));
    }
    let dpi = if info.source_dpi == 0 {
        DEFAULT_SOURCE_DPI
    } else {
        info.source_dpi
    };
    Ok((info.page_count, dpi, info.has_outline))
}

pub(crate) fn parse_page_sizes(report: &Value) -> Option<Vec<PageMetric>> {
    let sizes: Vec<PageMetric> = serde_json::from_value(report["value"].clone()).ok()?;
    (!sizes.is_empty()).then_some(sizes)
}

pub(crate) fn has_readable_bookmarks(report: &Value, page_count: u32) -> bool {
    djvu::normalize_outline(&report["value"], Some(page_count))
        .map(|items| !items.is_empty())
        .unwrap_or(false)
}

/// Loads DjVu conversion metadata (`doc-info`, optional `outline`, best-effort `page-sizes`)
/// from a frozen snapshot of `source`. Cancels promptly when `stop` is triggered.
pub fn load_info(source: &Source, stop: &Stop) -> Result<DjvuConvertInfo, Error> {
    if source.components.is_none() {
        return Err(Error::new("djvu", "Not a DjVu document"));
    }
    let snap = source.snapshot(stop)?;
    let (_, doc_info_report) = process(
        source.owner,
        snap.inputs.clone(),
        djvu_read_job(json!({"op": "doc-info"}), &snap.components),
        stop,
        &mut |_, _| {},
    )?;
    let (page_count, source_dpi, has_outline) = parse_doc_info(&doc_info_report)?;

    snapshot::check(stop)?;
    let has_bookmarks = if has_outline {
        match process(
            source.owner,
            snap.inputs.clone(),
            djvu_read_job(json!({"op": "outline"}), &snap.components),
            stop,
            &mut |_, _| {},
        ) {
            Ok((_, outline_report)) => has_readable_bookmarks(&outline_report, page_count),
            Err(_) if stop.stopped() => {
                return Err(Error::new("cancelled", "DjVu info load stopped"));
            }
            Err(_) => false,
        }
    } else {
        false
    };

    snapshot::check(stop)?;
    let page_sizes = match process(
        source.owner,
        snap.inputs.clone(),
        djvu_read_job(json!({"op": "page-sizes"}), &snap.components),
        stop,
        &mut |_, _| {},
    ) {
        Ok((_, sizes_report)) => parse_page_sizes(&sizes_report),
        Err(_) if stop.stopped() => {
            return Err(Error::new("cancelled", "DjVu info load stopped"));
        }
        Err(_) => None,
    };

    Ok(DjvuConvertInfo {
        page_count,
        source_dpi,
        has_bookmarks,
        page_sizes,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct EstimateKey {
    path: PathBuf,
    revision: String,
    page_count: u32,
    components: Vec<(String, PathBuf, String)>,
}

impl EstimateKey {
    fn from_source(source: &Source, page_count: u32) -> Self {
        let components = source
            .components
            .as_deref()
            .map(|items| {
                items
                    .iter()
                    .map(|(component, fact)| {
                        (component.name.clone(), component.path.clone(), fact.clone())
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            path: source.grant.path.clone(),
            revision: source.grant.fact(),
            page_count,
            components,
        }
    }
}

/// Lazily estimates direct-raster PDF sizes for subsamples `[1, 2, 4]`. The last answer is kept for a
/// dialog that opens again on the same file.
pub fn estimate_sizes(
    source: &Source,
    info: &DjvuConvertInfo,
    stop: &Stop,
) -> Result<Vec<SizeEstimate>, Error> {
    if source.components.is_none() {
        return Err(Error::new("djvu", "Not a DjVu document"));
    }
    let page_count = info.page_count.max(1);
    static LAST: Mutex<Option<(EstimateKey, Vec<SizeEstimate>)>> = Mutex::new(None);
    let last = || LAST.lock().unwrap_or_else(PoisonError::into_inner);
    let key = EstimateKey::from_source(source, page_count);
    if let Some((_, estimates)) = last().as_ref().filter(|(of, _)| *of == key) {
        return Ok(estimates.clone());
    }
    let estimates = compute_estimates(source, info, stop)?;
    *last() = Some((key, estimates.clone()));
    Ok(estimates)
}

fn compute_estimates(
    source: &Source,
    info: &DjvuConvertInfo,
    stop: &Stop,
) -> Result<Vec<SizeEstimate>, Error> {
    snapshot::check(stop)?;
    let page_count = info.page_count.max(1);
    let sample_page = sample_page_number(page_count);
    let snap = source.snapshot(stop)?;

    let (sample_w, sample_h) = info
        .page_sizes
        .as_deref()
        .and_then(|sizes| sizes.get((sample_page - 1) as usize))
        .map(|m| (m.width, m.height))
        .unwrap_or_else(|| {
            // Fall back to probing just the sample page if page_sizes was unavailable.
            let probe = process(
                source.owner,
                snap.inputs.clone(),
                djvu_read_job(
                    json!({"op": "page-info", "pageNumber": sample_page}),
                    &snap.components,
                ),
                stop,
                &mut |_, _| {},
            );
            probe
                .ok()
                .and_then(|(_, report)| {
                    let w = report["value"]["width"].as_u64()? as u32;
                    let h = report["value"]["height"].as_u64()? as u32;
                    Some((w, h))
                })
                .unwrap_or((0, 0))
        });

    estimate_presets(page_count, (sample_w, sample_h), |subsample| {
        snapshot::check(stop)?;
        let mut job = json!({
            "kind": "djvu-to-pdf",
            "options": {
                "pdfStrategy": "direct",
                "subsample": subsample,
                "pageNumbers": [sample_page],
                "preserveBookmarks": false,
                "reportSourceText": false,
                "maxOutputBytes": i32::MAX,
                "resumable": false
            }
        });
        if !snap.components.is_empty() {
            job["options"]["components"] = json!(snap.components);
        }
        match run_job(source.owner, snap.inputs.clone(), job, stop, &mut |_, _| {}) {
            Ok((output, _)) => Ok(fs::metadata(&output.path).map_or(0, |meta| meta.len())),
            Err(error) if stop.stopped() || error.code == "cancelled" => {
                Err(Error::new("cancelled", "DjVu estimate cancelled"))
            }
            Err(_) => Ok(0),
        }
    })
}

/// The estimate for each preset. Presets that the pixel cap brings to one subsample share its `sample`,
/// which answers the bytes of the sample page.
fn estimate_presets(
    page_count: u32,
    (width, height): (u32, u32),
    mut sample: impl FnMut(u32) -> Result<u64, Error>,
) -> Result<Vec<SizeEstimate>, Error> {
    let mut made = None;
    let mut estimates = Vec::with_capacity(PRESET_SUBSAMPLES.len());
    for subsample in PRESET_SUBSAMPLES {
        let bounded = bounded_sample_subsample(subsample, width, height);
        let bytes = match made {
            Some((of, bytes)) if of == bounded => bytes,
            _ => sample(bounded)?,
        };
        made = Some((bounded, bytes));
        let (estimated_bytes, bytes_per_page) =
            scale_sample_estimate(bytes, page_count, bounded, subsample);
        estimates.push(SizeEstimate {
            subsample,
            estimated_bytes,
            bytes_per_page,
        });
    }
    Ok(estimates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_matches_stable_8b_pixel_cap_and_page_count_recommendations() {
        let metric = PageMetric {
            width: 2000,
            height: 4000,
            dpi: 300,
        };
        let pages_1000 = vec![metric; 1000];
        let src_1000 = estimate_source(1000, 300, Some(&pages_1000), None);
        assert_eq!(src_1000.source_pixels, 8_000_000_000);
        assert_eq!(src_1000.recommended_subsample, 1);
        assert!(preset_allowed(src_1000, Conversion::Original));
        assert!(preset_allowed(src_1000, Conversion::Half));
        assert!(preset_allowed(src_1000, Conversion::Quarter));
        // Page-count >= 700 recommends subsample 4 even when pixel cap allows 1.
        assert_eq!(recommended_direct_subsample(1000, src_1000), 4);
        assert_eq!(recommended_direct_subsample(700, src_1000), 4);
        assert_eq!(recommended_direct_subsample(250, src_1000), 2);
        assert_eq!(recommended_direct_subsample(249, src_1000), 1);

        let pages_1001 = vec![metric; 1001];
        let src_1001 = estimate_source(1001, 300, Some(&pages_1001), None);
        assert_eq!(src_1001.source_pixels, 8_008_000_000);
        assert_eq!(src_1001.recommended_subsample, 2);
        assert!(!preset_allowed(src_1001, Conversion::Original));
        assert!(preset_allowed(src_1001, Conversion::Half));
        assert!(preset_allowed(src_1001, Conversion::Quarter));
        assert!(preset_allowed(src_1001, Conversion::CompactArchival));
        // Pixel-cap recommendation (2) beats small page count (< 250) default (1).
        assert_eq!(recommended_direct_subsample(100, src_1001), 2);

        // Selecting a 10-page subset of the 1001-page DjVu keeps Full Quality allowed.
        let subset: Vec<u32> = (1..=10).collect();
        let src_subset = estimate_source(1001, 300, Some(&pages_1001), Some(&subset));
        assert_eq!(src_subset.source_pixels, 80_000_000);
        assert_eq!(src_subset.recommended_subsample, 1);
        assert!(preset_allowed(src_subset, Conversion::Original));

        // Fallback when page_sizes is None uses 8.5x11 sq in * dpi^2 * page_count.
        let fallback = estimate_source(10, 0, None, None);
        let expected = (10.0 * 300.0 * 300.0 * 8.5 * 11.0_f64).round() as u128;
        assert_eq!(fallback.source_pixels, expected);
    }

    #[test]
    fn estimator_math_matches_stable_sample_page_pixel_cap_and_dpi_rounding() {
        assert_eq!(sample_page_number(1), 1);
        assert_eq!(sample_page_number(2), 1);
        assert_eq!(sample_page_number(3), 1);
        assert_eq!(sample_page_number(10), 3);
        assert_eq!(sample_page_number(100), 33);

        // Normal 300 DPI page (~8.4M px <= 12M px) uses preset subsample unchanged.
        assert_eq!(bounded_sample_subsample(1, 2550, 3300), 1);
        assert_eq!(bounded_sample_subsample(2, 2550, 3300), 2);
        // Oversized 6000x8000 = 48M px -> sqrt(48/12) = 2 -> subsample 1 clamped to 2.
        assert_eq!(bounded_sample_subsample(1, 6000, 8000), 2);
        assert_eq!(bounded_sample_subsample(4, 6000, 8000), 4);

        // Scaling back from clamped subsample 2 for preset 1 multiplies by (2/1)^2 = 4.
        let (total, per_page) = scale_sample_estimate(50_000, 10, 2, 1);
        assert_eq!(per_page, 200_000.0);
        assert_eq!(total, 2_000_000);

        let est = SizeEstimate {
            subsample: 1,
            estimated_bytes: total,
            bytes_per_page: per_page,
        };
        assert_eq!(resulting_dpi(150, 4), 38); // Math.round(150 / 4) = 38
        assert_eq!(est.bytes_for_pages(10, 10), 2_000_000);
        assert_eq!(est.bytes_for_pages(3, 10), 600_000);
    }

    #[test]
    fn parses_doc_info_page_sizes_and_outline_replies() {
        let doc_info = json!({"value": {"pageCount": 12, "sourceDpi": 0, "hasOutline": true}});
        assert_eq!(parse_doc_info(&doc_info).unwrap(), (12, 300, true));

        let bad_info = json!({"value": {"pageCount": 0, "sourceDpi": 300, "hasOutline": false}});
        assert!(parse_doc_info(&bad_info).is_err());

        let sizes = json!({"value": [
            {"width": 640, "height": 480, "dpi": 72},
            {"width": 512, "height": 512, "dpi": 300}
        ]});
        assert_eq!(
            parse_page_sizes(&sizes).unwrap(),
            vec![
                PageMetric {
                    width: 640,
                    height: 480,
                    dpi: 72
                },
                PageMetric {
                    width: 512,
                    height: 512,
                    dpi: 300
                }
            ]
        );

        let outline = json!({"value": {
            "raw": [{"title": "Ch 1", "url": "#1", "children": []}],
            "pageComponents": {},
            "pageCount": 12
        }});
        assert!(has_readable_bookmarks(&outline, 12));
        let empty_outline = json!({"value": {"raw": [], "pageComponents": {}, "pageCount": 12}});
        assert!(!has_readable_bookmarks(&empty_outline, 12));
    }

    #[test]
    fn presets_of_one_subsample_share_one_sample() {
        // A page of a book scanned at 600 dpi.
        let mut made = Vec::new();
        let estimates = estimate_presets(10, (4960, 7016), |subsample| {
            made.push(subsample);
            Ok(400_000 / u64::from(subsample * subsample))
        })
        .unwrap();
        assert_eq!(made, [2, 4]);
        let bytes = estimates.iter().map(|estimate| estimate.estimated_bytes);
        assert_eq!(bytes.collect::<Vec<_>>(), [4_000_000, 1_000_000, 250_000]);
    }

    #[test]
    fn estimate_key_tracks_indirect_djvu_components() {
        use crate::engine::ComponentGrant;
        use std::sync::Arc;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let index = root.join("index.djvu");
        std::fs::write(&index, b"index").unwrap();
        let base = crate::output::tests::local_source(&root, index);
        let p1 = root.join("low-dpi.djvu");
        let p2 = root.join("high-dpi.djvu");

        let make_source = |fact_p1: &str| {
            let mut source = Source {
                preview: None,
                originals: Vec::new(),
                grant: base.grant.clone(),
                destination: base.destination.clone(),
                lease: None,
                edits: None,
                components: Some(Arc::from([
                    (
                        ComponentGrant {
                            name: "low-dpi.djvu".into(),
                            path: p1.clone(),
                        },
                        fact_p1.to_owned(),
                    ),
                    (
                        ComponentGrant {
                            name: "high-dpi.djvu".into(),
                            path: p2.clone(),
                        },
                        "fact-p2-v1".to_owned(),
                    ),
                ])),
                total: 2,
                owner: base.owner,
                store: base.store.clone(),
            };
            let _ = &mut source;
            source
        };

        let key_v1 = EstimateKey::from_source(&make_source("fact-p1-v1"), 2);
        let key_v1_same = EstimateKey::from_source(&make_source("fact-p1-v1"), 2);
        let key_v2 = EstimateKey::from_source(&make_source("fact-p1-v2"), 2);
        assert_eq!(key_v1, key_v1_same);
        assert_ne!(
            key_v1, key_v2,
            "changed sidecar component fact must produce a distinct estimate key"
        );
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_loads_bundled_and_indirect_djvu_info_and_estimates_sizes() {
        use crate::{engine::ComponentGrant, store::witness};
        use std::path::Path;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();

        // 1. Bundled DjVu with outline bookmarks: metadata + real direct-raster size estimation.
        let bookmarked =
            crate::output::tests::fixture_source(&root, "djvu/sources/bookmark-component-ids.djvu");
        let info = load_info(&bookmarked, &Stop::default()).unwrap();
        assert!(info.page_count >= 1);
        assert!(info.source_dpi > 0);
        assert!(
            info.has_bookmarks,
            "bookmark-component-ids.djvu must report readable bookmarks"
        );
        assert_eq!(
            info.page_sizes.as_ref().map(Vec::len),
            Some(info.page_count as usize)
        );

        let estimates = estimate_sizes(&bookmarked, &info, &Stop::default()).unwrap();
        assert_eq!(estimates.len(), 3);
        for (est, &sub) in estimates.iter().zip(PRESET_SUBSAMPLES.iter()) {
            assert_eq!(est.subsample, sub);
            assert!(
                est.estimated_bytes > 0,
                "subsample {sub} must produce a non-zero estimate"
            );
        }
        // Second call returns cached result identically.
        let cached = estimate_sizes(&bookmarked, &info, &Stop::default()).unwrap();
        assert_eq!(cached, estimates);

        // 2. Indirect DjVu with granted sibling components.
        let mut indirect =
            crate::output::tests::fixture_source(&root, "djvu/sources/indirect/index.djvu");
        let components = ["low-dpi.djvu", "high-dpi.djvu"].map(|name| {
            let path = root.join(name);
            let original = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/djvu/sources/indirect")
                .join(name);
            fs::copy(original, &path).unwrap();
            let fact = witness::path_fact(&path).unwrap().unwrap();
            (
                ComponentGrant {
                    name: name.into(),
                    path,
                },
                fact,
            )
        });
        indirect.components = Some(Arc::from(components));
        let ind_info = load_info(&indirect, &Stop::default()).unwrap();
        assert_eq!(ind_info.page_count, 2);
        assert!(!ind_info.has_bookmarks);
        assert_eq!(
            ind_info.page_sizes,
            Some(vec![
                PageMetric {
                    width: 640,
                    height: 480,
                    dpi: 72
                },
                PageMetric {
                    width: 512,
                    height: 512,
                    dpi: 300
                },
            ])
        );
    }
}
