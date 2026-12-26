//! Optimize PDF (A14, M18 pieces 3b and 3c), after `useDocumentWorkspaceOptimizeDialog.ts`,
//! `PdfOptimizeDialog.vue` and `optimizePdfCandidates.ts`. The dialog first inspects the document
//! (`inspectPdfOptimize`): its size, pages, image share and resolution, the preset it recommends, and
//! whether Optimize may rewrite it at all. The engine's `optimize` job then writes a candidate from the
//! saved bytes with a preset or the reader's own settings (`PDF_OPTIMIZE_PRESET_SETTINGS`); a candidate is
//! offered only when it is valid and smaller, and a page of it can be compared with the source
//! (`renderPageTile`). Save Copy writes it to a new file the reader names, and the source file is never
//! written. A signed, encrypted or XFA PDF is refused, and a PDF/A one until the reader accepts that the
//! copy loses its conformance.
use super::{Error, protected::repaired_copy};
use crate::{
    engine::{self, Scratch},
    jobs::{self, OwnerId, Spec, Stop, Supervisor},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// The presets the dialog offers, by engine id and label key (`optimizePdf.presets`).
pub const PRESETS: [(&str, &str); 5] = [
    ("lossless", "optimizePdf.presets.lossless.label"),
    ("highQuality", "optimizePdf.presets.highQuality.label"),
    (
        "balancedScanned",
        "optimizePdf.presets.balancedScanned.label",
    ),
    ("smallScanned", "optimizePdf.presets.smallScanned.label"),
    ("blackAndWhite", "optimizePdf.presets.blackAndWhite.label"),
];

/// Translation key for a preset's description (`optimizePdf.presets.*.description`).
pub fn preset_description(index: usize) -> &'static str {
    match PRESETS.get(index).map(|(id, _)| *id) {
        Some("lossless") => "optimizePdf.presets.lossless.description",
        Some("highQuality") => "optimizePdf.presets.highQuality.description",
        Some("balancedScanned") => "optimizePdf.presets.balancedScanned.description",
        Some("smallScanned") => "optimizePdf.presets.smallScanned.description",
        Some("blackAndWhite") => "optimizePdf.presets.blackAndWhite.description",
        _ => "optimizePdf.presets.lossless.description",
    }
}

/// `PDF_OPTIMIZE_DPI_BOUNDS` and `PDF_OPTIMIZE_QUALITY_BOUNDS`.
pub const DPI_BOUNDS: (u32, u32) = (72, 600);
pub const QUALITY_BOUNDS: (u8, u8) = (30, 95);
/// The resolutions and scales the custom settings offer (`DPI_PRESET_CHOICES`, `SCALE_PRESET_CHOICES`).
pub const DPI_CHOICES: [u32; 3] = [300, 200, 150];
pub const SCALE_CHOICES: [f64; 3] = [1., 0.75, 0.5];

/// Colour of the recompressed images (`TPdfOptimizeColorMode`), by engine id.
pub const COLORS: [&str; 3] = ["original", "grayscale", "blackAndWhite"];

/// Every setting a run takes (`IPdfOptimizeSettings`).
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub lossy: bool,
    /// `None` keeps the source resolution.
    pub max_dpi: Option<u32>,
    pub jpeg_quality: u8,
    pub image_scale: f64,
    /// An index into `COLORS`.
    pub color: usize,
    /// All pages and images, or embedded images only.
    pub all: bool,
    pub recompress_flate: bool,
    pub lossless_images: bool,
    pub strip_thumbnails: bool,
}

impl Settings {
    /// `PDF_OPTIMIZE_PRESET_SETTINGS` for the preset at `PRESETS[index]`.
    pub fn of_preset(index: usize) -> Self {
        let high = Self {
            lossy: true,
            max_dpi: Some(300),
            jpeg_quality: 78,
            image_scale: 1.,
            color: 0,
            all: true,
            recompress_flate: true,
            lossless_images: true,
            strip_thumbnails: false,
        };
        match PRESETS.get(index).map(|preset| preset.0) {
            Some("lossless") => Self {
                lossy: false,
                max_dpi: None,
                recompress_flate: false,
                ..high
            },
            Some("balancedScanned") => Self {
                max_dpi: Some(200),
                jpeg_quality: 72,
                ..high
            },
            Some("smallScanned") => Self {
                max_dpi: Some(150),
                jpeg_quality: 58,
                color: 1,
                ..high
            },
            Some("blackAndWhite") => Self {
                jpeg_quality: 65,
                color: 2,
                ..high
            },
            _ => high,
        }
    }

    /// The engine's overrides for a `custom` run (`IPdfOptimizeSettings`, camelCase).
    pub fn overrides(&self) -> Value {
        json!({
            "mode": if self.lossy { "lossy" } else { "lossless" },
            "maxDpi": self.max_dpi,
            "jpegQuality": self.jpeg_quality,
            "imageScale": self.image_scale,
            "colorMode": COLORS[self.color],
            "scope": if self.all { "all" } else { "embeddedImagesOnly" },
            "recompressFlateImages": self.recompress_flate,
            "losslessImageOptimization": self.lossless_images,
            "stripThumbnails": self.strip_thumbnails,
        })
    }
}

/// What a run uses: a named preset, or the reader's own settings.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Preset(usize),
    Custom(Settings),
}

impl Choice {
    pub fn settings(&self) -> Settings {
        match self {
            Self::Preset(index) => Settings::of_preset(*index),
            Self::Custom(settings) => settings.clone(),
        }
    }

    fn options(&self, remove_pdfa: bool) -> Value {
        let mut options = match self {
            Self::Preset(index) => json!({"preset": PRESETS[*index].0}),
            Self::Custom(settings) => json!({"preset": "custom", "settings": settings.overrides()}),
        };
        if remove_pdfa {
            options["removePdfa"] = json!(true);
        }
        options
    }
}

/// What the dialog knows before a run (`IPdfOptimizeInspection`, with the conformance facts that make
/// Optimize refuse).
#[derive(Clone, Debug, Default)]
pub struct Inspection {
    pub file_bytes: u64,
    pub page_count: u32,
    /// An index into `PRESETS`.
    pub recommended: Option<usize>,
    pub image_bytes: u64,
    pub total_bytes: u64,
    pub image_count: u32,
    pub jpeg_count: u32,
    pub flate_count: u32,
    pub monochrome_count: u32,
    pub median_dpi: Option<f64>,
    pub max_dpi: Option<f64>,
    pub scanned_pages: u32,
    pub partial: bool,
    pub sample_page: Option<u32>,
    /// `signed`, `encrypted` or `xfa`: Optimize does not rewrite it.
    pub ineligible: Option<&'static str>,
    pub pdfa: Option<String>,
}

impl Inspection {
    /// The share of the bytes that are images, 0 to 1 (`imageByteShare`).
    pub fn image_share(&self) -> f64 {
        if self.total_bytes == 0 {
            0.
        } else {
            self.image_bytes as f64 / self.total_bytes as f64
        }
    }
}

/// Inspects the PDF at `path`: its conformance facts first, as `assertPdfOptimizationEligible` does,
/// then `inspectPdfOptimize`. A damaged cross-reference table is answered from the repaired copy. On a
/// worker.
pub fn inspect(path: &Path) -> Result<Inspection, Error> {
    let revision = engine::file_revision(path)?;
    let mut inspection = match inspect_file(path) {
        Err(error) if error.code == "corrupt-xref" => {
            let (_scratch, repaired) = repaired(path, &revision, &|| false)?;
            inspect_file(&repaired)?
        }
        read => read?,
    };
    inspection.file_bytes = fs::metadata(path)?.len();
    Ok(inspection)
}

/// The repaired copy of the PDF at `path`, which opens although its cross-reference table is damaged,
/// every page kept: a copy that may lack some is refused. The file must still be at `revision`: another
/// program may have replaced it since.
pub(super) fn repaired(
    path: &Path,
    revision: &str,
    stopped: &dyn Fn() -> bool,
) -> Result<(Scratch, PathBuf), Error> {
    let pages = engine::read_page_sizes(path)?.pages.len();
    let copy = repaired_copy(path, Some(pages), stopped)?;
    if engine::file_revision(path)? != revision {
        return Err(super::changed());
    }
    if copy.pages_missing {
        return Err(Error::new(
            "validation",
            "The PDF is cut off, so its repaired copy may lack pages.",
        ));
    }
    Ok((copy.scratch, copy.path))
}

fn inspect_file(path: &Path) -> Result<Inspection, Error> {
    let scratch = Scratch::create()?;
    let facts = engine::run(
        &[path],
        &scratch,
        json!({"kind": "pdf-operation", "options": {"operation": "conformance", "afterPage": 0}}),
    )?
    .report["data"]
        .clone();
    let ineligible = if facts["isSigned"] == true {
        Some("signed")
    } else if facts["isEncrypted"] == true {
        Some("encrypted")
    } else if facts["hasXfa"] == true {
        Some("xfa")
    } else {
        None
    };
    let mut inspection = Inspection {
        ineligible,
        pdfa: facts["pdfaLevel"].as_str().map(str::to_owned),
        ..Inspection::default()
    };
    if ineligible.is_some() {
        return Ok(inspection);
    }
    let report = engine::run(
        &[path],
        &scratch,
        json!({"kind": "pdf-operation", "options": {"operation": "inspectPdfOptimize"}}),
    )?
    .report["data"]
        .clone();
    if report["format"] != "evb-pdf-inspect-optimize" {
        return Err(Error::new("protocol", "Unknown optimize inspection"));
    }
    let n = |value: &Value| value.as_u64().unwrap_or_default();
    let bytes = &report["bytesBreakdown"];
    let images = &report["imageSummary"];
    inspection.page_count = n(&report["pageCount"]) as u32;
    inspection.recommended = report["recommendedPreset"]
        .as_str()
        .and_then(|preset| PRESETS.iter().position(|(id, _)| *id == preset));
    inspection.image_bytes = [
        "jpegImages",
        "flateOrRawImages",
        "monochromeImages",
        "otherImages",
    ]
    .iter()
    .map(|key| n(&bytes[*key]))
    .sum();
    inspection.total_bytes = inspection.image_bytes
        + ["fonts", "contentStreams", "thumbnails", "other"]
            .iter()
            .map(|key| n(&bytes[*key]))
            .sum::<u64>();
    inspection.image_count = n(&images["imageCount"]) as u32;
    inspection.jpeg_count = n(&images["jpegCount"]) as u32;
    inspection.flate_count = n(&images["flateOrRawCount"]) as u32;
    inspection.monochrome_count = n(&images["monochromeCount"]) as u32;
    inspection.median_dpi = images["medianDpi"].as_f64();
    inspection.max_dpi = images["maxDpi"].as_f64();
    inspection.scanned_pages = n(&report["pageSummary"]["scannedEligiblePages"]) as u32;
    inspection.partial = report["isPartial"] == true;
    inspection.sample_page = report["samplePageNumber"].as_u64().map(|page| page as u32);
    Ok(inspection)
}

/// Why a run made no candidate (`describeDeclined`), as a message key with what to try instead.
pub fn declined(
    outcome: &Optimized,
    choice: &Choice,
    inspection: Option<&Inspection>,
) -> (&'static str, Option<&'static str>) {
    if matches!(outcome, Optimized::Invalid) {
        return ("optimizePdf.notice.invalid", None);
    }
    let settings = choice.settings();
    if !settings.lossy {
        return if inspection.is_none_or(|inspection| inspection.image_count > 0) {
            (
                "optimizePdf.notice.losslessNothing",
                Some("switchToHighQuality"),
            )
        } else {
            ("optimizePdf.notice.alreadyCompact", None)
        };
    }
    if inspection.is_some_and(|inspection| inspection.image_share() < 0.4) {
        return ("optimizePdf.notice.mostlyText", None);
    }
    if let (Some(max), Some(limit)) = (
        inspection.and_then(|inspection| inspection.max_dpi),
        settings.max_dpi,
    ) && max <= f64::from(limit)
    {
        return ("optimizePdf.notice.imagesAlreadyLow", Some("openCustom"));
    }
    ("optimizePdf.notice.notSmallerSizes", Some("openCustom"))
}

/// The next stronger named preset after `index`, when the document has images (`nextStrongerPreset`).
pub fn stronger(index: usize, inspection: Option<&Inspection>) -> Option<usize> {
    if inspection.is_some_and(|inspection| inspection.image_count == 0) {
        return None;
    }
    match PRESETS[index].0 {
        "highQuality" => Some(2),
        "balancedScanned" => Some(3),
        _ => None,
    }
}

/// The longest side of a preview raster (`PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION`).
const PREVIEW_MAX: f64 = 1200.;

/// Page `page` (1-based) of `source` and of `candidate`, rendered at the same size for comparison
/// (`renderOptimizedPdfPreviewPair`). On a worker.
pub fn render_pair(
    source: &Path,
    candidate: &Path,
    page: u32,
) -> Result<(image::RgbaImage, image::RgbaImage), Error> {
    let sizes = engine::read_page_sizes(source)?;
    let info = sizes
        .pages
        .get(page.saturating_sub(1) as usize)
        .ok_or_else(|| Error::new("page", "No such page"))?;
    let view_box = [
        info.x_points,
        info.y_points,
        info.x_points + info.width_points,
        info.y_points + info.height_points,
    ];
    let rotation = crate::layout::quarter(info.rotation);
    let (_, width, height) = crate::layout::page_transform(view_box, info.user_unit, 1., rotation);
    let scale = (PREVIEW_MAX / width.max(height)).min(2.);
    let (matrix, width, height) =
        crate::layout::page_transform(view_box, info.user_unit, scale, rotation);
    let (width, height) = (width.round().max(1.) as u32, height.round().max(1.) as u32);
    let render = |path: &Path, budget: engine::JobBudget| -> Result<image::RgbaImage, Error> {
        let scratch = Scratch::create()?;
        let job = json!({"kind": "pdf-operation", "options": {
            "operation": "renderPageTile", "pages": [page],
            "payload": {"width": width, "height": height, "matrix": matrix, "opaque": true,
                "slice": {"intent": "none"}}
        }});
        let output = engine::run_with_budget(&[path], &scratch, job, budget)?
            .output
            .ok_or_else(|| Error::new("protocol", "No preview raster"))?;
        let bytes = fs::read(output)?;
        image::RgbaImage::from_raw(width, height, bytes)
            .ok_or_else(|| Error::new("protocol", "A preview raster of the wrong size"))
    };
    let single = engine::run_budget(1);
    if single.cores >= 2 {
        let split = engine::run_budget(2);
        std::thread::scope(|scope| {
            let candidate_render = scope.spawn(|| render(candidate, split));
            let before = render(source, split);
            let after = candidate_render
                .join()
                .expect("optimize preview render thread panicked");
            Ok((before?, after?))
        })
    } else {
        Ok((render(source, single)?, render(candidate, single)?))
    }
}

/// The mean absolute difference of two rasters' colour channels, 0 to 255: 0 when every decoded pixel
/// is the same.
pub fn difference(a: &image::RgbaImage, b: &image::RgbaImage) -> Option<f64> {
    if a.dimensions() != b.dimensions() {
        return None;
    }
    let total: u64 = a
        .pixels()
        .zip(b.pixels())
        .map(|(p, q)| (0..3).map(|c| u64::from(p[c].abs_diff(q[c]))).sum::<u64>())
        .sum();
    Some(total as f64 / (u64::from(a.width()) * u64::from(a.height()) * 3) as f64)
}

/// Per-operation counts reported by the engine for a ready copy (`IPdfOptimizeDiagnostics`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Diagnostics {
    pub replaced_pages: u32,
    pub recompressed_images: u32,
    pub flate_converted_images: u32,
    pub lossless_jpeg_stripped: u32,
    pub lossless_bilevel_reencoded: u32,
    pub thumbnails_stripped: u32,
}

impl Diagnostics {
    pub fn from_value(value: &Value) -> Self {
        let count = |key: &str| value[key].as_u64().unwrap_or_default() as u32;
        Self {
            replaced_pages: count("replacedPages"),
            recompressed_images: count("recompressedImages"),
            flate_converted_images: count("flateConvertedImages"),
            lossless_jpeg_stripped: count("losslessJpegStripped"),
            lossless_bilevel_reencoded: count("losslessBilevelReencoded"),
            thumbnails_stripped: count("thumbnailsStripped"),
        }
    }

    /// Pages were replaced or images recompressed (`lossyWorkDone`).
    pub fn lossy_work(self) -> bool {
        self.replaced_pages > 0 || self.recompressed_images > 0 || self.flate_converted_images > 0
    }

    /// Combined lossless image optimizations (`losslessJpegStripped + losslessBilevelReencoded`).
    pub fn lossless_images(self) -> u32 {
        self.lossless_jpeg_stripped
            .saturating_add(self.lossless_bilevel_reencoded)
    }

    /// Diagnostic chips matching `PdfOptimizeDialog.vue::diagnosticChips`.
    pub fn chips(
        self,
        strings: &crate::shell::catalog::Strings,
        optimized_pages: u32,
        pdfa_removed: bool,
    ) -> Vec<(&'static str, String)> {
        let mut chips = Vec::new();
        if optimized_pages > 0 {
            chips.push((
                "pagesOptimized",
                strings
                    .count("optimizePdf.ready.pagesOptimized", optimized_pages as usize)
                    .replace(
                        &optimized_pages.to_string(),
                        &strings.format_uint(u64::from(optimized_pages)),
                    ),
            ));
        }
        if pdfa_removed {
            chips.push((
                "pdfaRemoved",
                strings.text("optimizePdf.ready.pdfaRemoved").to_owned(),
            ));
        }
        for (id, key, count) in [
            (
                "imagesRecompressed",
                "optimizePdf.ready.imagesRecompressed",
                self.recompressed_images,
            ),
            (
                "flateConverted",
                "optimizePdf.ready.flateConverted",
                self.flate_converted_images,
            ),
            (
                "losslessOptimized",
                "optimizePdf.ready.losslessOptimized",
                self.lossless_images(),
            ),
            (
                "thumbnailsRemoved",
                "optimizePdf.ready.thumbnailsRemoved",
                self.thumbnails_stripped,
            ),
        ] {
            if count > 0 {
                chips.push((
                    id,
                    strings
                        .count(key, count as usize)
                        .replace(&count.to_string(), &strings.format_uint(u64::from(count))),
                ));
            }
        }
        chips
    }
}

/// Keeps a ready candidate's file path and scratch lifetime alive until saved or dropped.
pub struct CandidateOutput {
    pub path: PathBuf,
    _output: Option<jobs::Output>,
}

impl From<jobs::Output> for CandidateOutput {
    fn from(output: jobs::Output) -> Self {
        let path = output.path.clone();
        Self {
            path,
            _output: Some(output),
        }
    }
}

#[cfg(test)]
impl CandidateOutput {
    pub fn for_test(path: PathBuf) -> Self {
        Self {
            path,
            _output: None,
        }
    }
}

/// A valid copy smaller than its input, in scratch until it is saved or dropped.
pub struct Candidate {
    pub output: CandidateOutput,
    pub original: u64,
    pub optimized: u64,
    pub optimized_pages: u32,
    pub pages: u32,
    /// What made it.
    pub choice: Choice,
    /// Per-operation counts reported by the engine for diagnostic chips and preview defaults.
    pub diagnostics: Diagnostics,
    /// The pages the run changed (`changedPageNumbers`), 1-based.
    pub changed_pages: Vec<u32>,
}

impl Candidate {
    /// A lossy run that changed no image and saved under 2% (`minimalLossySavings`).
    pub fn minimal_savings(&self) -> bool {
        self.choice.settings().lossy
            && !self.diagnostics.lossy_work()
            && self.original > 0
            && self.optimized as f64 / self.original as f64 > 0.98
    }

    /// Whether the sample-page comparison opens automatically (`syncCandidateState` in Stable):
    /// non-lossless runs that replaced pages or recompressed/converted images.
    pub fn lossy_changed(&self) -> bool {
        !matches!(self.choice, Choice::Preset(0)) && self.diagnostics.lossy_work()
    }

    /// Diagnostic chips matching `PdfOptimizeDialog.vue::diagnosticChips`.
    pub fn diagnostic_chips(
        &self,
        strings: &crate::shell::catalog::Strings,
        pdfa_removed: bool,
    ) -> Vec<(&'static str, String)> {
        self.diagnostics
            .chips(strings, self.optimized_pages, pdfa_removed)
    }

    /// The pages a comparison offers: the sample page first, then the changed ones, else every page
    /// (`previewPageNumbers`).
    pub fn preview_pages(&self, sample: Option<u32>) -> Vec<u32> {
        let mut pages = if self.changed_pages.is_empty() {
            (1..=self.pages).collect()
        } else {
            self.changed_pages.clone()
        };
        if let Some(sample) = sample.filter(|page| (1..=self.pages).contains(page)) {
            pages.retain(|page| *page != sample);
            pages.insert(0, sample);
        }
        pages
    }
}

/// What a run found.
pub enum Optimized {
    Ready(Candidate),
    /// The copy would be `optimized` bytes, not smaller than `original`.
    NotSmaller {
        original: u64,
        optimized: u64,
    },
    /// The copy failed validation and was discarded.
    Invalid,
    /// The engine refuses this kind of PDF: `signed`, `encrypted` or `xfa`.
    Ineligible(&'static str),
    /// A PDF/A document, refused until the reader accepts losing `level` in the copy.
    Pdfa(String),
}

/// The kind a refusal names (`readPdfOptimizeIneligibleReason`, `readPdfOptimizePdfaRefusalLevel`).
fn refusal(message: &str) -> Option<Optimized> {
    let rest = message.split("does not rewrite ").nth(1)?;
    let rest = rest
        .strip_prefix("an ")
        .or_else(|| rest.strip_prefix("a "))?;
    let kind = rest
        .split(':')
        .next()?
        .trim()
        .trim_end_matches(" PDF")
        .trim();
    Some(match kind.to_ascii_lowercase().as_str() {
        "signed" => Optimized::Ineligible("signed"),
        "encrypted" => Optimized::Ineligible("encrypted"),
        "xfa" => Optimized::Ineligible("xfa"),
        _ if kind.to_ascii_uppercase().starts_with("PDF/A") => Optimized::Pdfa(kind.to_owned()),
        _ => return None,
    })
}

/// Optimizes the PDF at `input` with `preset` through the job supervisor, which `stop` cancels at any
/// point. `None` when it was stopped. A PDF whose cross-reference table is damaged is optimized from its
/// repaired copy. On a worker.
pub fn optimize(
    supervisor: &Supervisor,
    owner: OwnerId,
    input: &Path,
    choice: &Choice,
    remove_pdfa: bool,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<Optimized, Option<Error>> {
    let original = fs::metadata(input)
        .map_err(|error| Some(error.into()))?
        .len();
    let revision = engine::file_revision(input).map_err(Some)?;
    let mut run = |path: &Path| {
        optimize_file(
            supervisor,
            owner,
            path,
            original,
            choice,
            remove_pdfa,
            stop,
            progress,
        )
    };
    match run(input) {
        Err(Some(error)) if error.code == "corrupt-xref" => {
            let copy = repaired(input, &revision, &|| stop.stopped());
            if stop.stopped() {
                return Err(None);
            }
            let (_scratch, repaired) = copy.map_err(Some)?;
            run(&repaired)
        }
        ran => ran,
    }
}

/// Optimizes the bytes at `input`; `original` is the size of the document they stand for.
#[allow(clippy::too_many_arguments)]
fn optimize_file(
    supervisor: &Supervisor,
    owner: OwnerId,
    input: &Path,
    original: u64,
    choice: &Choice,
    remove_pdfa: bool,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<Optimized, Option<Error>> {
    let mut options = choice.options(remove_pdfa);
    if fs::metadata(input)
        .map_err(|error| Some(error.into()))?
        .len()
        != original
    {
        options["comparisonBytes"] = json!(original);
    }
    let spec = Spec {
        owner,
        job: json!({"kind": "optimize", "options": options}),
        inputs: vec![input.to_owned()],
        resumable: false,
    };
    let (output, report) = match supervisor.run(spec, stop, progress) {
        Ok(ran) => ran,
        Err(Some(error)) => return refusal(&error.message).ok_or(Some(error)),
        Err(None) => return Err(None),
    };
    let number = |key: &str| report[key].as_u64();
    let optimized = number("optimizedBytes").unwrap_or_default();
    match (report["outcome"].as_str(), output) {
        (Some("ready"), Some(output)) => {
            // Checked again here: a valid copy, strictly smaller, with every page.
            let bytes = fs::metadata(&output.path)
                .map_err(|error| Some(error.into()))?
                .len();
            let pages = number("pageCount").unwrap_or_default() as u32;
            let read = engine::read_page_sizes(&output.path)
                .map(|sizes| sizes.pages.len() as u32)
                .unwrap_or_default();
            if bytes != optimized || read != pages || pages == 0 {
                return Ok(Optimized::Invalid);
            }
            // Smaller than the repaired copy is not always smaller than the document.
            if bytes >= original {
                return Ok(Optimized::NotSmaller {
                    original,
                    optimized,
                });
            }
            Ok(Optimized::Ready(Candidate {
                output: output.into(),
                original,
                optimized,
                optimized_pages: number("optimizedPages").unwrap_or_default() as u32,
                pages,
                choice: choice.clone(),
                diagnostics: Diagnostics::from_value(&report["diagnostics"]),
                changed_pages: report["diagnostics"]["changedPageNumbers"]
                    .as_array()
                    .map(|pages| {
                        pages
                            .iter()
                            .filter_map(Value::as_u64)
                            .map(|page| page as u32)
                            .collect()
                    })
                    .unwrap_or_default(),
            }))
        }
        (Some("not-smaller"), _) => Ok(Optimized::NotSmaller {
            original,
            optimized,
        }),
        (Some("invalid"), _) => Ok(Optimized::Invalid),
        _ => Err(Some(Error::new("protocol", "Malformed optimize report"))),
    }
}

/// `<stem>-optimized.pdf` beside `source`, as Save Copy proposes it.
pub fn copy_name(source: &Path) -> String {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy())
        .filter(|stem| !stem.is_empty());
    stem.and_then(|stem| {
        crate::store::publication::name_with_suffix(&format!("{stem}.pdf"), "-optimized").ok()
    })
    .unwrap_or_else(|| "document-optimized.pdf".into())
}

/// The reduction as the dialog shows it (`formatPdfOptimizeReduction`).
#[cfg(test)]
pub fn reduction(original: u64, optimized: u64) -> String {
    if original == 0 || optimized >= original {
        return "0%".into();
    }
    let percent = (1. - optimized as f64 / original as f64) * 100.;
    if percent < 1. {
        "<1%".into()
    } else {
        format!("{}%", (percent.round() as u64).min(99))
    }
}

/// Locale-formatted reduction (`0%`, `<1%`, `N%`) matching the active interface language.
pub fn reduction_localized(
    strings: &crate::shell::catalog::Strings,
    original: u64,
    optimized: u64,
) -> String {
    if original == 0 || optimized >= original {
        return strings.format_percent(0);
    }
    let percent = (1. - optimized as f64 / original as f64) * 100.;
    if percent < 1. {
        format!("<{}", strings.format_percent(1))
    } else {
        strings.format_percent((percent.round() as i64).min(99))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_name_their_kind_as_the_dialog_reads_them() {
        let message = |kind: &str| {
            format!("Optimize PDF does not rewrite a {kind} PDF: it would no longer be one.")
        };
        assert!(matches!(
            refusal(&message("signed")),
            Some(Optimized::Ineligible("signed"))
        ));
        assert!(matches!(
            refusal(&message("encrypted")),
            Some(Optimized::Ineligible("encrypted"))
        ));
        assert!(matches!(
            refusal(&message("XFA")),
            Some(Optimized::Ineligible("xfa"))
        ));
        assert!(
            matches!(refusal(&message("PDF/A-2b")), Some(Optimized::Pdfa(level)) if level == "PDF/A-2b")
        );
        assert!(refusal("something else").is_none());
        assert_eq!(reduction(1000, 300), "70%");
        assert_eq!(reduction(1000, 995), "<1%");
        assert_eq!(reduction(1000, 1000), "0%");
        assert_eq!(
            copy_name(Path::new("/books/Scan.PDF")),
            "Scan-optimized.pdf"
        );
    }

    #[test]
    fn copy_name_bounds_long_utf8_stems_and_keeps_suffix() {
        let ascii = PathBuf::from(format!("/books/{}.pdf", "a".repeat(251)));
        let suggested = copy_name(&ascii);
        assert!(
            suggested.len() <= crate::store::publication::MAX_PATH_COMPONENT_BYTES,
            "suggested name {} bytes exceeds limit",
            suggested.len()
        );
        assert!(suggested.ends_with("-optimized.pdf"));

        let utf8 = PathBuf::from(format!("/books/{}a.pdf", "ט".repeat(125)));
        let suggested = copy_name(&utf8);
        assert!(
            suggested.len() <= crate::store::publication::MAX_PATH_COMPONENT_BYTES,
            "suggested UTF-8 name {} bytes exceeds limit",
            suggested.len()
        );
        assert!(suggested.ends_with("-optimized.pdf"));
        assert!(suggested.starts_with("ט"));

        assert_eq!(copy_name(Path::new("/")), "document-optimized.pdf");
    }

    #[test]
    fn preview_pages_includes_all_pages_beyond_500() {
        let dir = crate::store::testing::scratch("optimize-preview-pages");
        let candidate = Candidate {
            output: CandidateOutput::for_test(dir.join("optimized.pdf")),
            original: 2_000,
            optimized: 1_000,
            optimized_pages: 2_000,
            pages: 2_000,
            choice: Choice::Preset(0),
            diagnostics: Diagnostics::default(),
            changed_pages: Vec::new(),
        };
        let pages = candidate.preview_pages(Some(1_200));
        assert_eq!(pages.len(), 2_000);
        assert_eq!(pages[0], 1_200);
        assert!(pages.contains(&2_000));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn diagnostics_parse_engine_fields_and_build_localized_chips() {
        use crate::shell::catalog::{Strings, language};
        let raw = json!({
            "replacedPages": 0,
            "recompressedImages": 12,
            "flateConvertedImages": 3,
            "losslessJpegStripped": 2,
            "losslessBilevelReencoded": 4,
            "thumbnailsStripped": 1,
        });
        let diagnostics = Diagnostics::from_value(&raw);
        assert!(diagnostics.lossy_work());
        assert_eq!(diagnostics.lossless_images(), 6);
        let en = Strings::default();
        let chips = diagnostics.chips(&en, 1_234, true);
        let ids: Vec<&str> = chips.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            ids,
            [
                "pagesOptimized",
                "pdfaRemoved",
                "imagesRecompressed",
                "flateConverted",
                "losslessOptimized",
                "thumbnailsRemoved",
            ]
        );
        assert!(chips[0].1.contains("1,234"));
        let de = Strings::new(language("de"));
        let de_chips = diagnostics.chips(&de, 1_234, false);
        assert!(de_chips[0].1.contains("1.234"));
        assert!(!de_chips.iter().any(|(id, _)| *id == "pdfaRemoved"));
        assert_eq!(reduction_localized(&de, 1000, 300), "70\u{a0}%");
        assert_eq!(reduction_localized(&de, 1000, 995), "<1\u{a0}%");
        assert_eq!(reduction_localized(&de, 1000, 1000), "0\u{a0}%");
        assert!(!Diagnostics::default().lossy_work());
    }

    #[cfg(unix)]
    #[test]
    fn render_pair_draws_source_and_candidate_concurrently_with_split_budget() {
        use std::{env, os::unix::fs::PermissionsExt, process::Command};

        const CHILD: &str = "EVB_TEST_OPTIMIZE_RENDER_PAIR_CONCURRENT";
        if let Some(dir) = env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            let source = dir.join("source.pdf");
            let candidate = dir.join("candidate.pdf");
            fs::write(&source, b"%PDF-1.4\n%%EOF\n").unwrap();
            fs::write(&candidate, b"%PDF-1.4\n%opt\n%%EOF\n").unwrap();

            let parallel = engine::run_budget(1).cores >= 2;
            fs::write(
                dir.join("mode"),
                if parallel { "parallel" } else { "single" },
            )
            .unwrap();

            let (before, after) = render_pair(&source, &candidate, 1).unwrap();
            assert_eq!(before.dimensions(), after.dimensions());
            assert_eq!(before.get_pixel(0, 0).0, [255, 0, 0, 255]);
            assert_eq!(after.get_pixel(0, 0).0, [0, 0, 255, 255]);

            let single = engine::run_budget(1);
            let expected = if parallel {
                engine::run_budget(2)
            } else {
                single
            };
            let logged = fs::read_to_string(dir.join("budgets")).unwrap();
            let rows: Vec<Value> = logged
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(rows.len(), 2, "expected two tile render budgets: {rows:?}");
            let mut inputs: Vec<&str> = rows
                .iter()
                .map(|row| row["input"].as_str().unwrap())
                .collect();
            inputs.sort_unstable();
            assert_eq!(inputs, ["candidate.pdf", "source.pdf"]);
            if parallel {
                assert!(
                    expected.memory_mb < single.memory_mb,
                    "split memory must be strictly less than single budget: {expected:?} vs {single:?}"
                );
            }
            for row in rows {
                assert_eq!(row["cores"].as_u64(), Some(expected.cores as u64));
                assert_eq!(
                    row["memoryMb"].as_u64(),
                    Some(expected.memory_mb),
                    "expected split memory budget {expected:?}, got {row:?}"
                );
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let runner = dir.path().join("optimize-render-pair-test");
        let me = env::current_exe().unwrap();
        if fs::hard_link(&me, &runner).is_err() {
            fs::copy(me, &runner).unwrap();
        }
        let fifo = dir.path().join("sync.fifo");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success(), "mkfifo failed");

        let helper = dir.path().join("evb-engine");
        fs::write(
            &helper,
            r#"#!/usr/bin/env python3
import json, os, signal, sys
from pathlib import Path
req = json.load(sys.stdin)
d = Path(__file__).parent
op = req["job"]["options"]["operation"]
if op == "renderPageTile":
    inp = Path(req["inputs"][0]).name
    payload = req["job"]["options"]["payload"]
    w, h = payload["width"], payload["height"]
    mode = (d / "mode").read_text().strip()
    if mode == "parallel":
        # Rendezvous via FIFO: blocks without sleeping and times out if sequential.
        signal.alarm(3)
        fifo = str(d / "sync.fifo")
        if inp == "source.pdf":
            fd = os.open(fifo, os.O_WRONLY)
            os.write(fd, b"1")
            os.close(fd)
        else:
            fd = os.open(fifo, os.O_RDONLY)
            assert os.read(fd, 1) == b"1"
            os.close(fd)
        signal.alarm(0)
    with (d / "budgets").open("a") as f:
        f.write(json.dumps({"input": inp, "cores": req["cores"], "memoryMb": req["memoryMb"]}) + "\n")
    px = bytes([255, 0, 0, 255]) if inp == "source.pdf" else bytes([0, 0, 255, 255])
    out = Path(req["scratch"]) / "tile.rgba"
    out.write_bytes(px * (w * h))
    print(json.dumps({"type": "result", "result": {"output": "tile.rgba", "report": {}}}))
else:
    print(json.dumps({"type": "result", "result": {"report": {"data": {"pageCount": 1, "pages": [{"pageNumber": 1, "xPoints": 0, "yPoints": 0, "widthPoints": 100, "heightPoints": 100, "rotation": 0, "userUnit": 1}]}}}}))
"#,
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new(runner)
            .args([
                "--exact",
                "pilot_edit::optimize::tests::render_pair_draws_source_and_candidate_concurrently_with_split_budget",
                "--include-ignored",
                "--nocapture",
            ])
            .env(CHILD, dir.path())
            .env("EVB_MEMORY_MIB", "1024")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
