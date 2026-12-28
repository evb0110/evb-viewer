//! The engine's scan jobs (appendix B, ScanDetect and ScanConvert), driven as Electron's
//! `scanSession.ts` drives them, each through the process's job supervisor (M19):
//!
//! - **Detection** (`scan-detect`, resumable) measures every page and leaves a records file: a table of
//!   little-endian offsets, then one JSON record per page. The records belong to the bytes and the
//!   detection signature they were measured under ([`Records::fits`]); nothing else may use them.
//! - **Preview** (`scan-convert` with `preview`) renders one page twice, the original and then the
//!   cleaned outputs, with the records when they fit and without them otherwise.
//!
//! A stop ends a job with nothing: no records, no preview. The caller leases working revisions.
//! Conversion takes a private copy when the input is still the file the reader opened.
mod cache;

use super::settings::{Half, Options, OutputMode, PageOverride, PerHalf, ReadingOrder, Rect};
use crate::{
    engine,
    jobs::{self, OwnerId, Spec, Stop, Supervisor},
    store::witness,
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchedSizeDriver {
    pub page: u32,
    pub half: Half,
}

impl MatchedSizeDriver {
    fn from_value(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let page = obj
            .get("pageNumber")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())?;
        let half = match obj.get("half").and_then(Value::as_str)? {
            "whole" | "full" => Half::Full,
            "left" => Half::Left,
            "right" => Half::Right,
            _ => return None,
        };
        Some(Self { page, half })
    }
}

type PaperFormat = ((i32, i32), (f64, f64));

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MatchedSizeReview {
    pub settled: bool,
    pub entries: Vec<MatchedSizeEntry>,
    pub total_count: usize,
    pub target_width_points: Option<f64>,
    pub target_height_points: Option<f64>,
    pub reference_width_points: Option<f64>,
    pub reference_height_points: Option<f64>,
    pub width_driver: Option<MatchedSizeDriver>,
    pub height_driver: Option<MatchedSizeDriver>,
    pub original_papers: [Option<PaperFormat>; 2],
    pub cropped_margin_scale: Option<f64>,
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
        let positive = |key: &str| {
            obj.get(key)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0)
        };
        let original_papers: [Option<PaperFormat>; 2] = match obj.get("originalPapers") {
            Some(value) => serde_json::from_value(value.clone()).ok()?,
            None => Default::default(),
        };
        if !original_papers
            .iter()
            .flatten()
            .all(|&(_, (w, h))| w.is_finite() && h.is_finite() && w > 0. && h > 0.)
        {
            return None;
        }
        Some(Self {
            settled,
            entries,
            total_count,
            target_width_points: positive("targetWidthPoints"),
            target_height_points: positive("targetHeightPoints"),
            reference_width_points: positive("referenceWidthPoints"),
            reference_height_points: positive("referenceHeightPoints"),
            width_driver: obj
                .get("widthDriver")
                .and_then(MatchedSizeDriver::from_value),
            height_driver: obj
                .get("heightDriver")
                .and_then(MatchedSizeDriver::from_value),
            original_papers,
            cropped_margin_scale: positive("croppedMarginScale"),
        })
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
    /// True when detection selected MediaBox over CropBox (`alternateView`).
    pub alternate_view: bool,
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
            alternate_view: value["alternateView"] == true,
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
    pub file_revision: Option<String>,
    /// The document's generation of bytes when they were read.
    pub generation: u64,
    /// The file revision whose bytes a private copy holds unchanged: the first note or mark moves the
    /// document there without changing its pages.
    pub copy_of: Option<String>,
}

impl Basis {
    /// The verified lease, not the original pathname, is the input to the engine.
    pub fn on_base(&self, input: &Path) -> Self {
        Self {
            input: input.to_owned(),
            file_revision: None,
            copy_of: self.file_revision.clone().or_else(|| self.copy_of.clone()),
            generation: self.generation,
        }
    }

    /// Whether both name the same bytes of the document, in its file or in the private copy of it.
    pub fn same_bytes(&self, other: &Self) -> bool {
        let opened = |basis: &Self| basis.file_revision.clone().or(basis.copy_of.clone());
        self == other
            || (self.generation == other.generation
                && opened(self).is_some()
                && opened(self) == opened(other))
    }

    /// The engine opens its input by name, possibly more than once. Copy from the handle we
    /// checked before applying any edits. A leased working revision is already private.
    fn conversion_input(
        &self,
        stop: &Stop,
        progress: &mut dyn FnMut(engine::Progress),
    ) -> Result<(Option<engine::Scratch>, PathBuf), engine::Error> {
        let Some(revision) = &self.file_revision else {
            return Ok((None, self.input.clone()));
        };
        let stale = || engine::Error::new("stale", "the scan changed");
        let mut source = File::open(&self.input).map_err(|_| stale())?;
        let stat = witness::stat(&source)?;
        let before = witness::approval_of(&source, &stat);
        if engine::handle_revision(&source)? != *revision {
            return Err(stale());
        }
        // Some volumes cannot tell when the file last changed. Matching size and mtime
        // alone do not prove the copy: compare its bytes with a second read of this handle.
        let passes = if witness::proves_unchanged(&before, &before) {
            1
        } else {
            crate::app_log::info("Scan Cleanup: no source change time, comparing the copied bytes");
            2
        };
        let scratch = engine::Scratch::create()?;
        let path = scratch.path().join("scan.pdf");
        let mut copy = File::create_new(&path)?;
        let mut buffer = vec![0; stat.size.min(1 << 20) as usize];
        let mut copied = Vec::new();
        let total = u128::from(stat.size) * passes;
        let mut done = 0_u128;
        let mut last = None;
        let mut advance = |bytes: usize| {
            done += bytes as u128;
            let percent = (done * 100 / total.max(1)) as u32;
            if last != Some(percent) {
                last = Some(percent);
                progress(engine::Progress {
                    completed: percent,
                    total: 100,
                    phase: Some("copying".into()),
                    page: None,
                    input: None,
                    pages: None,
                });
            }
            if stop.stopped() {
                return Err(engine::Error::new("cancelled", "Scan cleanup stopped"));
            }
            Ok(())
        };
        advance(0)?;
        for pass in 0..passes {
            if pass > 0 {
                source.rewind()?;
                copy.rewind()?;
                copied.resize(buffer.len(), 0);
            }
            let mut left = stat.size;
            while left > 0 {
                let want = left.min(buffer.len() as u64) as usize;
                let n = source.read(&mut buffer[..want])?;
                if n == 0 {
                    return Err(stale());
                }
                if pass == 0 {
                    copy.write_all(&buffer[..n])?;
                } else {
                    copy.read_exact(&mut copied[..n])?;
                    if copied[..n] != buffer[..n] {
                        return Err(stale());
                    }
                }
                left -= n as u64;
                advance(n)?;
            }
            if witness::approval_of_file(&source)? != before {
                return Err(stale());
            }
        }
        Ok((Some(scratch), path))
    }
}

fn matched_size_override_signature(page: &PageOverride) -> Value {
    json!({
        "excluded": page.excluded,
        "placementOverrides": page.placement_overrides,
        "manualContentBoxes": page.manual_content_boxes,
        "marginsMm": page.margins_mm,
        "outputModeOverride": page.output_mode_override,
    })
}

/// Identifies the settings and page edits the matched page size depends on
/// (`createScanCleanupMatchedSizeSignature`): detection evidence, inclusion,
/// manual content boxes, per-page margins, output mode, and matching policy.
pub fn matched_size_signature(options: &Options) -> String {
    let defaults = matched_size_override_signature(&options.page_override_defaults);
    let pages: Vec<(u32, Value)> = options
        .page_overrides
        .iter()
        .map(|(page, value)| (*page, matched_size_override_signature(value)))
        .filter(|(_, signature)| *signature != defaults)
        .collect();
    json!({
        "detection": options.detection_signature(),
        "marginsMm": options.margins_mm,
        "pageAlignment": options.page_alignment,
        "matchPageSize": options.match_page_size,
        "outputMode": options.output_mode,
        "skipBlankPages": options.skip_blank_pages,
        "defaults": defaults,
        "pageOverrides": pages,
    })
    .to_string()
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
    /// The last settled `matchedSizeReview` of these records, under its matched-size signature:
    /// detection's, then that of a preview which measured other settings.
    matched_size: Mutex<Option<(String, MatchedSizeReview)>>,
    pub book_order: Option<ReadingOrder>,
    pub pages: Vec<PageRecord>,
}

impl Records {
    pub fn path(&self) -> &Path {
        &self.output.path
    }

    /// Whether these records were measured on `basis` under `options`: only then may a preview or a
    /// run read them. A later change of either makes them stale, never partly current.
    pub fn fits(&self, basis: &Basis, options: &Options) -> bool {
        self.basis.same_bytes(basis) && self.detection == options.detection_signature()
    }

    pub fn page(&self, page: u32) -> Option<&PageRecord> {
        self.pages.get(page.checked_sub(1)? as usize)
    }

    /// The `review` a preview or a run sends with the records: the calibration only while it was
    /// made for the same placement choices.
    fn review(&self, options: &Options) -> Value {
        let mut review = json!({"layoutDetectionComplete": true});
        if self.calibration == options.calibration_signature() {
            review["placementAnchorSummary"] = self.summary.clone();
        }
        // A preview then reads its own page's record only. A run measures every page anyway.
        if let Some(MatchedSizeReview {
            target_width_points: Some(width),
            target_height_points: Some(height),
            cropped_margin_scale,
            original_papers,
            ..
        }) = self.matched_size_for(&matched_size_signature(options))
        {
            let mut size = json!({"widthPoints": width, "heightPoints": height});
            if let Some(scale) = cropped_margin_scale {
                size["croppedMarginScale"] = json!(scale);
            }
            if original_papers.iter().any(Option::is_some) {
                size["originalPapers"] = json!(original_papers);
            }
            review["matchedPageSize"] = size;
        }
        review
    }

    #[cfg(test)]
    pub fn for_test(root: &Path, basis: Basis, detection: String, pages: Vec<PageRecord>) -> Self {
        Self {
            output: jobs::Output::for_test(root),
            basis,
            detection,
            calibration: String::new(),
            summary: Value::Null,
            book_order: None,
            matched_size: Mutex::default(),
            pages,
        }
    }

    fn size_from_report(
        report: &Value,
        signature: String,
    ) -> Mutex<Option<(String, MatchedSizeReview)>> {
        Mutex::new(
            MatchedSizeReview::from_value(&report["matchedSizeReview"])
                .filter(|review| review.settled)
                .map(|review| (signature, review)),
        )
    }

    /// The settled matched-size review of these records and its signature.
    pub fn matched_size(&self) -> Option<(String, MatchedSizeReview)> {
        self.matched_size.lock().unwrap().clone()
    }

    /// The matched-size review measured on these records under the settings `signature` names.
    fn matched_size_for(&self, signature: &str) -> Option<MatchedSizeReview> {
        self.matched_size()
            .filter(|(measured, _)| measured == signature)
            .map(|(_, review)| review)
    }

    fn keep_matched_size(&self, signature: String, review: &MatchedSizeReview) {
        if review.settled {
            *self.matched_size.lock().unwrap() = Some((signature, review.clone()));
        }
    }

    #[cfg(test)]
    pub fn with_matched_size_review(self, options: &Options, review: MatchedSizeReview) -> Self {
        self.keep_matched_size(matched_size_signature(options), &review);
        self
    }
}

/// Reads every record of a detection's output file (`scanSession.ts` `range`).
fn read_records(
    path: &Path,
    count: u32,
) -> Result<(Vec<PageRecord>, Option<ReadingOrder>), engine::Error> {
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
    let mut book_order = None;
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
        if index == 0 {
            book_order = serde_json::from_value(value["bookReadingOrder"].clone()).ok();
        }
        pages.push(PageRecord::read(&value, index as u32 + 1)?);
    }
    Ok((pages, book_order))
}

/// Only an unprotected, published file can back a persistent analysis.
pub struct DetectionSource {
    pub profile: PathBuf,
    pub count: u32,
    pub file: super::preferences::FileId,
    pub sha256: Option<String>,
}

/// Runs detection of every page of `basis` under `options`. `progress` hears pages done of all.
pub fn detect(
    supervisor: &Supervisor,
    owner: OwnerId,
    basis: Basis,
    options: &Options,
    stop: &Stop,
    saved: Option<DetectionSource>,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<Records, Option<engine::Error>> {
    if stop.stopped() {
        return Err(None);
    }
    let cache = saved
        .as_ref()
        .and_then(|source| cache::Cache::open(source, &basis, supervisor));
    if let Some(records) = cache
        .as_ref()
        .and_then(|cache| cache.restore(supervisor, &basis, options))
    {
        let count = records.pages.len() as u32;
        progress(count, count);
        return if stop.stopped() {
            Err(None)
        } else {
            Ok(records)
        };
    }
    let settings = options.engine_settings();
    let (output, report) = supervisor.run(
        Spec {
            owner,
            job: json!({"kind": "scan-detect", "options": {"settings": settings}}),
            inputs: vec![basis.input.clone()],
            storage: crate::jobs::Storage::Resume,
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
    let (pages, book_order) = read_records(&output.path, count).map_err(Some)?;
    if stop.stopped() {
        return Err(None);
    }
    // The report belongs to detection's settings. A later preview can replace
    // the live size, but the saved report must keep its original signature.
    let size_signature = matched_size_signature(options);
    let records = Records {
        book_order,
        output,
        basis,
        detection: options.detection_signature(),
        calibration: options.calibration_signature(),
        summary: report["placementAnchorSummary"].clone(),
        matched_size: Records::size_from_report(&report, size_signature.clone()),
        pages,
    };
    if let Some(cache) = cache {
        cache.keep(&records, report, size_signature);
    }
    if stop.stopped() {
        Err(None)
    } else {
        Ok(records)
    }
}

/// How a preview's intrinsic cleaned raster maps onto its output canvas
/// (`resolvePreviewMetadataPlacement` + `toPreviewSourceCropStyle` in `placement.ts`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewPlacement {
    pub canvas_width: f64,
    pub canvas_height: f64,
    /// Size the intrinsic raster occupies on the canvas after matched-canvas normalization.
    pub content_width: f64,
    pub content_height: f64,
    /// Displayed rectangle of `output.image` on the canvas, in canvas pixels.
    pub drawn_width: f64,
    pub drawn_height: f64,
    pub left: f64,
    pub top: f64,
    /// Canvas-grid columns excluded from the left and right edges of the placed image at the fold.
    pub fold_clip_left: f64,
    pub fold_clip_right: f64,
}

impl PreviewPlacement {
    /// Resolves `metadata` against `image_size` (`(width, height)` in pixels).
    pub fn from_metadata(metadata: &Value, image_size: (u32, u32)) -> Self {
        let positive = |key: &str, fallback: f64| {
            metadata[key]
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 1.0)
                .unwrap_or(fallback)
        };
        let nonneg = |key: &str| {
            metadata[key]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0)
        };
        let img_w = f64::from(image_size.0.max(1));
        let img_h = f64::from(image_size.1.max(1));
        let canvas_width = positive("canvasWidthPx", img_w);
        let canvas_height = positive("canvasHeightPx", img_h);
        let output_width = positive("outputWidthPx", img_w);
        let output_height = positive("outputHeightPx", img_h);
        let content_width = positive("matchedCanvasContentWidthPx", output_width);
        let content_height = positive("matchedCanvasContentHeightPx", output_height);
        let intrinsic_width = positive("intrinsicRasterWidthPx", output_width);
        let intrinsic_height = positive("intrinsicRasterHeightPx", output_height);
        let scale_x = content_width / intrinsic_width.max(1.0);
        let scale_y = content_height / intrinsic_height.max(1.0);
        let drawn_width = (output_width * scale_x).max(1.0);
        let drawn_height = (output_height * scale_y).max(1.0);
        let offset_x = metadata["placementOffsetXPx"]
            .as_f64()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let offset_y = metadata["placementOffsetYPx"]
            .as_f64()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let left = offset_x - nonneg("matchedCanvasIntrinsicOverflowLeftPx");
        let top = offset_y - nonneg("matchedCanvasIntrinsicOverflowTopPx");
        let fold_clip_left = nonneg("foldClipLeftPx");
        let fold_clip_right = nonneg("foldClipRightPx");
        Self {
            canvas_width,
            canvas_height,
            content_width,
            content_height,
            drawn_width,
            drawn_height,
            left,
            top,
            fold_clip_left,
            fold_clip_right,
        }
    }

    /// `(x, y, w, h)` of the placed raster in normalized canvas coordinates (`0..1`, `x`/`y` may
    /// be negative when intrinsic overflow extends beyond the canvas edge).
    pub fn normalized_content_rect(&self) -> (f64, f64, f64, f64) {
        let cw = self.canvas_width.max(1.0);
        let ch = self.canvas_height.max(1.0);
        (
            self.left / cw,
            self.top / ch,
            self.drawn_width / cw,
            self.drawn_height / ch,
        )
    }

    /// `(left_fraction, right_fraction)` of the placed raster width excluded by fold clipping.
    pub fn fold_clip_fractions(&self) -> (f64, f64) {
        let cw = self.content_width.max(1.0);
        let left = (self.fold_clip_left / cw).clamp(0.0, 1.0);
        let right = (self.fold_clip_right / cw).clamp(0.0, 1.0 - left);
        (left, right)
    }
}

/// One cleaned output of a previewed page: the engine's metadata and its image.
pub struct PreviewOutput {
    pub metadata: Value,
    pub image: image::RgbaImage,
}

impl PreviewOutput {
    /// How this output's intrinsic raster maps onto its output canvas.
    pub fn placement(&self) -> PreviewPlacement {
        PreviewPlacement::from_metadata(&self.metadata, self.image.dimensions())
    }

    /// Test helper: software-composes the cleaned raster onto its matched canvas for pixel
    /// comparison against written PDF output. Production painting keeps `self.image` at full
    /// intrinsic resolution and applies `self.placement()` directly on the GPU.
    #[cfg(test)]
    pub fn composed(&self) -> image::RgbaImage {
        let placement = self.placement();
        let canvas_w = placement.canvas_width.round().max(1.0) as u32;
        let canvas_h = placement.canvas_height.round().max(1.0) as u32;
        let target_w = placement.drawn_width.round().max(1.0) as u32;
        let target_h = placement.drawn_height.round().max(1.0) as u32;
        let mut canvas =
            image::RgbaImage::from_pixel(canvas_w, canvas_h, image::Rgba([255, 255, 255, 255]));
        let resized;
        let source = if self.image.dimensions() == (target_w, target_h) {
            &self.image
        } else {
            resized = image::imageops::resize(
                &self.image,
                target_w,
                target_h,
                image::imageops::FilterType::Triangle,
            );
            &resized
        };
        let (clip_l_frac, clip_r_frac) = placement.fold_clip_fractions();
        let clip_l = (clip_l_frac * f64::from(target_w)).round() as u32;
        let clip_r = (clip_r_frac * f64::from(target_w))
            .round()
            .min(f64::from(target_w.saturating_sub(clip_l))) as u32;
        let visible_w = target_w.saturating_sub(clip_l + clip_r);
        if visible_w > 0 && target_h > 0 {
            let sub = image::GenericImageView::view(source, clip_l, 0, visible_w, target_h);
            image::imageops::overlay(
                &mut canvas,
                &*sub,
                placement.left.round() as i64 + i64::from(clip_l),
                placement.top.round() as i64,
            );
        }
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
    /// Fresh matched-size review returned by a base preview (omitted for zoomed detail tiles).
    pub matched_size_review: Option<MatchedSizeReview>,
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

/// Confidence from which the engine keeps the layout a page has by itself. Below it the other
/// pages of the document can still turn a sheet into a spread
/// (`MANIFEST_RECONCILIATION_POLICY.minimum_confidence`).
const PROVEN_LAYOUT_CONFIDENCE: f64 = 0.60;

/// Whether the page alone, without the records of its document, settled its layout.
pub fn layout_proven(page_metadata: &Value) -> bool {
    page_metadata["layoutConfidence"]
        .as_f64()
        .is_some_and(|confidence| confidence >= PROVEN_LAYOUT_CONFIDENCE)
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
    let (raw, report) = supervisor.run_short(
        Spec {
            owner,
            job: preview_job(request.options, records, request.page, "raw"),
            inputs,
            storage: crate::jobs::Storage::Scratch,
        },
        stop,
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
    preview_cleaned_edited(
        supervisor,
        owner,
        request,
        &request.basis.input,
        &Value::Null,
        stop,
    )
}

pub fn preview_cleaned_edited(
    supervisor: &Supervisor,
    owner: OwnerId,
    request: &PreviewRequest<'_>,
    input: &Path,
    edited_pages: &Value,
    stop: &Stop,
) -> Result<CleanedPreview, Option<engine::Error>> {
    let records = request
        .records
        .filter(|records| records.fits(request.basis, request.options));
    let mut inputs = vec![input.to_path_buf()];
    inputs.extend(records.map(|records| records.path().to_path_buf()));
    let protocol = |what: &str| {
        Some(engine::Error::new(
            "protocol",
            format!("scan preview: {what}"),
        ))
    };
    let (cleaned, report) = supervisor.run_short(
        Spec {
            owner,
            job: with_edited_pages(
                preview_job_with_detail(
                    request.options,
                    records,
                    request.page,
                    "cleaned",
                    request.detail,
                ),
                edited_pages,
            ),
            inputs,
            storage: crate::jobs::Storage::Scratch,
        },
        stop,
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
    let matched_size_review = if request.detail.is_none() {
        let signature = matched_size_signature(request.options);
        match MatchedSizeReview::from_value(&report["matchedSizeReview"]) {
            Some(review) => {
                if !edited_pages
                    .as_object()
                    .is_some_and(|pages| !pages.is_empty())
                    && let Some(records) = records
                {
                    records.keep_matched_size(signature, &review);
                }
                Some(review)
            }
            // The engine was told the size and measured nothing.
            None => records.and_then(|records| records.matched_size_for(&signature)),
        }
    } else {
        None
    };
    Ok(CleanedPreview {
        page_metadata: preview["pageMetadata"].clone(),
        outputs,
        detected: records.is_some(),
        matched_size_review,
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
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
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
    pub annotations_outside_crop: Option<Omission>,
    #[serde(default)]
    pub flattening_skipped: Option<Omission>,
    #[serde(default)]
    pub accessibility_tags_removed: Option<bool>,
    pub signed_source: Option<bool>,
    pub omitted_attachments: Option<Vec<String>>,
    #[serde(default)]
    pub source_layers_reconstructed: Option<bool>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl Summary {
    /// Whether the cleaned output lost source content (source text, annotations, accessibility tags,
    /// or compact layers) and therefore warrants a warning-level completion notice (PR-S15).
    pub fn lost_source_content(&self) -> bool {
        [&self.source_text_omission, &self.annotations_outside_crop]
            .into_iter()
            .flatten()
            .any(|o| o.count > 0)
            || self.signed_source == Some(true)
            || self.omitted_attachments.is_some()
            || self.accessibility_tags_removed == Some(true)
            || self.source_layers_reconstructed == Some(true)
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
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

fn with_edited_pages(mut job: Value, pages: &Value) -> Value {
    if pages.as_object().is_some_and(|pages| !pages.is_empty()) {
        let review = &mut job["options"]["review"];
        review["editedPages"] = pages.clone();
        review.as_object_mut().unwrap().remove("matchedPageSize");
    }
    job
}

/// What a cleanup reads: the bytes, the choices, the detection records that fit them, and the pages
/// (every page when none).
pub struct Cleanup<'a> {
    pub profile: Option<(PathBuf, Value)>,
    pub basis: &'a Basis,
    pub output_edits: Option<&'a crate::pilot_edit::OutputEdits>,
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
    progress: &mut dyn FnMut(engine::Progress),
) -> Result<Cleaned, Option<engine::Error>> {
    convert_with(
        supervisor,
        owner,
        cleanup,
        None,
        &Value::Null,
        stop,
        progress,
    )
}

pub fn convert_edited(
    supervisor: &Supervisor,
    owner: OwnerId,
    cleanup: Cleanup<'_>,
    input: &Path,
    edited_pages: &Value,
    stop: &Stop,
    progress: &mut dyn FnMut(engine::Progress),
) -> Result<Cleaned, Option<engine::Error>> {
    convert_with(
        supervisor,
        owner,
        cleanup,
        Some(input),
        edited_pages,
        stop,
        progress,
    )
}

fn convert_with(
    supervisor: &Supervisor,
    owner: OwnerId,
    cleanup: Cleanup<'_>,
    edited: Option<&Path>,
    edited_pages: &Value,
    stop: &Stop,
    progress: &mut dyn FnMut(engine::Progress),
) -> Result<Cleaned, Option<engine::Error>> {
    let Cleanup {
        profile,
        basis,
        output_edits,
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
    if stop.stopped() {
        return Err(None);
    }
    let unless_stopped = |error| (!stop.stopped()).then_some(error);
    let (_source, input) = basis
        .conversion_input(stop, progress)
        .map_err(unless_stopped)?;
    #[cfg(test)]
    crate::store::drill::point("scan-input-checked").unwrap();
    let (_edited, input) = match (edited, output_edits) {
        (Some(edited), _) => (None, edited.to_path_buf()),
        (None, Some(edits)) => edits.apply(&input, stop).map_err(unless_stopped)?,
        _ => (None, input),
    };
    let (output, report) = supervisor.run_with_progress(
        Spec {
            owner,
            job: with_edited_pages(convert_job(options, records, pages), edited_pages),
            inputs: vec![input, records.path().to_path_buf()],
            storage: profile.map_or(jobs::Storage::Resume, |(root, action)| {
                jobs::Storage::Result(root, action)
            }),
        },
        stop,
        progress,
    )?;
    let mut output = output.ok_or_else(|| protocol("no output"))?;
    let validate = || {
        let summary: Summary =
            serde_json::from_value(report["summary"].clone()).map_err(|_| protocol("summary"))?;
        let read = engine::read_page_sizes(&output.path).map_err(Some)?;
        if read.page_count != summary.output_pages || summary.output_pages == 0 {
            return Err(protocol("page count"));
        }
        Ok(summary)
    };
    let summary = validate().inspect_err(|_| output.release_waiting())?;
    Ok(Cleaned { output, summary })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::drill::testing;

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn detection_and_preview_read_the_same_base_after_outside_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scan.pdf");
        let original = crate::whiteboard::build_blank_pdf(1);
        std::fs::write(&path, &original).unwrap();
        let edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
        edits.remember_content(u64::MAX);
        let read = edits.scan_read(0);
        let basis = Basis {
            input: path.clone(),
            file_revision: read.file_revision.clone(),
            generation: 0,
            copy_of: None,
        };
        let base = read.pin(|| true).unwrap();
        let supervisor = jobs::app().unwrap();
        let options = Options::default();
        let stop = Stop::default();
        let pinned = basis.on_base(base.path());
        let records = detect(
            &supervisor,
            1,
            pinned.clone(),
            &options,
            &stop,
            None,
            &mut |_, _| {},
        )
        .unwrap();
        let first = preview(&supervisor, 1, &pinned, &options, Some(&records), 1, &stop).unwrap();

        let date = path.metadata().unwrap().modified().unwrap();
        let mut replacement = original;
        let at = replacement
            .windows(b"595 842".len())
            .position(|p| p == b"595 842")
            .unwrap();
        replacement[at..at + 3].copy_from_slice(b"842");
        std::fs::write(&path, replacement).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(date)
            .unwrap();
        let next = edits.scan_read(0).pin(|| true).unwrap();
        let pinned_again = basis.on_base(next.path());
        assert!(records.fits(&pinned_again, &options));
        let landed = preview(
            &supervisor,
            1,
            &pinned_again,
            &options,
            Some(&records),
            1,
            &stop,
        )
        .unwrap();
        assert_eq!(landed.original, first.original);
        assert_eq!(landed.page_metadata, first.page_metadata);
    }

    #[test]
    fn automatic_paper_rejects_invalid_supplied_formats() {
        use serde_json::json;
        let accepts = |size: &Value| MatchedSizeReview::from_value(size).is_some();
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

    fn book(root: &Path) -> Basis {
        let input = root.join("scan.pdf");
        File::create_new(&input).unwrap().set_len(3 << 20).unwrap();
        Basis {
            file_revision: Some(engine::file_revision(&input).unwrap()),
            input,
            generation: 0,
            copy_of: None,
        }
    }

    #[test]
    fn cleanup_refuses_a_changed_handle_time_even_with_the_same_revision() {
        let dir = tempfile::tempdir().unwrap();
        let basis = book(dir.path());
        // Only the time of the last change moves, not the size or modification time.
        let mut first = true;
        testing::on("change-time", move || {
            if !first {
                testing::stop_clock();
            }
            first = false;
            Ok(())
        });
        let result = basis.conversion_input(&Stop::default(), &mut |_| {});
        testing::clear();
        assert_eq!(result.err().map(|e| e.code), Some("stale".into()));
    }

    #[test]
    fn cleanup_compares_the_bytes_when_the_volume_has_no_change_time() {
        let dir = tempfile::tempdir().unwrap();
        let basis = book(dir.path());
        let modified = std::fs::metadata(&basis.input).unwrap().modified().unwrap();
        testing::on("change-time", || {
            Err(std::io::Error::other(crate::store::drill::Forced))
        });
        let mut changed = false;
        let result = basis.conversion_input(&Stop::default(), &mut |update| {
            if !changed && update.completed > 0 && update.completed < update.total {
                // Change a byte that has already been copied and restore the modification time.
                let mut file = File::options().write(true).open(&basis.input).unwrap();
                file.write_all(&[1]).unwrap();
                file.set_modified(modified).unwrap();
                changed = true;
            }
        });
        assert_eq!(
            engine::file_revision(&basis.input).unwrap(),
            *basis.file_revision.as_ref().unwrap()
        );
        assert_eq!(result.err().map(|e| e.code), Some("stale".into()));

        // An undisturbed read still works on the same volume.
        let mut seen = Vec::new();
        let (_scratch, copy) = basis
            .conversion_input(&Stop::default(), &mut |p| seen.push(p.completed))
            .unwrap();
        testing::clear();
        assert_eq!(seen.first(), Some(&0));
        assert_eq!(seen.last(), Some(&100));
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(std::fs::read(copy).unwrap() == std::fs::read(&basis.input).unwrap());
    }

    #[test]
    fn the_reader_can_stop_cleanup_while_the_book_is_being_copied() {
        use crate::scan::review::{PageRunState, Review};

        let dir = tempfile::tempdir().unwrap();
        let basis = book(dir.path());
        let options = Options::default();
        let records = Records::for_test(
            dir.path(),
            basis.clone(),
            options.detection_signature(),
            vec![],
        );
        let mut review = Review::default();
        let run = review.begin_run(vec![1], options.clone());
        let (serial, stop) = (run.serial, run.stop.clone());
        let result = convert(
            &jobs::app().unwrap(),
            1,
            Cleanup {
                profile: None,
                basis: &basis,
                output_edits: None,
                options: &options,
                records: &records,
                pages: None,
            },
            &stop,
            &mut |update| {
                assert!(review.run_progress(serial, &update));
                let run = review.run.as_ref().unwrap();
                assert!(run.copying());
                assert!(!run.converts());
                assert_eq!(review.page_run_state(1, false), PageRunState::Idle);
                if run.done > 0 && run.done < run.total {
                    review.stop_run();
                }
            },
        );
        assert!(stop.stopped(), "no progress while copying");
        assert!(matches!(result, Err(None)));
    }

    #[test]
    fn a_page_proves_its_layout_only_with_enough_confidence() {
        let proven = |confidence| layout_proven(&json!({ "layoutConfidence": confidence }));
        assert!(proven(json!(0.60)) && proven(json!(1)));
        // The engine caps an undecided layout at 0.50, and a whole sheet scores near 0.
        assert!(!proven(json!(0.50)) && !proven(json!(0.0002)) && !proven(json!(null)));
        assert!(!layout_proven(&json!({})));
    }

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
        let (pages, _) = read_records(&good, 2).unwrap();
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

        let mut alt = value.clone();
        alt["alternateView"] = json!(true);
        assert!(!record.alternate_view);
        assert!(PageRecord::read(&alt, 3).unwrap().alternate_view);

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
        let warnings = crate::scan::findings::SizeWarnings::build(
            Some(&review),
            &Options::default(),
            &Default::default(),
        );
        let entry = warnings.entry_for(3).unwrap();
        assert_eq!(entry.role, SizeReviewRole::SetsSize);
        assert_eq!(entry.axes, SizeReviewAxes::Both);
        assert_eq!(entry.half, Half::Full);
    }

    fn ink_bounds(img: &image::RgbaImage) -> Option<(u32, u32, u32, u32)> {
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0, 0);
        for (x, y, px) in img.enumerate_pixels() {
            if px[0] < 200 || px[1] < 200 || px[2] < 200 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        (min_x <= max_x).then_some((min_x, min_y, max_x, max_y))
    }

    #[test]
    fn composed_scales_matched_canvas_without_clipping_right_or_bottom_edge() {
        // Intrinsic raster 800x1000 scaled onto a 600x800 matched canvas with 50px margins
        // (matchedCanvasContentWidthPx = 500, matchedCanvasContentHeightPx = 700).
        let mut raw = image::RgbaImage::from_pixel(800, 1000, image::Rgba([255, 255, 255, 255]));
        // Draw dark ink markers near all four edges, including x = 760..792 near the right edge.
        for y in 20..980 {
            for x in 16..40 {
                raw.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
            }
            for x in 760..792 {
                raw.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
            }
        }
        let output = PreviewOutput {
            metadata: json!({
                "half": "right",
                "outputMode": "bw",
                "outputWidthPx": 800,
                "outputHeightPx": 1000,
                "intrinsicRasterWidthPx": 800,
                "intrinsicRasterHeightPx": 1000,
                "canvasWidthPx": 600,
                "canvasHeightPx": 800,
                "matchedCanvasContentWidthPx": 500,
                "matchedCanvasContentHeightPx": 700,
                "placementOffsetXPx": 50,
                "placementOffsetYPx": 50,
            }),
            image: raw,
        };
        let composed = output.composed();
        assert_eq!(composed.dimensions(), (600, 800));
        let (min_x, min_y, max_x, max_y) = ink_bounds(&composed).expect("ink visible");
        // Expected on canvas: x in [50 + 16*0.625, 50 + 792*0.625] = [60, 545],
        // y in [50 + 20*0.7, 50 + 980*0.7] = [64, 736].
        assert!((min_x as i32 - 60).abs() <= 2, "min_x={min_x}");
        assert!((max_x as i32 - 545).abs() <= 2, "max_x={max_x}");
        assert!((min_y as i32 - 64).abs() <= 2, "min_y={min_y}");
        assert!((max_y as i32 - 736).abs() <= 2, "max_y={max_y}");
        // Right margin [555..600) must remain white, and right-edge marker must not be clipped.
        for x in 555..600 {
            assert_eq!(composed.get_pixel(x, 400)[0], 255, "margin polluted at {x}");
        }
        // Matches written PDF normalized placement (50/600, 50/800, 500/600, 700/800).
        let (nx, ny, nw, nh) = output.placement().normalized_content_rect();
        assert!((nx - 50.0 / 600.0).abs() < 1e-6);
        assert!((ny - 50.0 / 800.0).abs() < 1e-6);
        assert!((nw - 500.0 / 600.0).abs() < 1e-6);
        assert!((nh - 700.0 / 800.0).abs() < 1e-6);
    }

    #[test]
    fn composed_applies_intrinsic_overflow_and_fold_clip() {
        // 400x400 intrinsic raster scaled to 200x200 on a 180x180 canvas, with intrinsic overflow
        // shifting origin negative (-30, -25) and fold clipping 20px on the left and 30px on right.
        let mut raw = image::RgbaImage::from_pixel(400, 400, image::Rgba([255, 255, 255, 255]));
        // Fill entire intrinsic raster with dark ink so we can verify exact visible canvas bounds.
        for y in 0..400 {
            for x in 0..400 {
                raw.put_pixel(x, y, image::Rgba([20, 20, 20, 255]));
            }
        }
        let output = PreviewOutput {
            metadata: json!({
                "half": "left",
                "outputMode": "bw",
                "outputWidthPx": 400,
                "outputHeightPx": 400,
                "intrinsicRasterWidthPx": 400,
                "intrinsicRasterHeightPx": 400,
                "canvasWidthPx": 180,
                "canvasHeightPx": 180,
                "matchedCanvasContentWidthPx": 200,
                "matchedCanvasContentHeightPx": 200,
                "placementOffsetXPx": 10,
                "placementOffsetYPx": 5,
                "matchedCanvasIntrinsicOverflowLeftPx": 40,
                "matchedCanvasIntrinsicOverflowTopPx": 30,
                "foldClipLeftPx": 20,
                "foldClipRightPx": 30,
            }),
            image: raw,
        };
        let composed = output.composed();
        assert_eq!(composed.dimensions(), (180, 180));
        // Left edge of placed image is 10 - 40 = -30, plus 20px fold clip => starts at -10 (clamped to 0).
        // Right edge is -30 + 200 - 30 = 140 => ink ends at x = 139, columns [140..180) are white.
        // Top edge is 5 - 30 = -25 (clamped to 0); bottom edge is -25 + 200 = 175 => rows [175..180) are white.
        let (min_x, min_y, max_x, max_y) = ink_bounds(&composed).expect("ink visible");
        assert_eq!(min_x, 0);
        assert_eq!(min_y, 0);
        assert!((max_x as i32 - 139).abs() <= 1, "max_x={max_x}");
        assert!((max_y as i32 - 174).abs() <= 1, "max_y={max_y}");
        // Also check fold-clip on left when visible inside canvas (no negative overflow).
        let mut right_meta = output.metadata.clone();
        right_meta["placementOffsetXPx"] = json!(15);
        right_meta["matchedCanvasIntrinsicOverflowLeftPx"] = json!(0);
        right_meta["foldClipLeftPx"] = json!(25);
        right_meta["foldClipRightPx"] = json!(0);
        let right_out = PreviewOutput {
            metadata: right_meta,
            image: output.image,
        };
        let right_composed = right_out.composed();
        let (rmin_x, _, _, _) = ink_bounds(&right_composed).expect("ink visible");
        // Starts at 15 + 25 = 40.
        assert!((rmin_x as i32 - 40).abs() <= 1, "rmin_x={rmin_x}");
    }

    #[test]
    fn matched_size_signature_changes_after_manual_crop_or_exclusion() {
        let options = Options::default();
        let mut cropped = options.clone();
        cropped.edit_page(2, |page| {
            page.manual_content_boxes.full = Some(Rect {
                rotation_degrees: 0,
                x_normalized: 0.1,
                y_normalized: 0.1,
                width_normalized: 0.6,
                height_normalized: 0.8,
            });
        });
        assert_ne!(
            matched_size_signature(&cropped),
            matched_size_signature(&options)
        );

        let mut excluded = options.clone();
        excluded.edit_page(2, |page| page.excluded = true);
        assert_ne!(
            matched_size_signature(&excluded),
            matched_size_signature(&options)
        );
    }

    #[test]
    fn document_margins_reuse_detection_and_calibration_but_resize_review() {
        use crate::scan::settings::Margins;

        let start = Options {
            margins_mm: Margins::all(9.0),
            ..Default::default()
        };
        let detection = start.detection_signature();
        let calibration = start.calibration_signature();
        let matched = matched_size_signature(&start);
        for margins in [
            Margins::all(0.0),
            Margins::all(4.0),
            Margins::all(15.0),
            Margins {
                left_mm: 0.0,
                top_mm: 4.0,
                right_mm: 9.0,
                bottom_mm: 15.0,
            },
        ] {
            let mut options = start.clone();
            options.set_document_margins(margins);
            assert_eq!(options.detection_signature(), detection);
            assert_eq!(options.calibration_signature(), calibration);
            assert_ne!(matched_size_signature(&options), matched);
            assert_eq!(options.margins_mm, margins);
        }
    }

    #[test]
    fn detection_still_invalidates_geometry_and_matching_still_invalidates_margin_overrides() {
        use crate::scan::settings::{LayoutMode, Margins};

        let start = Options::default();
        for options in [
            Options {
                crop: false,
                ..start.clone()
            },
            Options {
                layout_mode: LayoutMode::ForceTwoPage,
                ..start.clone()
            },
            Options {
                normalize_illumination: false,
                ..start.clone()
            },
            Options {
                auto_dewarp: true,
                ..start.clone()
            },
        ] {
            assert_ne!(options.detection_signature(), start.detection_signature());
        }
        let mut turned = start.clone();
        turned.edit_page(1, |page| page.rotate_to(90));
        assert_ne!(turned.detection_signature(), start.detection_signature());
        let mut cut = start.clone();
        cut.edit_page(1, |page| {
            page.manual_split = Some(crate::scan::settings::Split {
                x_normalized: 0.4,
                rotation_degrees: 0,
            });
        });
        assert_ne!(cut.detection_signature(), start.detection_signature());
        let mut skew = start.clone();
        skew.edit_page(1, |page| page.manual_skew_degrees = Some(2.5));
        assert_ne!(skew.detection_signature(), start.detection_signature());

        let mut margins = start.clone();
        margins.edit_page(2, |page| page.margins_mm = Some(Margins::all(9.0)));
        assert_eq!(margins.detection_signature(), start.detection_signature());
        assert_eq!(
            margins.calibration_signature(),
            start.calibration_signature()
        );
        assert_ne!(
            matched_size_signature(&margins),
            matched_size_signature(&start)
        );
        margins.copy_page_to_scope(2, 4, &[2], crate::scan::settings::CopyScope::All);
        assert_eq!(margins.detection_signature(), start.detection_signature());
        assert_eq!(
            margins.calibration_signature(),
            start.calibration_signature()
        );
        assert_ne!(
            matched_size_signature(&margins),
            matched_size_signature(&start)
        );
    }

    #[test]
    fn a_preview_sends_the_matched_size_only_under_the_settings_it_was_measured_with() {
        let dir = tempfile::tempdir().unwrap();
        let basis = Basis {
            input: "book.pdf".into(),
            generation: 0,
            file_revision: None,
            copy_of: None,
        };
        let options = Options {
            match_page_size: true,
            ..Default::default()
        };
        let measured = |width, scale| MatchedSizeReview {
            settled: true,
            target_width_points: Some(width),
            target_height_points: Some(600.1),
            cropped_margin_scale: scale,
            ..Default::default()
        };
        let records =
            Records::for_test(dir.path(), basis, options.detection_signature(), Vec::new())
                .with_matched_size_review(&options, measured(400.3, None));
        let sent = |options: &Options| {
            preview_job(options, Some(&records), 2, "cleaned")["options"]["review"]
                ["matchedPageSize"]
                .clone()
        };
        assert_eq!(
            sent(&options),
            json!({"widthPoints": 400.3, "heightPoints": 600.1})
        );
        // Another output mode keeps the records and asks the engine to measure again.
        let gray = Options {
            output_mode: OutputMode::Grayscale,
            ..options.clone()
        };
        assert_eq!(gray.detection_signature(), options.detection_signature());
        assert_eq!(sent(&gray), Value::Null);
        // What that preview measured serves the next one. A provisional size never does.
        records.keep_matched_size(
            matched_size_signature(&gray),
            &MatchedSizeReview {
                settled: false,
                ..measured(1., Some(300.0 / 72.0))
            },
        );
        assert_eq!(sent(&gray), Value::Null);
        records.keep_matched_size(
            matched_size_signature(&gray),
            &measured(410., Some(300.0 / 72.0)),
        );
        assert_eq!(
            sent(&gray),
            json!({
                "widthPoints": 410.,
                "heightPoints": 600.1,
                "croppedMarginScale": 300.0 / 72.0,
            })
        );
        assert_eq!(sent(&options), Value::Null);
    }
}
