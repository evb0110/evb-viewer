//! Public Rust hooks for `evb-engine` S9 OCR job orchestration.
//!
//! Keeps PDF I/O sparse and range-backed on `Host`, while preparing owned
//! per-page slices/rasters that CPU worker threads can render and recognize
//! without sharing `&impl Host`.
use crate::job_source::Source as HostSource;
use crate::ocr_layer::{
    ocr_text_layer_to_source_batched, parse_ocr_page_layer,
    visibility::{evb_ocr_strip_increment_json_from_source, OcrTextVisibilitySession, ScanRegions},
};
pub use crate::ocr_layer_contents::StripHiddenText;
use crate::pdf_source::viewer::ViewerSourceSession;
use crate::pdf_source::{ByteSource, ScanCleanupSourceSession};
use crate::scan_cleanup_pdf::{
    render_scan_cleanup_raster_session, RenderScanCleanupRasterFileReport,
};
use crate::types::{domain_error, Result};
use base64::Engine as _;
use evb_native_support::{job::Host, NativeErrorCode};
use evb_pdf_reader::{
    pdf_source::viewer::data::ReaderQuery,
    viewer_text::{TextBox, TextOptions},
};
#[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
use evb_pdf_tile::{ImageBudget, SinglePageSlice, TileBackground};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{self, Write};

/// OCR raster admission ceilings matching `PDF_RASTER_LIMIT_PRESETS.ocr` and Tesseract's `i16::MAX` box limit.
pub const OCR_MAX_RASTER_PIXELS: u64 = 45_000_000;
pub const OCR_MAX_RASTER_DIMENSION_PX: u32 = 32_767;

/// Scales `requested_dpi` down to the highest integer DPI >= 1 that fits both
/// `OCR_MAX_RASTER_PIXELS` and `OCR_MAX_RASTER_DIMENSION_PX` for a page of physical
/// size `(width_pts, height_pts)`. Returns `Some(requested_dpi)` unchanged when the
/// page already fits, or `None` when even 1 DPI would exceed the limits.
pub fn bounded_ocr_dpi(width_pts: f64, height_pts: f64, requested_dpi: f64) -> Option<f64> {
    if !(width_pts.is_finite()
        && height_pts.is_finite()
        && requested_dpi.is_finite()
        && width_pts > 0.0
        && height_pts > 0.0
        && requested_dpi > 0.0)
    {
        return None;
    }
    let fits = |dpi: f64| {
        let w = (width_pts * dpi / 72.0).ceil().max(1.0);
        let h = (height_pts * dpi / 72.0).ceil().max(1.0);
        if !w.is_finite() || !h.is_finite() || w > f64::from(u32::MAX) || h > f64::from(u32::MAX) {
            return false;
        }
        let w = w as u32;
        let h = h as u32;
        w <= OCR_MAX_RASTER_DIMENSION_PX
            && h <= OCR_MAX_RASTER_DIMENSION_PX
            && u64::from(w).saturating_mul(u64::from(h)) <= OCR_MAX_RASTER_PIXELS
    };
    if fits(requested_dpi) {
        return Some(requested_dpi);
    }
    let max_edge = width_pts.max(height_pts);
    let edge_dpi = f64::from(OCR_MAX_RASTER_DIMENSION_PX) * 72.0 / max_edge;
    let area_dpi = (OCR_MAX_RASTER_PIXELS as f64 / (width_pts * height_pts)).sqrt() * 72.0;
    let mut dpi = requested_dpi.min(edge_dpi).min(area_dpi).floor();
    while dpi >= 1.0 && !fits(dpi) {
        dpi -= 1.0;
    }
    (dpi >= 1.0).then_some(dpi)
}
const DEFAULT_PDF_FONT_ASCENT: f64 = 0.8;

struct ChainedSource<'a, H> {
    host: &'a H,
    base_len: u64,
    increment: &'a [u8],
}

impl<H: Host> ByteSource for ChainedSource<'_, H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let total = self.base_len.saturating_add(self.increment.len() as u64);
        if offset > total || buffer.len() as u64 > total - offset {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let base_take = self
            .base_len
            .saturating_sub(offset)
            .min(buffer.len() as u64) as usize;
        if base_take > 0 {
            self.host.read_at(0, offset, &mut buffer[..base_take])?;
        }
        if base_take < buffer.len() {
            let inc_start = (offset + base_take as u64 - self.base_len) as usize;
            let inc_len = buffer.len() - base_take;
            buffer[base_take..].copy_from_slice(&self.increment[inc_start..inc_start + inc_len]);
        }
        Ok(())
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        let mut buffer = vec![0; len.min(65536) as usize];
        while len > 0 {
            let n = len.min(buffer.len() as u64) as usize;
            self.read_at(offset, &mut buffer[..n])?;
            output.write_all(&buffer[..n])?;
            offset += n as u64;
            len -= n as u64;
        }
        Ok(())
    }
}

/// Per-page text visibility report projected for `evb_ocr_policy::selection`.
#[derive(Clone, Debug)]
pub struct PageVisibility {
    pub page_number: u32,
    pub evb_ocr_layer: bool,
    pub painted_text: bool,
    pub hidden_text: bool,
    pub uncertain: Option<String>,
    pub unsupported: Option<String>,
    pub image_coverage: f64,
    pub scans: Option<ScanRegions>,
    pub bitonal_image_coverage: f64,
}

/// Owned per-page raster source prepared on the calling thread and ready for
/// CPU-only decoding/tile rendering on worker threads without `Host` access.
pub enum PreparedOcrPageRaster {
    /// Already decoded RGB raster (top-down, packed 3 bytes per pixel).
    Rgb {
        width: usize,
        height: usize,
        data: Vec<u8>,
    },
    /// Self-contained single-page display slice ready for `evb-pdf-tile`.
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    TileSlice {
        picture_bytes: usize,
        slice: Vec<u8>,
        width: usize,
        height: usize,
        matrix: [f64; 6],
    },
}

impl PreparedOcrPageRaster {
    pub fn dimensions(&self) -> (usize, usize) {
        match self {
            Self::Rgb { width, height, .. } => (*width, *height),
            #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
            Self::TileSlice { width, height, .. } => (*width, *height),
        }
    }

    /// Materializes packed RGB pixels (`width * height * 3`, top-down).
    pub fn into_rgb(self) -> Result<(usize, usize, Vec<u8>)> {
        match self {
            Self::Rgb {
                width,
                height,
                data,
            } => Ok((width, height, data)),
            #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
            Self::TileSlice {
                picture_bytes,
                slice,
                width,
                height,
                matrix,
            } => {
                let mut page = SinglePageSlice::open_with_image_budget(
                    slice,
                    ImageBudget::for_job(picture_bytes).with_smaller_jpx(),
                )?;
                let total_bytes = width
                    .checked_mul(height)
                    .and_then(|px| px.checked_mul(3))
                    .ok_or_else(|| {
                        domain_error(NativeErrorCode::TooLarge, "OCR raster size overflow")
                    })?;
                let mut rgb = vec![0u8; total_bytes];
                let w = u32::try_from(width).map_err(|_| {
                    domain_error(NativeErrorCode::TooLarge, "OCR raster width overflow")
                })?;
                let h = u32::try_from(height).map_err(|_| {
                    domain_error(NativeErrorCode::TooLarge, "OCR raster height overflow")
                })?;
                let mut target = rgb.chunks_exact_mut(3);
                page.render_rows(w, h, TileBackground::OpaqueWhite, matrix, |rows| {
                    for (dst, src) in target.by_ref().zip(rows.chunks_exact(4)) {
                        dst.copy_from_slice(&src[..3]);
                    }
                    Ok::<_, crate::NativeError>(())
                })?;
                Ok((width, height, rgb))
            }
        }
    }
}

/// Reusable sparse PDF session for one OCR job over `inputs[0]`.
pub struct OcrPdfSession<'a, H: Host> {
    host: &'a H,
    len: u64,
    page_count: u32,
    viewer: ViewerSourceSession<HostSource<'a, H>>,
    scan_session: Option<ScanCleanupSourceSession<HostSource<'a, H>>>,
    scan_session_failed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentQueryResponse {
    page_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageQueryResponse {
    view: [f64; 4],
    rotation: i64,
    user_unit: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextContentResponse {
    items: Vec<serde_json::Value>,
    #[serde(default)]
    styles: BTreeMap<String, TextStyleResponse>,
    #[serde(default)]
    has_unsupported_actual_text: bool,
    #[serde(default)]
    has_unmapped_text: bool,
    #[serde(default)]
    unmapped_glyphs: usize,
}

#[derive(Default)]
pub struct PaintedText {
    pub boxes: HashMap<u32, Vec<[f64; 4]>>,
    pub beside_scan: HashMap<u32, String>,
}

/// The text a page already has, as OCR has to judge it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExistingText {
    /// The readable text.
    pub text: String,
    /// `Some` when the page shows or hides more text than `text`: how many
    /// characters have no known meaning, or 0 when the lost part has no count
    /// (damaged content).
    pub unreadable: Option<usize>,
    pub uncovered_scan: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextStyleResponse {
    #[serde(default)]
    vertical: bool,
    ascent: Option<f64>,
    descent: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextItemResponse {
    str: String,
    #[serde(default)]
    dir: Option<String>,
    #[serde(default)]
    font_name: Option<String>,
    #[serde(default, rename = "hasEOL")]
    has_eol: bool,
    #[serde(default)]
    transform: Option<[f64; 6]>,
    #[serde(default)]
    width: Option<f64>,
    #[serde(default)]
    height: Option<f64>,
}

impl<'a, H: Host> OcrPdfSession<'a, H> {
    pub fn open(host: &'a H) -> Result<Self> {
        let len = host.input_len(0)?;
        if len == 0 {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Source PDF is empty",
            ));
        }
        let mut viewer =
            ViewerSourceSession::persistent_decrypting(HostSource { host, index: 0 }, len)?;
        let doc_bytes = viewer.execute_reader_query(ReaderQuery::Document, Some(""))?;
        let DocumentQueryResponse { page_count } = serde_json::from_slice(&doc_bytes)?;
        viewer.finish_request();
        Ok(Self {
            host,
            len,
            page_count,
            viewer,
            scan_session: None,
            scan_session_failed: false,
        })
    }

    pub fn page_count(&self) -> u32 {
        self.page_count
    }

    pub fn inspect_text_visibility(&self, page_numbers: &[u32]) -> Result<Vec<PageVisibility>> {
        let mut session = OcrTextVisibilitySession::open(
            HostSource {
                host: self.host,
                index: 0,
            },
            self.len,
        )?;
        let report = session.inspect_pages(page_numbers, false)?;
        Ok(report
            .pages
            .into_iter()
            .map(|p| PageVisibility {
                page_number: p.page_number,
                evb_ocr_layer: p.evb_ocr_layer,
                painted_text: p.painted_text,
                hidden_text: p.hidden_text,
                uncertain: p.uncertain,
                unsupported: p.unsupported,
                image_coverage: p.image_coverage,
                scans: p.scans,
                bitonal_image_coverage: p.bitonal_image_coverage,
            })
            .collect())
    }

    pub fn strip_evb_ocr_increment(
        &self,
        page_numbers: &[u32],
        strip_mode: StripHiddenText,
    ) -> Result<Vec<u8>> {
        if page_numbers.is_empty() {
            return Ok(Vec::new());
        }
        let json = evb_ocr_strip_increment_json_from_source(
            HostSource {
                host: self.host,
                index: 0,
            },
            self.len,
            page_numbers,
            strip_mode,
        )?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct StripReport {
            strip_increment_base64: Option<String>,
        }
        let parsed: StripReport = serde_json::from_slice(&json)?;
        let Some(encoded) = parsed.strip_increment_base64 else {
            return Ok(Vec::new());
        };
        Ok(base64::engine::general_purpose::STANDARD.decode(encoded)?)
    }

    /// Extracts whole-page OCR classification text (`TextBox::Media`,
    /// `/ActualText`, without annotations). Text that can be read only in part is
    /// returned as such. Pages whose probe fails, returns `null`, or reports
    /// unsupported `/ActualText` are omitted (distinct from an empty page).
    pub fn probe_page_texts(&mut self, page_numbers: &[u32]) -> Result<HashMap<u32, ExistingText>> {
        self.probe_page_texts_with_scans(page_numbers, &HashMap::new())
    }

    pub fn probe_page_texts_with_scans(
        &mut self,
        page_numbers: &[u32],
        scans: &HashMap<u32, ScanRegions>,
    ) -> Result<HashMap<u32, ExistingText>> {
        let options = TextOptions {
            text_box: TextBox::Media,
            // A note on a scan says nothing about the scan under it.
            include_annotation_text: false,
            apply_actual_text: true,
            disable_normalization: true,
            include_marked_content: false,
            omit_unmapped_text: true,
            count_unmapped_glyphs: true,
            include_char_metrics: false,
        };
        let mut texts = HashMap::with_capacity(page_numbers.len());
        for &page_number in page_numbers {
            if page_number == 0 || page_number > self.page_count {
                continue;
            }
            let raw = self.viewer.execute_reader_query(
                ReaderQuery::Text {
                    page_number,
                    options: options.clone(),
                },
                Some(""),
            );
            self.viewer.finish_request();
            let Ok(bytes) = raw else {
                continue;
            };
            if let Some(content) = parse_text_content(&bytes) {
                if !content.has_unsupported_actual_text {
                    texts.insert(
                        page_number,
                        ExistingText {
                            text: concat_text_items(&content),
                            uncovered_scan: !content.has_unmapped_text
                                && scans
                                    .get(&page_number)
                                    .is_some_and(|s| s.uncovered(&content)),
                            unreadable: content
                                .has_unmapped_text
                                .then_some(content.unmapped_glyphs),
                        },
                    );
                }
            }
        }
        Ok(texts)
    }

    /// Probes normalized `[0..1]` displayed-page painted text boxes for hybrid
    /// pages, optionally overlaid with an EVB-stripped incremental revision.
    ///
    /// On a page that can be read only in part, the boxes cover the readable
    /// words. A word nobody can read has no box, so OCR may give it its text.
    pub fn probe_painted_text_boxes(
        &mut self,
        increment: Option<&[u8]>,
        page_numbers: &[u32],
        scans: &HashMap<u32, ScanRegions>,
    ) -> Result<PaintedText> {
        let mut out = PaintedText::default();
        match increment {
            Some(inc) if !inc.is_empty() => {
                let total_len = self
                    .len
                    .checked_add(inc.len() as u64)
                    .ok_or_else(|| domain_error(NativeErrorCode::TooLarge, "PDF size overflow"))?;
                let mut reader = ViewerSourceSession::persistent_decrypting(
                    ChainedSource {
                        host: self.host,
                        base_len: self.len,
                        increment: inc,
                    },
                    total_len,
                )?;
                collect_painted_boxes(&mut reader, self.page_count, page_numbers, scans, &mut out);
            }
            _ => {
                collect_painted_boxes(
                    &mut self.viewer,
                    self.page_count,
                    page_numbers,
                    scans,
                    &mut out,
                );
            }
        }
        Ok(out)
    }

    /// Boxes of the text that annotations paint over the page, in the space of
    /// [`Self::probe_painted_text_boxes`]. The page raster shows it, so OCR must
    /// not write it a second time.
    pub fn probe_annotation_text_boxes(
        &mut self,
        page_numbers: &[u32],
    ) -> HashMap<u32, Vec<[f64; 4]>> {
        let mut out = HashMap::new();
        for &page_number in page_numbers {
            if page_number == 0 || page_number > self.page_count {
                continue;
            }
            let mut read = |include_annotation_text| {
                let page = ReaderQuery::Page { page_number };
                let page = self.viewer.execute_reader_query(page, Some("")).ok()?;
                let text = ReaderQuery::Text {
                    page_number,
                    options: TextOptions {
                        include_annotation_text,
                        omit_unmapped_text: true,
                        ..TextOptions::default()
                    },
                };
                let text = self.viewer.execute_reader_query(text, Some("")).ok()?;
                project_painted_boxes(
                    &serde_json::from_slice(&page).ok()?,
                    &parse_text_content(&text)?,
                )
            };
            let boxes = read(false).zip(read(true));
            self.viewer.finish_request();
            if let Some((own, mut all)) = boxes {
                all.retain(|rect| !own.contains(rect));
                if !all.is_empty() {
                    out.insert(page_number, all);
                }
            }
        }
        out
    }

    /// Resolution the page was scanned at, or `None` when it has no images or
    /// they cannot be measured. A small picture may ask for more than
    /// `default_dpi`, but never lowers the resolution of the text beside it.
    pub fn page_source_dpi(&mut self, page_number: u32, default_dpi: f64) -> Result<Option<f64>> {
        let page = self
            .viewer
            .execute_reader_query(ReaderQuery::Page { page_number }, Some(""));
        let page = page.and_then(|raw| Ok(serde_json::from_slice::<PageQueryResponse>(&raw)?));
        let dpi =
            page.and_then(|page| crate::page_image_dpi(&mut self.viewer, page_number, page.view));
        self.viewer.finish_request();
        Ok(dpi.unwrap_or_default().map(|dpi| match dpi {
            crate::PageImageDpi::Scan(dpi) => dpi as f64,
            crate::PageImageDpi::Picture(dpi) => default_dpi.max(dpi as f64),
        }))
    }

    /// Prepares one page's raster at physical `dpi`. Tries the native
    /// scan-cleanup direct raster fast path first, then falls back to a
    /// display-intent single-page slice for `evb-pdf-tile`.
    /// Returns the largest DPI <= `requested_dpi` that fits the OCR raster pixel
    /// and dimension limits for `page_number`, or `Ok(None)` if even 1 DPI exceeds them.
    pub fn bounded_page_dpi(
        &mut self,
        page_number: u32,
        requested_dpi: f64,
    ) -> Result<Option<f64>> {
        let page_raw = self
            .viewer
            .execute_reader_query(ReaderQuery::Page { page_number }, Some(""))?;
        self.viewer.finish_request();
        let page: PageQueryResponse = serde_json::from_slice(&page_raw)?;
        let user_unit = if page.user_unit.is_finite() && page.user_unit > 0.0 {
            page.user_unit
        } else {
            1.0
        };
        let view_w = (page.view[2] - page.view[0]) * user_unit;
        let view_h = (page.view[3] - page.view[1]) * user_unit;
        Ok(bounded_ocr_dpi(view_w, view_h, requested_dpi))
    }

    pub fn prepare_page_raster(
        &mut self,
        page_number: u32,
        dpi: f64,
    ) -> Result<PreparedOcrPageRaster> {
        let page_bytes = self
            .viewer
            .execute_reader_query(ReaderQuery::Page { page_number }, Some(""))?;
        let page: PageQueryResponse = serde_json::from_slice(&page_bytes)?;
        let rotation = page.rotation.rem_euclid(360);
        let user_unit = if page.user_unit.is_finite() && page.user_unit > 0.0 {
            page.user_unit
        } else {
            1.0
        };
        let view_w = page.view[2] - page.view[0];
        let view_h = page.view[3] - page.view[1];
        if !(view_w.is_finite() && view_h.is_finite() && view_w > 0.0 && view_h > 0.0) {
            self.viewer.finish_request();
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                format!("Page {page_number} has non-positive view box"),
            ));
        }
        let scale = user_unit * dpi / 72.0;
        let (mut w, mut h) = (
            (view_w * scale).ceil().max(1.0) as u32,
            (view_h * scale).ceil().max(1.0) as u32,
        );
        if matches!(rotation, 90 | 270) {
            std::mem::swap(&mut w, &mut h);
        }
        let pixels = u64::from(w) * u64::from(h);
        if pixels == 0 || pixels > OCR_MAX_RASTER_PIXELS || w.max(h) > OCR_MAX_RASTER_DIMENSION_PX {
            self.viewer.finish_request();
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "OCR raster {w}x{h} exceeds limits ({OCR_MAX_RASTER_PIXELS} pixels, {OCR_MAX_RASTER_DIMENSION_PX} px max dimension)"
                ),
            ));
        }

        // Fast path: direct scan image decode via `render_scan_cleanup_raster_session`.
        if !self.scan_session_failed {
            if self.scan_session.is_none() {
                match ScanCleanupSourceSession::open(
                    HostSource {
                        host: self.host,
                        index: 0,
                    },
                    self.len,
                ) {
                    Ok(session) => self.scan_session = Some(session),
                    Err(_) => self.scan_session_failed = true,
                }
            }
            if let Some(scan_session) = self.scan_session.as_mut() {
                let req = serde_json::to_vec(&serde_json::json!({
                    "pageNumber": page_number,
                    "dpi": dpi,
                    "renderBox": "viewport",
                    "includeAnnotations": true,
                    "nativeSamplesOnly": true,
                    "maxPixels": OCR_MAX_RASTER_PIXELS,
                }))?;
                let mut writer = P6StripWriter::new();
                if let Ok(RenderScanCleanupRasterFileReport::Rendered { width, height, .. }) =
                    render_scan_cleanup_raster_session(scan_session, &req, &mut writer)
                {
                    if let Some(rgb) = writer.finish(width, height) {
                        self.viewer.finish_request();
                        return Ok(PreparedOcrPageRaster::Rgb {
                            width,
                            height,
                            data: rgb,
                        });
                    }
                }
            }
        }

        // General PDF fallback: display-intent single-page slice rendered by `evb-pdf-tile`.
        #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
        {
            let picture_bytes = self.host.picture_bytes();
            let slice = crate::page_slice(
                &mut self.viewer,
                page_number,
                evb_pdf_reader::pdf_source::viewer::appearances::Intent::Display,
                ImageBudget::for_job(picture_bytes).slice_bytes(),
            )?;
            self.viewer.finish_request();
            let [x1, y1, x2, y2] = page.view;
            let matrix = match rotation {
                90 => [0.0, scale, scale, 0.0, -y1 * scale, -x1 * scale],
                180 => [-scale, 0.0, 0.0, scale, x2 * scale, -y1 * scale],
                270 => [0.0, -scale, -scale, 0.0, y2 * scale, x2 * scale],
                _ => [scale, 0.0, 0.0, -scale, -x1 * scale, y2 * scale],
            };
            Ok(PreparedOcrPageRaster::TileSlice {
                picture_bytes,
                slice,
                width: w as usize,
                height: h as usize,
                matrix,
            })
        }
        #[cfg(not(any(not(target_family = "wasm"), feature = "optimization")))]
        {
            self.viewer.finish_request();
            Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Tile renderer is not enabled in this build",
            ))
        }
    }
}

/// Streaming `Write` sink that strips a canonical binary PPM (`P6\n<w> <h>\n255\n`)
/// header on the fly and reserves the exact RGB payload buffer once, avoiding
/// Vec growth doubling and a second full-page allocation/copy.
struct P6StripWriter {
    header: [u8; 64],
    header_len: usize,
    newlines: u8,
    parsed: Option<(usize, usize)>,
    expected_len: usize,
    rgb: Vec<u8>,
    invalid: bool,
}

impl P6StripWriter {
    fn new() -> Self {
        Self {
            header: [0u8; 64],
            header_len: 0,
            newlines: 0,
            parsed: None,
            expected_len: 0,
            rgb: Vec::new(),
            invalid: false,
        }
    }

    fn parse_header(&mut self) -> bool {
        let Ok(text) = std::str::from_utf8(&self.header[..self.header_len]) else {
            return false;
        };
        let mut lines = text.split('\n');
        let (Some("P6"), Some(dims), Some("255"), Some(""), None) = (
            lines.next(),
            lines.next(),
            lines.next(),
            lines.next(),
            lines.next(),
        ) else {
            return false;
        };
        let Some((w_str, h_str)) = dims.split_once(' ') else {
            return false;
        };
        let (Ok(w), Ok(h)) = (w_str.parse::<usize>(), h_str.parse::<usize>()) else {
            return false;
        };
        if w == 0 || h == 0 {
            return false;
        }
        if (w as u64)
            .checked_mul(h as u64)
            .is_none_or(|p| p > OCR_MAX_RASTER_PIXELS)
        {
            return false;
        }
        let Some(expected) = w.checked_mul(h).and_then(|p| p.checked_mul(3)) else {
            return false;
        };
        if text != format!("P6\n{w} {h}\n255\n") {
            return false;
        }
        if self.rgb.try_reserve_exact(expected).is_err() {
            return false;
        }
        self.parsed = Some((w, h));
        self.expected_len = expected;
        true
    }

    fn finish(self, width: usize, height: usize) -> Option<Vec<u8>> {
        if self.invalid
            || self.parsed != Some((width, height))
            || self.rgb.len() != self.expected_len
        {
            return None;
        }
        Some(self.rgb)
    }
}

impl Write for P6StripWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.invalid {
            return Ok(buf.len());
        }
        let mut rest = buf;
        while self.parsed.is_none() && !rest.is_empty() {
            let byte = rest[0];
            rest = &rest[1..];
            if self.header_len >= self.header.len() {
                self.invalid = true;
                return Ok(buf.len());
            }
            self.header[self.header_len] = byte;
            self.header_len += 1;
            if byte == b'\n' {
                self.newlines += 1;
                if self.newlines == 3 && !self.parse_header() {
                    self.invalid = true;
                    return Ok(buf.len());
                }
            }
        }
        if !rest.is_empty() {
            let remaining = self.expected_len.saturating_sub(self.rgb.len());
            if rest.len() > remaining {
                self.invalid = true;
                self.rgb.clear();
                self.rgb.shrink_to_fit();
                return Ok(buf.len());
            }
            self.rgb.extend_from_slice(rest);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Deserialize)]
struct TextQueryEnvelope {
    kind: String,
    content: Option<TextContentResponse>,
}

fn parse_text_content(bytes: &[u8]) -> Option<TextContentResponse> {
    let envelope: TextQueryEnvelope = serde_json::from_slice(bytes).ok()?;
    if envelope.kind == "text" {
        envelope.content
    } else {
        None
    }
}

fn concat_text_items(content: &TextContentResponse) -> String {
    let mut out = String::new();
    for entry in &content.items {
        let Ok(item) = serde_json::from_value::<TextItemResponse>(entry.clone()) else {
            continue;
        };
        out.push_str(&item.str);
        if item.has_eol {
            out.push('\n');
        }
    }
    out
}

fn collect_painted_boxes<S: ByteSource>(
    reader: &mut ViewerSourceSession<S>,
    page_count: u32,
    page_numbers: &[u32],
    scans: &HashMap<u32, ScanRegions>,
    out: &mut PaintedText,
) {
    let complete = TextOptions::default();
    // Glyphs without a known character may still be read through /ActualText,
    // as `probe_page_texts` does, so those words need a box too.
    let readable = TextOptions {
        omit_unmapped_text: true,
        apply_actual_text: true,
        ..TextOptions::default()
    };
    for &page_number in page_numbers {
        if page_number == 0 || page_number > page_count {
            continue;
        }
        let geom = reader.execute_reader_query(ReaderQuery::Page { page_number }, Some(""));
        let content = [&complete, &readable].into_iter().find_map(|options| {
            let query = ReaderQuery::Text {
                page_number,
                options: options.clone(),
            };
            parse_text_content(&reader.execute_reader_query(query, Some("")).ok()?)
                .filter(|content| !content.has_unsupported_actual_text)
        });
        reader.finish_request();
        let (Ok(geom_bytes), Some(content)) = (geom, content) else {
            continue;
        };
        let Ok(page) = serde_json::from_slice::<PageQueryResponse>(&geom_bytes) else {
            continue;
        };
        if let Some(boxes) = project_painted_boxes(&page, &content) {
            if !content.has_unmapped_text
                && scans
                    .get(&page_number)
                    .is_some_and(|s| s.uncovered(&content))
            {
                out.beside_scan
                    .insert(page_number, concat_text_items(&content));
            }
            out.boxes.insert(page_number, boxes);
        }
    }
}

impl ScanRegions {
    // Compare in the unrotated crop box during the existing census. Only
    // selected pages need the displayed boxes for duplicate suppression.
    fn uncovered(&self, content: &TextContentResponse) -> bool {
        let page = PageQueryResponse {
            view: self.view,
            rotation: 0,
            user_unit: 1.,
        };
        let boxes = project_painted_boxes(&page, content).unwrap_or_default();
        self.images.iter().any(|[l, t, r, b]| {
            !boxes
                .iter()
                .any(|[x, y, u, v]| x < r && u > l && y < b && v > t)
        })
    }
}

fn project_painted_boxes(
    page: &PageQueryResponse,
    content: &TextContentResponse,
) -> Option<Vec<[f64; 4]>> {
    let [x1, y1, x2, y2] = page.view;
    let w = x2 - x1;
    let h = y2 - y1;
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return None;
    }
    let rotation = page.rotation.rem_euclid(360);
    let (vw, vh, [va, vb, vc, vd, ve, vf]) = match rotation {
        90 => (h, w, [0.0, 1.0, 1.0, 0.0, -y1, -x1]),
        180 => (w, h, [-1.0, 0.0, 0.0, 1.0, x2, -y1]),
        270 => (h, w, [0.0, -1.0, -1.0, 0.0, y2, x2]),
        _ => (w, h, [1.0, 0.0, 0.0, -1.0, -x1, y2]),
    };
    let mut boxes = Vec::new();
    for entry in &content.items {
        let Ok(item) = serde_json::from_value::<TextItemResponse>(entry.clone()) else {
            continue;
        };
        if item.str.trim().is_empty() {
            continue;
        }
        // A readable comma must not keep OCR from giving the unreadable word
        // before it a text.
        if content.has_unmapped_text && !item.str.contains(char::is_alphanumeric) {
            continue;
        }
        let [ta, tb, tc, td, te, tf] = item.transform?;
        if ![ta, tb, tc, td, te, tf].into_iter().all(f64::is_finite) {
            return None;
        }
        let sx = ta.hypot(tb);
        let sy = tc.hypot(td);
        let style = item
            .font_name
            .as_deref()
            .and_then(|name| content.styles.get(name));
        let vertical = style.is_some_and(|s| s.vertical) || item.dir.as_deref() == Some("ttb");
        let finite_pos = |v: Option<f64>| v.filter(|x| x.is_finite() && *x > 0.0);
        let finite_metric = |v: Option<f64>| v.filter(|x| x.is_finite());
        let advance = if vertical {
            finite_pos(item.height).unwrap_or(if sy > 0.0 { sy } else { sx })
        } else {
            finite_pos(item.width).unwrap_or(sx)
        };
        let cross = if vertical {
            finite_pos(item.width).unwrap_or(if sx > 0.0 { sx } else { sy })
        } else {
            finite_pos(item.height).unwrap_or(if sy > 0.0 { sy } else { sx })
        };
        if !(advance > 0.0 && cross > 0.0) {
            return None;
        }
        let raw_ascent = finite_metric(style.and_then(|s| s.ascent));
        let raw_descent = finite_metric(style.and_then(|s| s.descent));
        let ascent = raw_ascent.unwrap_or_else(|| {
            raw_descent.map_or(DEFAULT_PDF_FONT_ASCENT, |descent| 1.0 + descent)
        });
        let descent = raw_descent.unwrap_or(ascent - 1.0);
        let (cross_min, cross_max) = if (ascent - descent).abs() > 0.05 {
            (ascent.min(descent) * cross, ascent.max(descent) * cross)
        } else {
            (0.0, cross)
        };
        let (base_ux, base_uy) = if sx > 0.0 {
            (ta / sx, tb / sx)
        } else {
            (1.0, 0.0)
        };
        let (ux, uy) = if vertical {
            (base_uy, -base_ux)
        } else {
            (base_ux, base_uy)
        };
        let (vx, vy) = if vertical {
            (base_ux, base_uy)
        } else if sy > 0.0 {
            (tc / sy, td / sy)
        } else {
            (-base_uy, base_ux)
        };
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (along, across) in [
            (0.0, cross_min),
            (advance, cross_min),
            (0.0, cross_max),
            (advance, cross_max),
        ] {
            let x = te + ux * along + vx * across;
            let y = tf + uy * along + vy * across;
            let dx = va * x + vc * y + ve;
            let dy = vb * x + vd * y + vf;
            min_x = min_x.min(dx);
            min_y = min_y.min(dy);
            max_x = max_x.max(dx);
            max_y = max_y.max(dy);
        }
        let bx1 = (min_x / vw).clamp(0.0, 1.0);
        let by1 = (min_y / vh).clamp(0.0, 1.0);
        let bx2 = (max_x / vw).clamp(0.0, 1.0);
        let by2 = (max_y / vh).clamp(0.0, 1.0);
        if [bx1, by1, bx2, by2].into_iter().all(f64::is_finite) && bx2 > bx1 && by2 > by1 {
            boxes.push([bx1, by1, bx2, by2]);
        }
    }
    Some(boxes)
}

/// Validates a serialized `OcrStructuredPageLayer` JSON payload using the
/// writer's own parser and ceilings.
pub fn validate_layer_json(bytes: &[u8]) -> Result<()> {
    let _ = parse_ocr_page_layer(bytes, "ocr-page-layer")?;
    Ok(())
}

/// Streams `inputs[0]` plus batched incremental OCR text-layer revisions
/// directly into scratch `"output"`, returning `(page_count, sha256_hex)`.
/// Removes `"output"` if writing or verification fails.
pub fn write_searchable_pdf<H: Host>(
    host: &H,
    page_numbers: &[u32],
    strip_hidden_text: StripHiddenText,
    load_layer: impl Fn(usize) -> Result<Vec<u8>>,
) -> Result<(u32, String)> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct PageRef {
        page_number: u32,
        source: usize,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Instructions {
        pages: Vec<PageRef>,
        #[serde(skip_serializing_if = "StripHiddenText::is_all")]
        strip_hidden_text: StripHiddenText,
    }

    let len = host.input_len(0)?;
    let instructions = serde_json::to_vec(&Instructions {
        pages: page_numbers
            .iter()
            .enumerate()
            .map(|(index, &page_number)| PageRef {
                page_number,
                source: index,
            })
            .collect(),
        strip_hidden_text,
    })?;

    let result = (|| -> Result<(u32, String)> {
        let mut output = host.create("output")?;
        let mut hasher = Sha256::new();
        // Copy immutable source PDF in bounded 1 MiB chunks while hashing.
        let mut buffer = vec![0u8; len.min(1 << 20) as usize];
        let mut offset = 0u64;
        while offset < len {
            let take = (len - offset).min(buffer.len() as u64) as usize;
            host.read_at(0, offset, &mut buffer[..take])?;
            output.write_all(&buffer[..take])?;
            hasher.update(&buffer[..take]);
            offset += take as u64;
        }
        let page_count = ocr_text_layer_to_source_batched(
            HostSource { host, index: 0 },
            len,
            &instructions,
            load_layer,
            |_at, revision| {
                output.write_all(revision)?;
                hasher.update(revision);
                Ok(revision.to_vec())
            },
        )?;
        output.flush()?;
        let mut digest = String::with_capacity(64);
        for byte in hasher.finalize() {
            write!(digest, "{byte:02x}")?;
        }
        Ok((page_count, digest))
    })();

    if result.is_err() {
        let _ = host.remove("output");
    }
    result
}

#[cfg(test)]
mod ocr_dpi_tests {
    use super::*;

    #[test]
    fn scales_oversized_pages_to_fit_ocr_limits_and_refuses_hostile_sizes() {
        // Ordinary A4 at 300 DPI fits without scaling.
        assert_eq!(bounded_ocr_dpi(595.28, 841.89, 300.0), Some(300.0));

        // A3 at 600 DPI (69.6 MP) scales down to fit <= 45 MP.
        let a3_dpi = bounded_ocr_dpi(841.89, 1190.55, 600.0).expect("A3 scales");
        assert!((450.0..600.0).contains(&a3_dpi), "got {a3_dpi}");
        let a3_w = (841.89 * a3_dpi / 72.0).ceil() as u64;
        let a3_h = (1190.55 * a3_dpi / 72.0).ceil() as u64;
        assert!(a3_w * a3_h <= OCR_MAX_RASTER_PIXELS);

        // A0 at 300 DPI (139.5 MP) scales down to fit <= 45 MP.
        let a0_dpi = bounded_ocr_dpi(2384.0, 3370.0, 300.0).expect("A0 scales");
        assert!((165.0..300.0).contains(&a0_dpi), "got {a0_dpi}");
        let a0_w = (2384.0 * a0_dpi / 72.0).ceil() as u64;
        let a0_h = (3370.0 * a0_dpi / 72.0).ceil() as u64;
        assert!(a0_w * a0_h <= OCR_MAX_RASTER_PIXELS);

        // Tall banner fits within Tesseract's 32,767 px max dimension.
        let banner_dpi = bounded_ocr_dpi(72.0, 10_000.0, 300.0).expect("banner scales");
        assert!((10_000.0 * banner_dpi / 72.0).ceil() as u32 <= OCR_MAX_RASTER_DIMENSION_PX);

        // Hostile 5,000,000 pt page cannot fit even at 1 DPI -> None (clear TooLarge refusal).
        assert_eq!(bounded_ocr_dpi(5_000_000.0, 5_000_000.0, 300.0), None);
    }

    #[test]
    fn p6_strip_writer_streams_exact_rgb_across_arbitrary_chunks() {
        let width = 17usize;
        let height = 9usize;
        let payload: Vec<u8> = (0..width * height * 3)
            .map(|i| ((i * 37 + 11) % 251) as u8)
            .collect();
        let mut full = format!("P6\n{width} {height}\n255\n").into_bytes();
        full.extend_from_slice(&payload);

        for chunk_size in [1usize, 3, 7, 13, 64, full.len()] {
            let mut w = P6StripWriter::new();
            for chunk in full.chunks(chunk_size) {
                w.write_all(chunk).unwrap();
            }
            let got = w.finish(width, height).expect("valid stream");
            assert_eq!(got, payload);
        }

        // Reject dimension mismatch, trailing byte, truncated payload, and oversized header.
        let mut wrong_dim = P6StripWriter::new();
        wrong_dim.write_all(&full).unwrap();
        assert!(wrong_dim.finish(width + 1, height).is_none());

        let mut trailing = P6StripWriter::new();
        trailing.write_all(&full).unwrap();
        trailing.write_all(&[0u8]).unwrap();
        assert!(trailing.finish(width, height).is_none());

        let mut truncated = P6StripWriter::new();
        truncated.write_all(&full[..full.len() - 1]).unwrap();
        assert!(truncated.finish(width, height).is_none());

        let mut oversized = P6StripWriter::new();
        oversized.write_all(b"P6\n100000 100000\n255\n").unwrap();
        assert!(oversized.finish(100_000, 100_000).is_none());

        let mut non_canonical = P6StripWriter::new();
        non_canonical.write_all(b"P6\n01 1\n255\nabc").unwrap();
        assert!(non_canonical.finish(1, 1).is_none());
    }
}
