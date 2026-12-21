//! The engine's scan jobs (appendix B, ScanDetect and ScanConvert), driven as Electron's
//! `scanSession.ts` drives them, each through the process's job supervisor (M19):
//!
//! - **Detection** (`scan-detect`, resumable) measures every page and leaves a records file: a table of
//!   little-endian offsets, then one JSON record per page. The records belong to the bytes and the
//!   detection signature they were measured under ([`Records::fits`]); nothing else may use them.
//! - **Preview** (`scan-convert` with `preview`) renders one page twice, the original and then the
//!   cleaned outputs, with the records when they fit and without them otherwise.
//!
//! A stop ends a job with nothing: no records, no preview. Every input is a path the caller holds a
//! lease on for the job's length.
use super::settings::{Half, Options, OutputMode, PerHalf, Rect};
use crate::{
    engine,
    jobs::{self, OwnerId, Spec, Stop, Supervisor},
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// `IScanCleanupDetectionResult['classification']`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Single,
    Offcut,
    Spread,
}

impl Layout {
    fn parse(id: &str) -> Option<Self> {
        Some(match id {
            "single-uncut-page" => Self::Single,
            "page-with-offcut" => Self::Offcut,
            "two-page-spread" => Self::Spread,
            _ => return None,
        })
    }
}

/// `IScanCleanupCohortConflict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CohortConflict {
    pub expected_single: bool,
}

/// `IScanCleanupKeepHalfSuggestion`: a verified cut that isolates content on one half.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SuggestedKeepHalf {
    pub side: Half,
    pub cutter_ratio: f64,
}

/// Which axes of the matched page size an output affects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeReviewAxes {
    Width,
    Height,
    Both,
}

impl SizeReviewAxes {
    fn parse(id: &str) -> Option<Self> {
        Some(match id {
            "width" => Self::Width,
            "height" => Self::Height,
            "both" => Self::Both,
            _ => return None,
        })
    }
}

/// Role of an output in the matched-size review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeReviewRole {
    SetsSize,
    OversizedPeer,
    FittedToCanvas,
}

impl SizeReviewRole {
    fn parse(id: &str) -> Option<Self> {
        Some(match id {
            "sets-size" => Self::SetsSize,
            "oversized-peer" => Self::OversizedPeer,
            "fitted-to-canvas" => Self::FittedToCanvas,
            _ => return None,
        })
    }

    pub fn rank(self) -> u8 {
        match self {
            Self::SetsSize => 0,
            Self::OversizedPeer => 1,
            Self::FittedToCanvas => 2,
        }
    }
}

/// One output's material effect on the matched page size (`IScanCleanupMatchedSizeReviewEntry`).
#[derive(Clone, Debug, PartialEq)]
pub struct MatchedSizeEntry {
    pub page: u32,
    pub half: Half,
    pub axes: SizeReviewAxes,
    pub role: SizeReviewRole,
    pub width_points: f64,
    pub height_points: f64,
}

/// Document-level matched-size review reported by `scan-detect` (`IScanCleanupMatchedSizeReview`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MatchedSizeReview {
    pub settled: bool,
    pub entries: Vec<MatchedSizeEntry>,
    pub total_count: usize,
}

impl MatchedSizeReview {
    pub fn from_value(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let settled = obj.get("settled").and_then(Value::as_bool).unwrap_or(false);
        let entries = obj
            .get("entries")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let page = item["pageNumber"]
                            .as_u64()
                            .and_then(|n| u32::try_from(n).ok())?;
                        let half = match item["half"].as_str()? {
                            "whole" | "full" => Half::Full,
                            "left" => Half::Left,
                            "right" => Half::Right,
                            _ => return None,
                        };
                        let axes = SizeReviewAxes::parse(item["axes"].as_str()?)?;
                        let role = SizeReviewRole::parse(item["role"].as_str()?)?;
                        Some(MatchedSizeEntry {
                            page,
                            half,
                            axes,
                            role,
                            width_points: item["widthPoints"].as_f64().unwrap_or(0.0),
                            height_points: item["heightPoints"].as_f64().unwrap_or(0.0),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let total_count = obj
            .get("totalCount")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(entries.len());
        Some(Self {
            settled,
            entries,
            total_count,
        })
    }

    pub fn entry_for(&self, page: u32) -> Option<&MatchedSizeEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.page == page)
            .min_by_key(|entry| entry.role.rank())
    }
}

/// What the review shows of one page's detection record.
#[derive(Clone, Debug, PartialEq)]
pub struct PageRecord {
    pub page: u32,
    pub layout: Layout,
    pub confidence: f64,
    pub recommended: Option<OutputMode>,
    /// `recommendedOutputModeReason`, such as `blank`.
    pub reason: Option<String>,
    /// The turn the page plan was measured at, and its measured boxes and cut on that turn.
    pub rotation: u16,
    pub content: PerHalf<Rect>,
    pub cut: Option<f64>,
    /// The sheet was kept whole although its cohort expects otherwise (`cohortConflict`).
    pub conflict: bool,
    pub cohort_conflict: Option<CohortConflict>,
    pub decision_basis: Option<String>,
    pub text_axis_sideways: bool,
    pub suggested_keep_half: Option<SuggestedKeepHalf>,
}

impl PageRecord {
    fn read(value: &Value, page: u32) -> Result<Self, engine::Error> {
        let invalid = || engine::Error::new("protocol", "a scan record does not read");
        if value["pageNumber"].as_u64() != Some(u64::from(page)) {
            return Err(invalid());
        }
        let plan = &value["pagePlanEvidence"];
        let rotation = plan["rotationDegrees"].as_u64().unwrap_or(0) as u16;
        let mut content = PerHalf::default();
        if let Some(outputs) = plan["outputs"].as_object() {
            for (half, output) in outputs {
                if let (Some(half), Ok(rect)) = (
                    Half::parse(half),
                    serde_json::from_value::<Rect>(output["contentBox"].clone()),
                ) {
                    content.set(half, Some(rect));
                }
            }
        }
        let cohort_conflict = value["cohortConflict"]
            .as_object()
            .map(|conflict| CohortConflict {
                expected_single: conflict
                    .get("expectedClassification")
                    .and_then(Value::as_str)
                    == Some("single"),
            });
        let suggested_keep_half = value["suggestedKeepHalf"].as_object().and_then(|keep| {
            let side = match keep.get("side").and_then(Value::as_str)? {
                "left" => Half::Left,
                "right" => Half::Right,
                _ => return None,
            };
            let cutter_ratio = keep.get("cutterRatio").and_then(Value::as_f64)?;
            Some(SuggestedKeepHalf { side, cutter_ratio })
        });
        Ok(Self {
            page,
            layout: value["classification"]
                .as_str()
                .and_then(Layout::parse)
                .ok_or_else(invalid)?,
            confidence: value["confidence"].as_f64().unwrap_or(0.0),
            recommended: serde_json::from_value(value["recommendedOutputMode"].clone()).ok(),
            reason: value["recommendedOutputModeReason"]
                .as_str()
                .map(str::to_owned),
            rotation,
            content,
            cut: plan["automaticSplit"]["xNormalized"].as_f64(),
            conflict: cohort_conflict.is_some(),
            cohort_conflict,
            decision_basis: value["layoutDecisionBasis"].as_str().map(str::to_owned),
            text_axis_sideways: value["textAxis"]["sideways"].as_bool().unwrap_or(false),
            suggested_keep_half,
        })
    }

    pub fn blank(&self) -> bool {
        self.reason.as_deref() == Some("blank")
    }
}

/// What the views read: the bytes a job reads and how they are named for the records they leave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Basis {
    pub input: PathBuf,
    /// The document's generation of bytes when they were read.
    pub generation: u64,
}

/// A finished detection: its records file, kept in job scratch while this lives, and what it read.
pub struct Records {
    output: jobs::Output,
    pub basis: Basis,
    /// The detection signature of the options it measured under.
    pub detection: String,
    /// The calibration signature of `summary`.
    pub calibration: String,
    /// `placementAnchorSummary`, the document's ink placement calibration.
    pub summary: Value,
    /// `matchedSizeReview`, the settled matched-size review from detection.
    pub matched_size_review: Option<MatchedSizeReview>,
    pub pages: Vec<PageRecord>,
}

impl Records {
    pub fn path(&self) -> &Path {
        &self.output.path
    }

    /// Whether these records were measured on `basis` under `options`: only then may a preview or a
    /// run read them. A later change of either makes them stale, never partly current.
    pub fn fits(&self, basis: &Basis, options: &Options) -> bool {
        self.basis == *basis && self.detection == options.detection_signature()
    }

    pub fn page(&self, page: u32) -> Option<&PageRecord> {
        self.pages.get(page.checked_sub(1)? as usize)
    }

    pub fn size_review(&self, page: u32) -> Option<&MatchedSizeEntry> {
        self.matched_size_review
            .as_ref()
            .filter(|review| review.settled)
            .and_then(|review| review.entry_for(page))
    }

    /// The `review` a preview or a run sends with the records: the calibration only while it was
    /// made for the same placement choices.
    fn review(&self, options: &Options) -> Value {
        let mut review = json!({"layoutDetectionComplete": true});
        if self.calibration == options.calibration_signature() {
            review["placementAnchorSummary"] = self.summary.clone();
        }
        review
    }
}

/// Reads every record of a detection's output file (`scanSession.ts` `range`).
fn read_records(path: &Path, count: u32) -> Result<Vec<PageRecord>, engine::Error> {
    let invalid = |what: &str| engine::Error::new("protocol", format!("scan records: {what}"));
    let io = |error: std::io::Error| engine::Error::new("io", error.to_string());
    let mut file = File::open(path).map_err(io)?;
    let length = file.metadata().map_err(io)?.len();
    let table_len = (u64::from(count) + 1) * 8;
    if table_len > length {
        return Err(invalid("truncated table"));
    }
    let mut table = vec![0u8; table_len as usize];
    file.read_exact(&mut table).map_err(io)?;
    let offsets: Vec<u64> = table
        .as_chunks::<8>()
        .0
        .iter()
        .map(|chunk| u64::from_le_bytes(*chunk))
        .collect();
    if offsets[0] != table_len {
        return Err(invalid("table start"));
    }
    let mut pages = Vec::with_capacity(count as usize);
    for (index, pair) in offsets.windows(2).enumerate() {
        let (start, end) = (pair[0], pair[1]);
        if end <= start || end > length || end - start > 32 * 1024 * 1024 {
            return Err(invalid("record length"));
        }
        file.seek(SeekFrom::Start(start)).map_err(io)?;
        let mut data = vec![0u8; (end - start) as usize];
        file.read_exact(&mut data).map_err(io)?;
        let value: Value = serde_json::from_slice(&data).map_err(|_| invalid("record JSON"))?;
        pages.push(PageRecord::read(&value, index as u32 + 1)?);
    }
    Ok(pages)
}

/// Runs detection of every page of `basis` under `options`. `progress` hears pages done of all.
pub fn detect(
    supervisor: &Supervisor,
    owner: OwnerId,
    basis: Basis,
    options: &Options,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<Records, Option<engine::Error>> {
    let settings = options.engine_settings();
    let (output, report) = supervisor.run(
        Spec {
            owner,
            job: json!({"kind": "scan-detect", "options": {"settings": settings}}),
            inputs: vec![basis.input.clone()],
            resumable: true,
        },
        stop,
        progress,
    )?;
    let output = output.ok_or_else(|| {
        Some(engine::Error::new(
            "protocol",
            "scan detection wrote no records",
        ))
    })?;
    let count = report["pageCount"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| Some(engine::Error::new("protocol", "scan detection page count")))?;
    let pages = read_records(&output.path, count).map_err(Some)?;
    if stop.stopped() {
        return Err(None);
    }
    Ok(Records {
        output,
        basis,
        detection: options.detection_signature(),
        calibration: options.calibration_signature(),
        summary: report["placementAnchorSummary"].clone(),
        matched_size_review: MatchedSizeReview::from_value(&report["matchedSizeReview"]),
        pages,
    })
}

/// One cleaned output of a previewed page: the engine's metadata and its image.
pub struct PreviewOutput {
    pub metadata: Value,
    pub image: image::RgbaImage,
}

impl PreviewOutput {
    /// The output as its page shows it: the cleaned raster at its placement on the output's canvas
    /// (`canvasWidthPx` × `canvasHeightPx`, placed at `placementOffsetXPx`, `placementOffsetYPx`), white
    /// around it and clipped to the canvas, as Electron's preview frame composes it.
    pub fn composed(&self) -> image::RgbaImage {
        let m = &self.metadata;
        let size = |key: &str, fallback: u32| {
            m[key]
                .as_f64()
                .filter(|v| *v >= 1.0)
                .map_or(fallback, |v| v.round() as u32)
        };
        let (width, height) = (
            size("canvasWidthPx", self.image.width()),
            size("canvasHeightPx", self.image.height()),
        );
        let offset = |key: &str| m[key].as_f64().unwrap_or(0.0).round() as i64;
        let mut canvas =
            image::RgbaImage::from_pixel(width, height, image::Rgba([255, 255, 255, 255]));
        image::imageops::overlay(
            &mut canvas,
            &self.image,
            offset("placementOffsetXPx"),
            offset("placementOffsetYPx"),
        );
        canvas
    }

    pub fn half(&self) -> Half {
        self.metadata["half"]
            .as_str()
            .and_then(Half::parse)
            .unwrap_or(Half::Full)
    }
}

/// The cleaned half of a previewed page (`previewStage = "cleaned"`), reusable with a cached raw original.
pub struct CleanedPreview {
    pub page_metadata: Value,
    pub outputs: Vec<PreviewOutput>,
    /// The detection records it used were current: its geometry is the review's, not provisional.
    pub detected: bool,
}

/// A previewed page: the original as the engine reads it and the cleaned outputs.
#[cfg(test)]
#[allow(dead_code)]
pub struct Preview {
    /// The original, unturned, at the engine's analysis resolution.
    pub original: image::RgbaImage,
    pub page_metadata: Value,
    pub outputs: Vec<PreviewOutput>,
    /// The detection records it used were current: its geometry is the review's, not provisional.
    pub detected: bool,
}

fn decode(bytes: &[u8]) -> Result<image::RgbaImage, engine::Error> {
    image::load_from_memory(bytes)
        .map(|image| image.into_rgba8())
        .map_err(|_| engine::Error::new("protocol", "a scan preview image does not decode"))
}

fn read_range(path: &Path, start: u64, len: u64) -> Result<Vec<u8>, engine::Error> {
    let io = |error: std::io::Error| engine::Error::new("io", error.to_string());
    let mut file = File::open(path).map_err(io)?;
    file.seek(SeekFrom::Start(start)).map_err(io)?;
    let mut data = vec![0u8; len as usize];
    file.read_exact(&mut data).map_err(io)?;
    Ok(data)
}

/// The engine job of one preview stage, as `scanSession.ts` `preview` sends it.
pub fn preview_job(options: &Options, records: Option<&Records>, page: u32, stage: &str) -> Value {
    preview_job_with_detail(options, records, page, stage, None)
}

/// The engine job of one preview stage, with an optional zoomed detail viewport request (`review.detail`).
pub fn preview_job_with_detail(
    options: &Options,
    records: Option<&Records>,
    page: u32,
    stage: &str,
    detail: Option<&Value>,
) -> Value {
    let mut review = records.map_or_else(
        || json!({"layoutDetectionComplete": false}),
        |records| records.review(options),
    );
    if let Some(detail) = detail {
        review["detail"] = detail.clone();
    }
    json!({"kind": "scan-convert", "options": {
        "settings": options.engine_settings(),
        "preview": page,
        "previewStage": stage,
        "detection": records.is_some(),
        "review": review,
    }})
}

/// Parameters for a single-page preview request (`preview_raw` / `preview_cleaned`).
pub struct PreviewRequest<'a> {
    pub basis: &'a Basis,
    pub options: &'a Options,
    pub records: Option<&'a Records>,
    pub page: u32,
    pub detail: Option<&'a Value>,
}

/// Renders only the raw unturned original of `page` (`previewStage = "raw"`, PR-S13).
pub fn preview_raw(
    supervisor: &Supervisor,
    owner: OwnerId,
    request: &PreviewRequest<'_>,
    stop: &Stop,
) -> Result<image::RgbaImage, Option<engine::Error>> {
    let records = request
        .records
        .filter(|records| records.fits(request.basis, request.options));
    let mut inputs = vec![request.basis.input.clone()];
    inputs.extend(records.map(|records| records.path().to_path_buf()));
    let protocol = |what: &str| {
        Some(engine::Error::new(
            "protocol",
            format!("scan preview: {what}"),
        ))
    };
    let (raw, report) = supervisor.run(
        Spec {
            owner,
            job: preview_job(request.options, records, request.page, "raw"),
            inputs,
            resumable: false,
        },
        stop,
        &mut |_, _| {},
    )?;
    let raw = raw.ok_or_else(|| protocol("no original"))?;
    let length = report["preview"]["rawLength"]
        .as_u64()
        .ok_or_else(|| protocol("original length"))?;
    let original = decode(&read_range(&raw.path, 0, length).map_err(Some)?).map_err(Some)?;
    if stop.stopped() {
        return Err(None);
    }
    Ok(original)
}

/// Renders only the cleaned outputs of `page` (`previewStage = "cleaned"`, PR-S12/S13), optionally
/// requesting high-DPI detail tiles for `request.detail`.
pub fn preview_cleaned(
    supervisor: &Supervisor,
    owner: OwnerId,
    request: &PreviewRequest<'_>,
    stop: &Stop,
) -> Result<CleanedPreview, Option<engine::Error>> {
    let records = request
        .records
        .filter(|records| records.fits(request.basis, request.options));
    let mut inputs = vec![request.basis.input.clone()];
    inputs.extend(records.map(|records| records.path().to_path_buf()));
    let protocol = |what: &str| {
        Some(engine::Error::new(
            "protocol",
            format!("scan preview: {what}"),
        ))
    };
    let (cleaned, report) = supervisor.run(
        Spec {
            owner,
            job: preview_job_with_detail(
                request.options,
                records,
                request.page,
                "cleaned",
                request.detail,
            ),
            inputs,
            resumable: false,
        },
        stop,
        &mut |_, _| {},
    )?;
    let cleaned = cleaned.ok_or_else(|| protocol("no cleaned page"))?;
    let preview = &report["preview"];
    let mut start = preview["rawLength"].as_u64().unwrap_or(0);
    let mut outputs = Vec::new();
    for output in preview["outputs"].as_array().into_iter().flatten() {
        let length = output["length"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| protocol("output length"))?;
        if output["metadata"]["outputMode"] == "auto" {
            return Err(protocol("unresolved output mode"));
        }
        let image =
            decode(&read_range(&cleaned.path, start, length).map_err(Some)?).map_err(Some)?;
        start += length;
        outputs.push(PreviewOutput {
            metadata: output["metadata"].clone(),
            image,
        });
    }
    if stop.stopped() {
        return Err(None);
    }
    Ok(CleanedPreview {
        page_metadata: preview["pageMetadata"].clone(),
        outputs,
        detected: records.is_some(),
    })
}

/// Previews `page`: the original, then the cleaned outputs. `records` must fit `basis` and `options`.
#[cfg(test)]
pub fn preview(
    supervisor: &Supervisor,
    owner: OwnerId,
    basis: &Basis,
    options: &Options,
    records: Option<&Records>,
    page: u32,
    stop: &Stop,
) -> Result<Preview, Option<engine::Error>> {
    let request = PreviewRequest {
        basis,
        options,
        records,
        page,
        detail: None,
    };
    let original = preview_raw(supervisor, owner, &request, stop)?;
    let cleaned = preview_cleaned(supervisor, owner, &request, stop)?;
    Ok(Preview {
        original,
        page_metadata: cleaned.page_metadata,
        outputs: cleaned.outputs,
        detected: cleaned.detected,
    })
}

/// `SCAN_CLEANUP_SUMMARY_SCHEMA`: what a run reports about its output.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub input_pages: u32,
    pub output_pages: u32,
    pub spreads_split: u32,
    pub offcuts_discarded: u32,
    pub excluded_pages: u32,
    pub blank_pages_skipped: u32,
    #[serde(default)]
    pub source_text_omission: Option<Omission>,
    #[serde(default)]
    pub accessibility_tags_removed: Option<bool>,
    #[serde(default)]
    pub source_layers_reconstructed: Option<bool>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl Summary {
    /// Whether the cleaned output lost source content (source text, accessibility tags, or compact
    /// layers) and therefore warrants a warning-level completion notice (PR-S15).
    pub fn lost_source_content(&self) -> bool {
        self.source_text_omission
            .as_ref()
            .is_some_and(|o| o.count > 0)
            || self.accessibility_tags_removed == Some(true)
            || self.source_layers_reconstructed == Some(true)
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub struct Omission {
    pub count: u32,
    #[serde(default)]
    pub pages: Vec<u32>,
}

/// A cleaned document the engine wrote and the run checked. Its file lives in job scratch until dropped.
pub struct Cleaned {
    pub output: jobs::Output,
    pub summary: Summary,
}

/// The engine job of a run, as `scanSession.ts` `start` sends it: every page, or the chosen ones.
pub fn convert_job(options: &Options, records: &Records, pages: Option<&[u32]>) -> Value {
    let mut job = json!({"kind": "scan-convert", "options": {
        "settings": options.engine_settings(),
        "detection": true,
        "review": records.review(options),
    }});
    if let Some(pages) = pages {
        job["options"]["pages"] = json!(pages);
    }
    job
}

/// What a cleanup reads: the bytes, the choices, the detection records that fit them, and the pages
/// (every page when none).
pub struct Cleanup<'a> {
    pub basis: &'a Basis,
    pub options: &'a Options,
    pub records: &'a Records,
    pub pages: Option<&'a [u32]>,
}

/// Runs `cleanup`. The candidate is checked before it is offered: its page count is the summary's,
/// read back by a separate engine call.
pub fn convert(
    supervisor: &Supervisor,
    owner: OwnerId,
    cleanup: Cleanup<'_>,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<Cleaned, Option<engine::Error>> {
    let Cleanup {
        basis,
        options,
        records,
        pages,
    } = cleanup;
    let protocol = |what: &str| {
        Some(engine::Error::new(
            "protocol",
            format!("scan cleanup: {what}"),
        ))
    };
    if !records.fits(basis, options) {
        return Err(Some(engine::Error::new(
            "stale",
            "the detection no longer fits",
        )));
    }
    let (output, report) = supervisor.run(
        Spec {
            owner,
            job: convert_job(options, records, pages),
            inputs: vec![basis.input.clone(), records.path().to_path_buf()],
            resumable: true,
        },
        stop,
        progress,
    )?;
    let output = output.ok_or_else(|| protocol("no output"))?;
    let summary: Summary =
        serde_json::from_value(report["summary"].clone()).map_err(|_| protocol("summary"))?;
    let read = engine::read_page_sizes(&output.path).map_err(Some)?;
    if read.page_count != summary.output_pages || summary.output_pages == 0 {
        return Err(protocol("page count"));
    }
    if stop.stopped() {
        return Err(None);
    }
    Ok(Cleaned { output, summary })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_without_records_says_detection_is_open() {
        let job = preview_job(&Options::default(), None, 3, "raw");
        assert_eq!(
            job,
            json!({"kind": "scan-convert", "options": {
                "settings": Options::default().engine_settings(), "preview": 3, "previewStage": "raw",
                "detection": false, "review": {"layoutDetectionComplete": false},
            }})
        );
    }

    #[test]
    fn records_read_their_table_and_refuse_a_wrong_page() {
        let dir = std::env::temp_dir().join(format!("evb-scan-records-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let record = |page: u32, layout: &str| {
            json!({"pageNumber": page, "classification": layout, "confidence": 0.9,
                "recommendedOutputMode": "bw", "recommendedOutputModeReason": "bimodal-text",
                "pagePlanEvidence": {"pageNumber": page, "rotationDegrees": 0,
                    "layoutClassification": layout, "automaticSplit": {"xNormalized": 0.5, "rotationDegrees": 0},
                    "outputs": {"left": {"contentBox": {"rotationDegrees": 0, "xNormalized": 0.05,
                        "yNormalized": 0.1, "widthNormalized": 0.4, "heightNormalized": 0.8}}}}})
            .to_string()
        };
        let write = |name: &str, records: &[String]| {
            let mut offsets = vec![(records.len() as u64 + 1) * 8];
            for record in records {
                offsets.push(offsets.last().unwrap() + record.len() as u64);
            }
            let mut bytes: Vec<u8> = offsets.iter().flat_map(|o| o.to_le_bytes()).collect();
            for record in records {
                bytes.extend(record.as_bytes());
            }
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let good = write(
            "good",
            &[record(1, "single-uncut-page"), record(2, "two-page-spread")],
        );
        let pages = read_records(&good, 2).unwrap();
        assert_eq!(pages[1].layout, Layout::Spread);
        assert_eq!(pages[1].cut, Some(0.5));
        assert_eq!(pages[1].recommended, Some(OutputMode::Bw));
        assert_eq!(pages[1].content.left.unwrap().width_normalized, 0.4);
        let swapped = write(
            "swapped",
            &[record(2, "single-uncut-page"), record(1, "two-page-spread")],
        );
        assert!(read_records(&swapped, 2).is_err());
        assert!(read_records(&good, 3).is_err(), "a short table is refused");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn summary_deserializes_accessibility_tags_removed_and_flags_loss() {
        let tagged: Summary = serde_json::from_value(json!({
            "inputPages": 3,
            "outputPages": 3,
            "spreadsSplit": 0,
            "offcutsDiscarded": 0,
            "excludedPages": 0,
            "blankPagesSkipped": 0,
            "accessibilityTagsRemoved": true,
        }))
        .unwrap();
        assert_eq!(tagged.accessibility_tags_removed, Some(true));
        assert!(tagged.lost_source_content());

        let clean: Summary = serde_json::from_value(json!({
            "inputPages": 2,
            "outputPages": 2,
            "spreadsSplit": 0,
            "offcutsDiscarded": 0,
            "excludedPages": 0,
            "blankPagesSkipped": 0,
        }))
        .unwrap();
        assert_eq!(clean.accessibility_tags_removed, None);
        assert!(!clean.lost_source_content());
    }

    #[test]
    fn page_record_and_matched_size_review_read_s05_finding_fields() {
        let value = json!({
            "pageNumber": 3,
            "classification": "single-uncut-page",
            "confidence": 0.48,
            "recommendedOutputMode": "bw",
            "layoutDecisionBasis": "abstention-fallback",
            "textAxis": {"sideways": true},
            "cohortConflict": {"expectedClassification": "spread"},
            "suggestedKeepHalf": {"side": "right", "cutterRatio": 0.52},
            "pagePlanEvidence": {
                "rotationDegrees": 0,
                "automaticSplit": {"xNormalized": 0.52},
                "outputs": {}
            }
        });
        let record = PageRecord::read(&value, 3).unwrap();
        assert!(record.conflict);
        assert_eq!(
            record.cohort_conflict,
            Some(CohortConflict {
                expected_single: false
            })
        );
        assert_eq!(
            record.decision_basis.as_deref(),
            Some("abstention-fallback")
        );
        assert!(record.text_axis_sideways);
        assert_eq!(
            record.suggested_keep_half,
            Some(SuggestedKeepHalf {
                side: Half::Right,
                cutter_ratio: 0.52
            })
        );

        let review_json = json!({
            "settled": true,
            "totalCount": 2,
            "entries": [
                {"pageNumber": 3, "half": "left", "axes": "width", "role": "oversized-peer", "widthPoints": 400.0, "heightPoints": 600.0},
                {"pageNumber": 3, "half": "whole", "axes": "both", "role": "sets-size", "widthPoints": 800.0, "heightPoints": 600.0}
            ]
        });
        let review = MatchedSizeReview::from_value(&review_json).unwrap();
        assert!(review.settled);
        let entry = review.entry_for(3).unwrap();
        assert_eq!(entry.role, SizeReviewRole::SetsSize);
        assert_eq!(entry.axes, SizeReviewAxes::Both);
        assert_eq!(entry.half, Half::Full);
    }
}
