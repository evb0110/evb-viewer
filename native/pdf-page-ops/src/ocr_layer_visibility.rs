//! OCR text-visibility inspection: reports whether each page carries an EVB
//! OCR layer, visible painted text, replaceable hidden text, drawn raster scan
//! coverage, and page rotation, and can produce an incremental PDF patch that
//! omits marked EVB OCR streams so repeat runs probe painted text directly.

use super::*;
use crate::ocr_layer_contents::{
    is_evb_ocr_layer_stream, read_content_stream, stream_content_operations, Clip, PageTextScan,
    MAX_OCR_CONTENT_STREAM_BYTES,
};
use crate::split_pages::PdfMatrix;
use base64::Engine as _;

pub(crate) const OCR_TEXT_VISIBILITY_FORMAT: &str = "evb-pdf-ocr-text-visibility";
pub(crate) const OCR_TEXT_VISIBILITY_SCHEMA_VERSION: u32 = 5;

/// Maximum Form XObject nesting depth inspected for text and image coverage.
pub(crate) const MAX_OCR_VISIBILITY_FORM_DEPTH: usize = 16;
/// Maximum Form XObject decoded bytes read per page.
const MAX_OCR_VISIBILITY_FORM_BYTES: usize = MAX_OCR_CONTENT_STREAM_BYTES;
/// Maximum Form XObject visits per page shared across cover proof and inspection.
pub(crate) const MAX_OCR_PAGE_FORM_VISITS: usize = 512;
/// Minimum raster pixel dimensions to count as a scanned image rather than a
/// stretched 1x1 background fill, 1-pixel gradient ramp, or tiny UI bullet.
const MIN_SCAN_IMAGE_LONG_EDGE_PX: f64 = 100.0;
const MIN_SCAN_IMAGE_SHORT_EDGE_PX: f64 = 8.0;
/// Cap on joined pictures per page so exact 2D union stays bounded.
pub(crate) const MAX_IMAGE_COVERAGE_RECTS: usize = 256;
/// Cap on image draws measured per page: a Letter page of 16 pt tiles has 1900.
const MAX_IMAGE_COVERAGE_TILES: usize = 65_536;
/// Distance below which two tile edges are the same edge.
const TILE_EDGE_NOISE_PT: f64 = 0.02;

/// `ocr-text-visibility` stdout; `@contracts/pdfOcrTextVisibility` decodes it.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrTextVisibilityReport {
    pub(crate) format: String,
    pub(crate) schema_version: u32,
    pub(crate) pages: Vec<OcrPageTextVisibility>,
    /// Present only when `--strip-evb-ocr-increment` is requested: base64 bytes
    /// of an incremental PDF append that omits marked EVB OCR streams from the
    /// requested pages while leaving painted text and images untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) strip_increment_base64: Option<String>,
}

/// What OCR may replace on one page, in the writer's own terms.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrPageTextVisibility {
    pub(crate) page_number: u32,
    /// Only a known full view permits whole-layer substitution in visible search.
    pub(crate) uncropped: bool,
    /// The page carries a layer EVB's OCR wrote, which the writer removes whole.
    pub(crate) evb_ocr_layer: bool,
    /// The page paints text, in its own content or in a Form XObject it draws.
    pub(crate) painted_text: bool,
    /// Hidden text needing replacement, including legacy EVB line-wide ActualText.
    pub(crate) hidden_text: bool,
    /// Text the inspection could not read, or hidden text the writer keeps.
    pub(crate) uncertain: Option<String>,
    /// Why the writer refuses to replace this page's text.
    pub(crate) unsupported: Option<String>,
    /// The EVB OCR layer's lines in the order Tesseract wrote them, with where
    /// each stands, when the caller asked for them and the layer is inline.
    pub(crate) evb_ocr_lines: Option<Vec<OcrLayerLine>>,
    /// Fraction of the visible page area covered by qualifying drawn raster images (`0.0..=1.0`).
    pub(crate) image_coverage: f64,
    #[serde(skip)]
    pub(crate) scans: Option<ScanRegions>,
    /// Fraction of the visible page area covered by qualifying 1-bit monochrome
    /// (`ImageMask` or `BitsPerComponent == 1`) scan images (`0.0..=1.0`).
    pub(crate) bitonal_image_coverage: f64,
    /// Page clockwise rotation in degrees (`0`, `90`, `180`, or `270`).
    pub(crate) rotation: u16,
}

/// Unrotated page and large image rectangles for the in-process text census.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanRegions {
    pub(crate) view: [f64; 4],
    pub(crate) images: Vec<[f64; 4]>,
}

/// One recognized line of an EVB OCR layer, in the layer's text space (y up).
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrLayerLine {
    /// Tesseract's text block, counted from zero; a block is one region of the page.
    pub(crate) block: u32,
    pub(crate) text: String,
    /// Origin of the first glyph.
    pub(crate) left: f64,
    /// Origin of the last glyph.
    pub(crate) right: f64,
    pub(crate) baseline: f64,
    /// Font size, scaled by the text matrix.
    pub(crate) size: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) role: Option<OcrBlockRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) heading_level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) paragraph_break: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) table_cell: Option<OcrTableCellLocation>,
}

/// Single page-wide byte-decode and visit budget shared across repeated
/// `PageCover::covers` proofs and Form text/image inspection so a page cannot
/// reset its allowance on every Form draw.
pub(crate) struct PageFormBudget {
    remaining_bytes: Cell<usize>,
    remaining_visits: Cell<usize>,
    exhausted: Cell<bool>,
}

impl PageFormBudget {
    pub(crate) fn new(max_bytes: usize, max_visits: usize) -> Self {
        Self {
            remaining_bytes: Cell::new(max_bytes),
            remaining_visits: Cell::new(max_visits),
            exhausted: Cell::new(false),
        }
    }

    pub(crate) fn default_page() -> Self {
        Self::new(MAX_OCR_CONTENT_STREAM_BYTES, MAX_OCR_PAGE_FORM_VISITS)
    }

    pub(crate) fn remaining_bytes(&self) -> usize {
        self.remaining_bytes.get()
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        self.exhausted.get()
    }

    fn mark_exhausted(&self) {
        self.exhausted.set(true);
    }

    fn try_visit(&self) -> bool {
        if self.exhausted.get() {
            return false;
        }
        let visits = self.remaining_visits.get();
        if visits == 0 {
            self.exhausted.set(true);
            return false;
        }
        self.remaining_visits.set(visits - 1);
        true
    }

    fn charge_bytes(&self, len: usize) -> bool {
        let remaining = self.remaining_bytes.get();
        if len > remaining {
            self.exhausted.set(true);
            return false;
        }
        self.remaining_bytes.set(remaining - len);
        true
    }
}

enum FormStreamRead {
    Bytes(Vec<u8>),
    BudgetExceeded,
    Unreadable,
}

fn read_form_stream_with_budget(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    object_id: Option<ObjectId>,
    stream: &Stream,
    budget: &PageFormBudget,
) -> FormStreamRead {
    if budget.is_exhausted() {
        return FormStreamRead::BudgetExceeded;
    }
    let remaining = budget.remaining_bytes();
    if remaining == 0 {
        budget.mark_exhausted();
        return FormStreamRead::BudgetExceeded;
    }
    let is_lopdf_limit = |error: &lopdf::Error| {
        matches!(
            error,
            lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. })
        )
    };
    let loaded = if let Some(id) =
        object_id.filter(|id| incremental.unavailable_base_streams.contains(id))
    {
        let Some(source) = structural else {
            return FormStreamRead::Unreadable;
        };
        match source.raw_stream(id, remaining) {
            Ok(raw) => {
                let mut transient = stream.clone();
                transient.set_content(raw);
                std::borrow::Cow::Owned(transient)
            }
            Err(error) => {
                if error
                    .downcast_ref::<NativeError>()
                    .is_some_and(|native| native.code == NativeErrorCode::TooLarge)
                {
                    budget.mark_exhausted();
                    return FormStreamRead::BudgetExceeded;
                }
                return FormStreamRead::Unreadable;
            }
        }
    } else {
        std::borrow::Cow::Borrowed(stream)
    };
    if !budget.charge_bytes(loaded.content.len()) {
        return FormStreamRead::BudgetExceeded;
    }
    let has_filters = loaded.dict.get(b"Filter").ok().is_some_and(|filter| {
        !filter.is_null() && !matches!(filter, Object::Array(items) if items.is_empty())
    });
    if !has_filters {
        return FormStreamRead::Bytes(match loaded {
            std::borrow::Cow::Owned(stream) => stream.content,
            std::borrow::Cow::Borrowed(stream) => stream.content.clone(),
        });
    }
    let decode_limit = budget.remaining_bytes();
    match crate::load_policy::decompressed_stream_with_limit_in_document(
        &incremental.previous_document,
        &loaded,
        decode_limit,
    ) {
        Ok(bytes) => {
            if !budget.charge_bytes(bytes.len()) {
                return FormStreamRead::BudgetExceeded;
            }
            FormStreamRead::Bytes(bytes)
        }
        Err(error) if is_lopdf_limit(&error) => {
            budget.mark_exhausted();
            FormStreamRead::BudgetExceeded
        }
        Err(_) => FormStreamRead::Unreadable,
    }
}

fn resolve_visible_page_rect(document: &Document, page_id: ObjectId) -> Option<(PdfRect, bool)> {
    use crate::page_geometry::{
        inherited_owner, intersect_rect, pdf_rects_equal, resolve_inherited_box,
    };

    let media = resolve_inherited_box(document, page_id, b"MediaBox").ok()?;
    // Coverage falls back to the media box even for an unreadable or disjoint crop.
    let crop = match inherited_owner(document, page_id, b"CropBox", None) {
        Ok(None) => Some(media),
        Ok(Some(owner)) => resolve_inherited_box(document, owner, b"CropBox")
            .ok()
            .and_then(|crop| intersect_rect(crop, media)),
        Err(_) => None,
    };
    Some((
        crop.unwrap_or(media),
        crop.is_some_and(|rect| pdf_rects_equal(rect, media)),
    ))
}

/// Transforms `rect` through `ctm` and returns its axis-aligned bounding box
/// when every corner is finite and has non-negative extent.
pub(crate) fn transform_rect_bbox(ctm: PdfMatrix, rect: PdfRect) -> Option<PdfRect> {
    if !is_finite_pdf_matrix(&ctm) {
        return None;
    }
    let corners = [
        (rect.x1, rect.y1),
        (rect.x2, rect.y1),
        (rect.x1, rect.y2),
        (rect.x2, rect.y2),
    ];
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (x, y) in corners {
        let px = ctm.a * x + ctm.c * y + ctm.e;
        let py = ctm.b * x + ctm.d * y + ctm.f;
        if !px.is_finite() || !py.is_finite() {
            return None;
        }
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    Some(PdfRect {
        x1: min_x,
        y1: min_y,
        x2: max_x,
        y2: max_y,
    })
}

pub(crate) fn intersect_positive_rect(left: PdfRect, right: PdfRect) -> Option<PdfRect> {
    let x1 = left.x1.max(right.x1);
    let y1 = left.y1.max(right.y1);
    let x2 = left.x2.min(right.x2);
    let y2 = left.y2.min(right.y2);
    (x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite() && x2 > x1 && y2 > y1)
        .then_some(PdfRect { x1, y1, x2, y2 })
}

/// One drawn image, clipped to the visible page. `px` holds its source samples
/// along the page's x and y axes, `step` the page length of one sample.
#[derive(Clone, Copy)]
struct ImageTile {
    rect: PdfRect,
    px: [f64; 2],
    step: [f64; 2],
}

impl ImageTile {
    /// A scan, not a stretched 1x1 background fill, a 1-pixel gradient ramp or
    /// a tiny bullet.
    fn is_scan(&self) -> bool {
        self.px[0].max(self.px[1]) >= MIN_SCAN_IMAGE_LONG_EDGE_PX
            && self.px[0].min(self.px[1]) >= MIN_SCAN_IMAGE_SHORT_EDGE_PX
    }

    fn turned(self) -> Self {
        let PdfRect { x1, y1, x2, y2 } = self.rect;
        Self {
            rect: PdfRect {
                x1: y1,
                y1: x1,
                x2: y2,
                y2: x2,
            },
            px: [self.px[1], self.px[0]],
            step: [self.step[1], self.step[0]],
        }
    }
}

/// Numbers edges so that edges equal up to rounding noise share a number.
fn edge_ids(tiles: &[ImageTile], edge: impl Fn(&PdfRect) -> f64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..tiles.len()).collect();
    order.sort_by(|&a, &b| edge(&tiles[a].rect).total_cmp(&edge(&tiles[b].rect)));
    let mut ids = vec![0; tiles.len()];
    for pair in order.windows(2) {
        let gap = edge(&tiles[pair[1]].rect) - edge(&tiles[pair[0]].rect);
        ids[pair[1]] = ids[pair[0]] + usize::from(gap > TILE_EDGE_NOISE_PT);
    }
    ids
}

/// Joins tiles that share both y edges and continue each other along x.
fn join_rows(tiles: Vec<ImageTile>) -> Vec<ImageTile> {
    let low = edge_ids(&tiles, |r| r.y1);
    let high = edge_ids(&tiles, |r| r.y2);
    let mut order: Vec<usize> = (0..tiles.len()).collect();
    order.sort_by(|&a, &b| {
        (low[a], high[a])
            .cmp(&(low[b], high[b]))
            .then(tiles[a].rect.x1.total_cmp(&tiles[b].rect.x1))
    });
    let mut joined: Vec<((usize, usize), ImageTile)> = Vec::new();
    for i in order {
        let (row, tile) = ((low[i], high[i]), tiles[i]);
        // Producers round tile edges, so neighbours may miss by one sample.
        let slack = tile.step[0].min(1.0);
        match joined.last_mut() {
            Some((last_row, last)) if *last_row == row && tile.rect.x1 <= last.rect.x2 + slack => {
                let more = tile.rect.x2 - last.rect.x2;
                if more > 0.0 {
                    last.px[0] += more / tile.step[0];
                    last.rect.x2 = tile.rect.x2;
                }
                last.px[1] = last.px[1].max(tile.px[1]);
            }
            _ => joined.push((row, tile)),
        }
    }
    joined.into_iter().map(|(_, tile)| tile).collect()
}

/// The scans a page's image draws form. Many producers store one scan as a
/// grid of small tiles or as thin strips, so size is judged after joining.
fn scan_rects(tiles: Vec<ImageTile>) -> Vec<PdfRect> {
    let columns = join_rows(tiles).into_iter().map(ImageTile::turned);
    let mut scans: Vec<PdfRect> = join_rows(columns.collect())
        .into_iter()
        .filter(ImageTile::is_scan)
        .map(|tile| tile.turned().rect)
        .collect();
    // Over the cap, keep a lower bound rather than crediting unpainted space.
    let area = |r: &PdfRect| r.width() * r.height();
    scans.sort_by(|a, b| area(b).total_cmp(&area(a)));
    scans.truncate(MAX_IMAGE_COVERAGE_RECTS);
    scans
}

fn image_pixels(document: &Document, dict: &Dictionary) -> Option<[f64; 2]> {
    let width = dict
        .get(b"Width")
        .ok()
        .and_then(|raw| document.resolved(raw).ok())
        .and_then(|obj| obj.as_i64().ok());
    let height = dict
        .get(b"Height")
        .ok()
        .and_then(|raw| document.resolved(raw).ok())
        .and_then(|obj| obj.as_i64().ok());
    match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some([w as f64, h as f64]),
        _ => None,
    }
}

fn is_bitonal_scan_image(document: &Document, dict: &Dictionary) -> bool {
    let is_mask = dict
        .get(b"ImageMask")
        .ok()
        .and_then(|raw| document.resolved(raw).ok())
        .and_then(|obj| obj.as_bool().ok())
        .unwrap_or(false);
    if is_mask {
        return true;
    }
    dict.get(b"BitsPerComponent")
        .ok()
        .and_then(|raw| document.resolved(raw).ok())
        .and_then(|obj| obj.as_i64().ok())
        == Some(1)
}

/// Exact area of the union of axis-aligned positive-area rectangles.
fn union_rect_area(rects: &[PdfRect]) -> f64 {
    if rects.is_empty() {
        return 0.0;
    }
    let mut xs = Vec::with_capacity(rects.len() * 2);
    for rect in rects {
        xs.push(rect.x1);
        xs.push(rect.x2);
    }
    xs.sort_by(f64::total_cmp);
    xs.dedup();
    let mut total = 0.0;
    let mut intervals: Vec<(f64, f64)> = Vec::new();
    for pair in xs.windows(2) {
        let (x1, x2) = (pair[0], pair[1]);
        let dx = x2 - x1;
        if dx <= 0.0 {
            continue;
        }
        intervals.clear();
        for rect in rects {
            if rect.x1 <= x1 && rect.x2 >= x2 {
                intervals.push((rect.y1, rect.y2));
            }
        }
        if intervals.is_empty() {
            continue;
        }
        intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut cur = intervals[0];
        let mut covered_y = 0.0;
        for &(y1, y2) in &intervals[1..] {
            if y1 <= cur.1 {
                cur.1 = cur.1.max(y2);
            } else {
                covered_y += cur.1 - cur.0;
                cur = (y1, y2);
            }
        }
        covered_y += cur.1 - cur.0;
        total += dx * covered_y;
    }
    total
}

const MIN_IMAGE_BBOX_FILL_RATIO: f64 = 0.85;

fn is_near_axis_aligned_unit_quad(ctm: PdfMatrix, raw_bbox: PdfRect) -> bool {
    let bbox_area = raw_bbox.width().max(0.0) * raw_bbox.height().max(0.0);
    let quad_area = (ctm.a * ctm.d - ctm.b * ctm.c).abs();
    bbox_area.is_finite()
        && quad_area.is_finite()
        && bbox_area > 0.0
        && quad_area >= MIN_IMAGE_BBOX_FILL_RATIO * bbox_area
}

fn push_image_tile(tiles: &mut Vec<ImageTile>, tile: ImageTile) {
    if tiles.len() < MAX_IMAGE_COVERAGE_TILES {
        tiles.push(tile);
    }
}

/// What on a page hides text drawn before it. A scanned page from some
/// producers (Gallica, Haywood, and others) paints its OCR text in a visible
/// mode and then draws an opaque scan (directly or through a chain of inert
/// Form XObjects) over the whole page; that text is as hidden as `3 Tr` text
/// and is OCR from another app, not the document's own.
pub(crate) struct PageCover<'a> {
    /// The visible page box, the crop box within the media box.
    visible: PdfRect,
    /// Page resources used to resolve top-level `Do` names.
    resources: std::borrow::Cow<'a, Dictionary>,
    /// Shared page-wide Form decode and visit budget across all draws.
    pub(crate) budget: PageFormBudget,
}

impl<'a> PageCover<'a> {
    pub(crate) fn read(document: &Document, page_id: ObjectId) -> Option<PageCover<'static>> {
        let (visible, _) = resolve_visible_page_rect(document, page_id)?;
        let resources = page_resources(document, page_id).ok()?;
        let xobjects = resources
            .get(b"XObject")
            .ok()
            .and_then(|object| document.resolved(object).ok())
            .and_then(|object| object.as_dict().ok())?;
        (!xobjects.is_empty()).then_some(PageCover {
            visible,
            resources: std::borrow::Cow::Owned(resources),
            budget: PageFormBudget::default_page(),
        })
    }

    pub(crate) fn from_resources(
        document: &Document,
        visible: PdfRect,
        resources: &'a Dictionary,
    ) -> Option<Self> {
        let xobjects = resources
            .get(b"XObject")
            .ok()
            .and_then(|object| document.resolved(object).ok())
            .and_then(|object| object.as_dict().ok())?;
        (!xobjects.is_empty()).then_some(Self {
            visible,
            resources: std::borrow::Cow::Borrowed(resources),
            budget: PageFormBudget::default_page(),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_budget(mut self, max_bytes: usize, max_visits: usize) -> Self {
        self.budget = PageFormBudget::new(max_bytes, max_visits);
        self
    }

    /// Whether drawing `name` under `ctm` paints an opaque scan (direct or via
    /// a bounded chain of inert Form XObjects) over the whole visible page.
    pub(crate) fn covers(
        &self,
        incremental: &IncrementalDocument,
        structural: Option<StructuralSource<'_>>,
        name: &[u8],
        ctm: PdfMatrix,
    ) -> bool {
        let mut active_path = Vec::new();
        prove_opaque_cover(
            incremental,
            structural,
            self.visible,
            self.resources.as_ref(),
            name,
            ctm,
            &mut active_path,
            &self.budget,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn prove_opaque_cover(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    visible: PdfRect,
    resources: &Dictionary,
    name: &[u8],
    ctm: PdfMatrix,
    active_path: &mut Vec<ObjectId>,
    budget: &PageFormBudget,
) -> bool {
    let document = &incremental.previous_document;
    let Some(entry) = resources
        .get(b"XObject")
        .ok()
        .and_then(|xobjects| document.resolved(xobjects).ok())
        .and_then(|xobjects| xobjects.as_dict().ok())
        .and_then(|xobjects| xobjects.get(name).ok())
    else {
        return false;
    };
    let Some((object_id, Object::Stream(stream))) = resolve_object_with_id(document, entry) else {
        return false;
    };
    let subtype = stream
        .dict
        .get(b"Subtype")
        .ok()
        .and_then(|object| document.resolved(object).ok())
        .and_then(|object| object.as_name().ok());
    match subtype {
        Some(b"Image") => {
            let dict = &stream.dict;
            let image_mask_ok = match dict.get(b"ImageMask") {
                Err(_) => true,
                Ok(raw) => matches!(
                    document.resolved(raw).ok(),
                    Some(Object::Boolean(false) | Object::Null)
                ),
            };
            let smask_in_data_ok = match dict.get(b"SMaskInData") {
                Err(_) => true,
                Ok(raw) => match document.resolved(raw).ok() {
                    Some(Object::Null) => true,
                    Some(obj) => obj.as_i64().ok() == Some(0),
                    None => false,
                },
            };
            image_mask_ok
                && smask_in_data_ok
                && !dict.has(b"SMask")
                && !dict.has(b"Mask")
                && !dict.has(b"OC")
                && rect_covers_visible(
                    ctm,
                    PdfRect {
                        x1: 0.0,
                        y1: 0.0,
                        x2: 1.0,
                        y2: 1.0,
                    },
                    visible,
                )
        }
        Some(b"Form") => {
            if budget.is_exhausted()
                || object_id.is_some_and(|id| active_path.contains(&id))
                || active_path.len() >= MAX_OCR_VISIBILITY_FORM_DEPTH
                || stream.dict.has(b"Group")
                || stream.dict.has(b"OC")
            {
                return false;
            }
            let Some([bx1, by1, bx2, by2]) = stream
                .dict
                .get(b"BBox")
                .ok()
                .and_then(|raw| resolve_finite_numbers::<4>(document, raw))
            else {
                return false;
            };
            let form_matrix = match stream.dict.get(b"Matrix") {
                Err(_) => PdfMatrix::IDENTITY,
                Ok(raw) => match document.resolved(raw).ok() {
                    Some(Object::Null) => PdfMatrix::IDENTITY,
                    Some(_) => match resolve_finite_numbers::<6>(document, raw) {
                        Some(values) => PdfMatrix::from_values(values),
                        None => return false,
                    },
                    None => return false,
                },
            };
            let form_ctm = ctm.concat(form_matrix);
            if !rect_covers_visible(
                form_ctm,
                PdfRect {
                    x1: bx1,
                    y1: by1,
                    x2: bx2,
                    y2: by2,
                },
                visible,
            ) {
                return false;
            }
            let form_resources = match stream.dict.get(b"Resources") {
                Err(_) => resources,
                Ok(raw) => match document.resolved(raw).ok() {
                    Some(Object::Dictionary(dict)) => dict,
                    Some(Object::Null) => resources,
                    _ => return false,
                },
            };
            if !budget.try_visit() {
                return false;
            }
            let FormStreamRead::Bytes(mut bytes) =
                read_form_stream_with_budget(incremental, structural, object_id, stream, budget)
            else {
                return false;
            };
            let mut cur_ctm = Some(form_ctm);
            let mut plain = true;
            let mut saved = Vec::new();
            let mut marked_optional = Vec::new();
            let mut saw_do = false;
            let mut proved = false;
            let mut rejected = false;
            let Ok(Some(_)) = stream_content_operations(&mut bytes, |operation| {
                match operation.operator.as_str() {
                    "q" => saved.push((cur_ctm, plain)),
                    "Q" => {
                        let Some((saved_ctm, saved_plain)) = saved.pop() else {
                            rejected = true;
                            return false;
                        };
                        cur_ctm = saved_ctm;
                        plain = saved_plain;
                    }
                    "cm" => {
                        cur_ctm = cur_ctm
                            .zip(PdfMatrix::from_operation(operation).filter(is_finite_pdf_matrix))
                            .map(|(left, right)| left.concat(right))
                            .filter(is_finite_pdf_matrix);
                    }
                    "BMC" => marked_optional.push(false),
                    "BDC" => marked_optional.push(
                        operation
                            .operands
                            .first()
                            .is_some_and(|tag| tag.as_name().is_ok_and(|tag| tag == b"OC")),
                    ),
                    "EMC" => {
                        if marked_optional.pop().is_none() {
                            rejected = true;
                            return false;
                        }
                    }
                    "Do" => {
                        if saw_do || !plain || marked_optional.contains(&true) {
                            rejected = true;
                            return false;
                        }
                        saw_do = true;
                        let Some(draw_ctm) = cur_ctm else {
                            rejected = true;
                            return false;
                        };
                        if operation.operands.len() != 1 {
                            rejected = true;
                            return false;
                        }
                        let Ok(child_name) = operation.operands[0].as_name() else {
                            rejected = true;
                            return false;
                        };
                        if let Some(id) = object_id {
                            active_path.push(id);
                        }
                        let child_proved = prove_opaque_cover(
                            incremental,
                            structural,
                            visible,
                            form_resources,
                            child_name,
                            draw_ctm,
                            active_path,
                            budget,
                        );
                        if object_id.is_some() {
                            active_path.pop();
                        }
                        if !child_proved {
                            rejected = true;
                            return false;
                        }
                        proved = true;
                    }
                    operator if is_inert_cover_form_operator(operator) => {}
                    _ => {
                        rejected = true;
                        return false;
                    }
                }
                true
            }) else {
                return false;
            };
            !rejected && proved
        }
        _ => false,
    }
}

/// What one page shows beyond the scan of its own content: text in the Form
/// XObjects it draws, and content that could not be read.
pub(crate) struct PageTextInspection<'a> {
    pub(crate) structural: Option<StructuralSource<'a>>,
    active_path: Vec<ObjectId>,
    inspected_forms: usize,
    decoded_bytes: usize,
    pub(crate) painted: bool,
    pub(crate) uncertain: Option<&'static str>,
}

impl<'a> PageTextInspection<'a> {
    pub(crate) fn new(structural: Option<StructuralSource<'a>>) -> Self {
        Self {
            structural,
            active_path: Vec::new(),
            inspected_forms: 0,
            decoded_bytes: 0,
            painted: false,
            uncertain: None,
        }
    }

    pub(crate) fn doubt(&mut self, reason: &'static str) {
        self.uncertain.get_or_insert(reason);
    }

    pub(crate) fn inspect_document(
        &mut self,
        document: &Document,
        resources: &Dictionary,
        name: &[u8],
        mode: i64,
        depth: usize,
    ) -> Result<()> {
        let Some(entry) = resources
            .get(b"XObject")
            .ok()
            .and_then(|xobjects| document.resolved(xobjects).ok())
            .and_then(|xobjects| xobjects.as_dict().ok())
            .and_then(|xobjects| xobjects.get(name).ok())
        else {
            self.doubt("a drawn XObject could not be resolved");
            return Ok(());
        };
        let Some((form_id, Object::Stream(stream))) = resolve_object_with_id(document, entry)
        else {
            self.doubt("a drawn XObject could not be read");
            return Ok(());
        };
        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|obj| document.resolved(obj).ok())
            .and_then(|obj| obj.as_name().ok());
        match subtype {
            Some(b"Form") => {}
            Some(b"Image") => return Ok(()),
            _ => {
                self.doubt("a drawn XObject has an unknown subtype");
                return Ok(());
            }
        }
        if form_id.is_some_and(|id| self.active_path.contains(&id)) {
            self.doubt("Form XObjects contain a reference cycle");
            return Ok(());
        }
        if depth >= MAX_OCR_VISIBILITY_FORM_DEPTH {
            self.doubt("Form XObjects are nested too deeply to inspect");
            return Ok(());
        }
        if self.inspected_forms >= MAX_OCR_PAGE_FORM_VISITS {
            self.doubt("the page's Form XObjects exceed the inspection budget");
            return Ok(());
        }
        self.inspected_forms += 1;
        let form_resources = match stream.dict.get(b"Resources") {
            Ok(object) => match document.resolved(object).ok() {
                Some(Object::Dictionary(dict)) => dict,
                Some(Object::Null) => resources,
                _ => {
                    self.doubt("a Form XObject's resources could not be read");
                    return Ok(());
                }
            },
            Err(_) => resources,
        }
        .clone();
        let Some(mut bytes) =
            crate::plain_stream_with_limit(stream, MAX_OCR_CONTENT_STREAM_BYTES).ok()
        else {
            self.doubt("a Form XObject's content could not be read");
            return Ok(());
        };
        self.decoded_bytes = self.decoded_bytes.saturating_add(bytes.len());
        if self.decoded_bytes > MAX_OCR_VISIBILITY_FORM_BYTES {
            self.doubt("the page's Form XObjects exceed the inspection budget");
            return Ok(());
        }
        let mut scan = PageTextScan::default();
        scan.mode = mode;
        let mut draws = Vec::new();
        let mut malformed_draw = false;
        let Ok(Some(_)) = scan.scan_bytes(
            &mut bytes,
            |_| {},
            |draw_name, draw_mode, _, _, _| {
                match draw_name {
                    Some(draw_name) => draws.push((draw_name.to_vec(), draw_mode)),
                    None => malformed_draw = true,
                }
                false
            },
        ) else {
            self.doubt("a Form XObject's content could not be parsed");
            return Ok(());
        };
        if malformed_draw {
            self.doubt("a Form XObject has a malformed draw");
        }
        self.painted |= scan.painted;
        if scan.unsupported.is_some() && !scan.painted {
            self.doubt("text inside a Form XObject cannot be preserved");
        }
        if scan.hidden {
            self.doubt("hidden text inside a Form XObject is not removed by OCR replacement");
        }
        if let Some(id) = form_id {
            self.active_path.push(id);
        }
        let result = draws.into_iter().try_for_each(|(child, child_mode)| {
            self.inspect_document(document, &form_resources, &child, child_mode, depth + 1)
        });
        if form_id.is_some() {
            self.active_path.pop();
        }
        result
    }
}

pub(crate) fn form_text_omission(source: &Document, page_id: ObjectId) -> Result<()> {
    let mut bytes = crate::page_content_with_limit(source, page_id, MAX_OCR_CONTENT_STREAM_BYTES)?;
    let resources = page_resources(source, page_id)?;
    let mut scan = PageTextScan::default();
    let mut draws = Vec::new();
    let mut malformed = false;
    if scan
        .scan_bytes(
            &mut bytes,
            |_| {},
            |name, mode, _, _, _| {
                match name {
                    Some(name) => draws.push((name.to_vec(), mode)),
                    None => malformed = true,
                }
                false
            },
        )?
        .is_none()
    {
        return Err("Failed to parse page content stream".into());
    }
    if malformed {
        return Err("overlay-text cannot inspect a malformed XObject draw".into());
    }
    let mut inspection = PageTextInspection::new(None);
    for (name, mode) in draws {
        inspection.inspect_document(source, &resources, &name, mode, 0)?;
    }
    if inspection.painted || inspection.uncertain.is_some() {
        return Err(format!(
            "overlay-text cannot preserve Form XObject text: {}",
            inspection
                .uncertain
                .unwrap_or("text is drawn inside a Form XObject")
        )
        .into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn inspect_xobject_with_budget(
    incremental: &IncrementalDocument,
    inspection: &mut PageTextInspection,
    budget: &PageFormBudget,
    resources: &Dictionary,
    name: &[u8],
    mode: i64,
    draw_ctm: Option<PdfMatrix>,
    clip_bounds: Clip,
    count_images: bool,
    image_tiles: &mut Vec<ImageTile>,
    bitonal_image_tiles: &mut Vec<ImageTile>,
    depth: usize,
    active_path: &mut Vec<ObjectId>,
) {
    let document = &incremental.previous_document;
    let Some(entry) = resources
        .get(b"XObject")
        .ok()
        .and_then(|xobjects| document.resolved(xobjects).ok())
        .and_then(|xobjects| xobjects.as_dict().ok())
        .and_then(|xobjects| xobjects.get(name).ok())
    else {
        inspection.doubt("a drawn XObject could not be resolved");
        return;
    };
    let Some((form_id, Object::Stream(stream))) = resolve_object_with_id(document, entry) else {
        inspection.doubt("a drawn XObject could not be read");
        return;
    };
    let subtype = stream
        .dict
        .get(b"Subtype")
        .ok()
        .and_then(|obj| document.resolved(obj).ok())
        .and_then(|obj| obj.as_name().ok());
    match subtype {
        Some(b"Form") => {}
        Some(b"Image") => {
            if count_images && !stream.dict.has(b"OC") {
                if let (Some(ctm), Some([w, h])) = (draw_ctm, image_pixels(document, &stream.dict))
                {
                    if let Some(raw) = transform_rect_bbox(
                        ctm,
                        PdfRect {
                            x1: 0.,
                            y1: 0.,
                            x2: 1.,
                            y2: 1.,
                        },
                    )
                    .filter(|raw| is_near_axis_aligned_unit_quad(ctm, *raw))
                    {
                        // A quarter turn puts the image's columns along page y.
                        // Keep the source sampling step across every piece of the clip.
                        let [w, h] = if ctm.b.abs() > ctm.a.abs() {
                            [h, w]
                        } else {
                            [w, h]
                        };
                        let bitonal = is_bitonal_scan_image(document, &stream.dict);
                        for &bounds in clip_bounds.iter() {
                            if let Some(rect) = intersect_positive_rect(raw, bounds) {
                                let tile = ImageTile {
                                    rect,
                                    px: [w, h],
                                    step: [raw.width() / w, raw.height() / h],
                                };
                                push_image_tile(image_tiles, tile);
                                if bitonal {
                                    push_image_tile(bitonal_image_tiles, tile);
                                }
                            }
                        }
                    }
                }
            }
            return;
        }
        _ => {
            inspection.doubt("a drawn XObject has an unknown subtype");
            return;
        }
    }
    if form_id.is_some_and(|id| active_path.contains(&id)) {
        inspection.doubt("Form XObjects contain a reference cycle");
        return;
    }
    if depth >= MAX_OCR_VISIBILITY_FORM_DEPTH {
        inspection.doubt("Form XObjects are nested too deeply to inspect");
        return;
    }
    if !budget.try_visit() {
        inspection.doubt("the page's Form XObjects exceed the inspection budget");
        return;
    }
    let form_resources = match stream.dict.get(b"Resources") {
        Ok(object) => match document.resolved(object).ok() {
            Some(Object::Dictionary(dict)) => dict,
            Some(Object::Null) => resources,
            _ => {
                inspection.doubt("a Form XObject's resources could not be read");
                return;
            }
        },
        Err(_) => resources,
    }
    .clone();
    let mut bytes = match read_form_stream_with_budget(
        incremental,
        inspection.structural,
        form_id,
        stream,
        budget,
    ) {
        FormStreamRead::Bytes(bytes) => bytes,
        FormStreamRead::BudgetExceeded => {
            inspection.doubt("the page's Form XObjects exceed the inspection budget");
            return;
        }
        FormStreamRead::Unreadable => {
            inspection.doubt("a Form XObject's content could not be read");
            return;
        }
    };
    let form_matrix = match stream.dict.get(b"Matrix") {
        Err(_) => Some(PdfMatrix::IDENTITY),
        Ok(raw) => match document.resolved(raw).ok() {
            Some(Object::Null) => Some(PdfMatrix::IDENTITY),
            Some(_) => resolve_finite_numbers::<6>(document, raw).map(PdfMatrix::from_values),
            None => None,
        },
    };
    let form_ctm = draw_ctm
        .zip(form_matrix)
        .map(|(outer, inner)| outer.concat(inner))
        .filter(is_finite_pdf_matrix);
    let form_box = stream
        .dict
        .get(b"BBox")
        .ok()
        .and_then(|raw| resolve_finite_numbers::<4>(document, raw));
    let mut scan = PageTextScan::in_form(mode, form_ctm, clip_bounds, form_box);
    let mut draws = Vec::new();
    let mut malformed_draw = false;
    let Ok(Some(_)) = scan.scan_bytes(
        &mut bytes,
        |_| {},
        |draw_name, draw_mode, local_ctm, local_clip, _| {
            match draw_name {
                Some(draw_name) => {
                    draws.push((draw_name.to_vec(), draw_mode, local_ctm, local_clip))
                }
                None => malformed_draw = true,
            }
            false
        },
    ) else {
        inspection.doubt("a Form XObject's content could not be parsed");
        return;
    };
    if malformed_draw {
        inspection.doubt("a Form XObject has a malformed draw");
    }
    inspection.painted |= scan.painted;
    if scan.unsupported.is_some() && !scan.painted {
        inspection.doubt("text inside a Form XObject cannot be preserved");
    }
    if scan.hidden {
        inspection.doubt("hidden text inside a Form XObject is not removed by OCR replacement");
    }
    if let Some(id) = form_id {
        active_path.push(id);
    }
    let child_count_images = count_images && !stream.dict.has(b"OC");
    for (child, child_mode, child_ctm, child_clip) in draws {
        if budget.is_exhausted() {
            break;
        }
        inspect_xobject_with_budget(
            incremental,
            inspection,
            budget,
            &form_resources,
            &child,
            child_mode,
            child_ctm,
            child_clip,
            child_count_images,
            image_tiles,
            bitonal_image_tiles,
            depth + 1,
            active_path,
        );
    }
    if form_id.is_some() {
        active_path.pop();
    }
}

fn stream_may_contain_actual_text(bytes: &[u8]) -> bool {
    bytes.contains(&b'#')
        || bytes
            .windows(b"ActualText".len())
            .any(|w| w == b"ActualText")
}

fn inspect_page_text_visibility(
    incremental: &mut IncrementalDocument,
    inspection: &mut PageTextInspection,
    page_number: u32,
    page_id: ObjectId,
    with_evb_ocr_text: bool,
) -> Result<OcrPageTextVisibility> {
    let resources = page_resources(&incremental.previous_document, page_id)?;
    let view = resolve_visible_page_rect(&incremental.previous_document, page_id);
    let visible = view.map(|(rect, _)| rect);
    let cover = visible.and_then(|rect| {
        PageCover::from_resources(&incremental.previous_document, rect, &resources)
    });
    let budget = cover
        .as_ref()
        .map_or_else(PageFormBudget::default_page, |_| {
            PageFormBudget::default_page()
        });
    let active_budget = cover.as_ref().map_or(&budget, |c| &c.budget);
    let mut scan = PageTextScan::with_cover(cover.is_some());
    scan.clip = visible.into_iter().collect();
    let mut form_active_path = Vec::new();
    let mut image_tiles: Vec<ImageTile> = Vec::new();
    let mut bitonal_image_tiles: Vec<ImageTile> = Vec::new();
    let mut evb_ocr_layer = false;
    let mut evb_ocr_lines: Option<Vec<OcrLayerLine>> = None;
    let mut evb_ocr_lines_uncertain = false;
    let mut page_font_map: Option<BTreeMap<Vec<u8>, Object>> = None;
    let mut cached_decoders: HashMap<Vec<u8>, OcrLayerFontDecoder> = HashMap::new();
    for content_id in incremental.previous_document.get_page_contents(page_id) {
        let Some(mut bytes) = read_content_stream(incremental, inspection.structural, content_id)?
        else {
            inspection.doubt("a page content stream could not be read");
            continue;
        };
        if is_evb_ocr_layer_stream(&bytes) {
            evb_ocr_layer = true;
            if page_font_map.is_none() {
                page_font_map = Some(page_fonts(&incremental.previous_document, page_id)?);
            }
            let need_actual_text_check = !scan.hidden && stream_may_contain_actual_text(&bytes);
            let need_ocr_lines = with_evb_ocr_text && !evb_ocr_lines_uncertain;
            if !need_actual_text_check && !need_ocr_lines {
                continue;
            }
            if let Ok(Ok(content)) = parse_content(&bytes) {
                let mut decoders = OcrPageFontDecoders {
                    source: Some((incremental, inspection.structural)),
                    page_fonts: page_font_map.clone().unwrap_or_default(),
                    decoders: std::mem::take(&mut cached_decoders),
                };
                if need_actual_text_check {
                    scan.hidden |= has_legacy_actual_text(&content.operations, &mut decoders);
                }
                if need_ocr_lines {
                    match evb_ocr_layer_lines_from_operations(&content.operations, &mut decoders) {
                        EvbOcrLayerRead::Lines(lines) => {
                            evb_ocr_lines.get_or_insert_with(Vec::new).extend(lines);
                        }
                        EvbOcrLayerRead::Empty => {}
                        EvbOcrLayerRead::Uncertain => {
                            evb_ocr_lines = None;
                            evb_ocr_lines_uncertain = true;
                        }
                    }
                }
                cached_decoders = decoders.decoders;
            }
            continue;
        }
        let mut draws = Vec::new();
        let Ok(Some(_)) = scan.scan_bytes(
            &mut bytes,
            |_| {},
            |name, mode, ctm, clip, can_cover| {
                let covers = match (can_cover, name, ctm, cover.as_ref()) {
                    (true, Some(name), Some(ctm), Some(cover)) => {
                        cover.covers(incremental, inspection.structural, name, ctm)
                    }
                    _ => false,
                };
                draws.push((name.map(<[u8]>::to_vec), mode, ctm, clip));
                covers
            },
        ) else {
            inspection.doubt("a page content stream could not be parsed");
            continue;
        };
        if active_budget.is_exhausted() {
            inspection.doubt("the page's Form XObjects exceed the inspection budget");
            continue;
        }
        for (name, mode, draw_ctm, draw_clip) in draws {
            if active_budget.is_exhausted() {
                break;
            }
            match name {
                Some(name) => inspect_xobject_with_budget(
                    incremental,
                    inspection,
                    active_budget,
                    &resources,
                    &name,
                    mode,
                    draw_ctm,
                    draw_clip,
                    true,
                    &mut image_tiles,
                    &mut bitonal_image_tiles,
                    0,
                    &mut form_active_path,
                ),
                None => inspection.doubt("a drawn XObject could not be resolved"),
            }
        }
    }

    let painted_text = scan.painted || inspection.painted;
    let visible_area = visible.map_or(0.0, |rect| rect.width().max(0.0) * rect.height().max(0.0));
    let coverage_fraction = |tiles: &[PdfRect]| {
        if visible_area > 0.0 && !tiles.is_empty() {
            let raw = (union_rect_area(tiles) / visible_area).clamp(0.0, 1.0);
            (raw * 10_000.0).round() / 10_000.0
        } else {
            0.0
        }
    };
    let images = scan_rects(image_tiles);
    let image_coverage = coverage_fraction(&images);
    let bitonal_image_coverage = coverage_fraction(&scan_rects(bitonal_image_tiles));
    let scans = visible
        .filter(|_| painted_text && !scan.hidden && image_coverage >= 0.25)
        .and_then(|v| {
            let images: Vec<_> = images
                .iter()
                .filter(|r| r.width() * r.height() >= visible_area * 0.25)
                .map(|r| {
                    [
                        (r.x1 - v.x1) / v.width(),
                        (v.y2 - r.y2) / v.height(),
                        (r.x2 - v.x1) / v.width(),
                        (v.y2 - r.y1) / v.height(),
                    ]
                })
                .collect();
            (!images.is_empty()).then_some(ScanRegions {
                view: [v.x1, v.y1, v.x2, v.y2],
                images,
            })
        });
    let rotation = resolve_page_rotation(&incremental.previous_document, page_id)
        .ok()
        .unwrap_or(0) as u16;

    Ok(OcrPageTextVisibility {
        page_number,
        uncropped: view.is_some_and(|(_, uncropped)| uncropped),
        evb_ocr_layer,
        painted_text,
        hidden_text: scan.hidden,
        uncertain: inspection.uncertain.map(str::to_string),
        unsupported: scan.unsupported.map(str::to_string),
        evb_ocr_lines,
        image_coverage,
        scans,
        bitonal_image_coverage,
        rotation,
    })
}

/// Produces a tiny incremental PDF append by running the writer's own
/// `strip_previous_ocr_text` on `page_numbers` (removing marked EVB OCR
/// streams and replaceable foreign hidden text), leaving only text that will
/// survive the OCR write so repeat runs probe painted word boxes directly.
pub(crate) fn evb_ocr_strip_increment_json_from_source<S: ByteSource>(
    source: S,
    len: u64,
    page_numbers: &[u32],
    strip_mode: crate::ocr_layer_contents::StripHiddenText,
) -> Result<Vec<u8>> {
    let sparse = {
        let cached = crate::pdf_source::RangeCacheSource::new(&source);
        match crate::pdf_source::open_append_base_index(&cached, len) {
            Ok((reader, index)) => {
                let mut target = crate::pdf_source::TargetedLoader::new(&reader, &index);
                if target.document.is_encrypted() {
                    None
                } else {
                    target.load_trailer_id();
                    if target.load_page_tree_all(true).is_ok() {
                        if let Ok(resolver) = target.validate_full_page_tree() {
                            let requested: HashSet<u32> = page_numbers.iter().copied().collect();
                            let mut resolved_pages: HashMap<u32, (ObjectId, Vec<ObjectId>)> =
                                HashMap::with_capacity(requested.len());
                            let mut current_page = 0u32;
                            let walked = resolver.for_each_page_id_with_ancestors_and_count(
                                &target.document,
                                |page_id, ancestors| {
                                    current_page = current_page
                                        .checked_add(1)
                                        .ok_or("PDF page count exceeds the response range")?;
                                    if requested.contains(&current_page) {
                                        resolved_pages
                                            .insert(current_page, (page_id, ancestors.to_vec()));
                                    }
                                    Ok(())
                                },
                            );
                            if walked.is_ok() {
                                let mut loaded_pages = HashSet::with_capacity(page_numbers.len());
                                let mut page_entries = Vec::with_capacity(page_numbers.len());
                                let mut load_ok = true;
                                for &page_number in page_numbers {
                                    let Some((page_id, ancestors)) =
                                        resolved_pages.get(&page_number)
                                    else {
                                        load_ok = false;
                                        break;
                                    };
                                    let page_id = *page_id;
                                    if loaded_pages.insert(page_id)
                                        && load_page_visibility_objects(
                                            &mut target,
                                            page_id,
                                            ancestors,
                                        )
                                        .is_err()
                                    {
                                        load_ok = false;
                                        break;
                                    }
                                    page_entries.push((page_number, page_id));
                                }
                                load_ok.then(|| (target.into_parts(), page_entries))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
            }
            Err(_) => None,
        }
    };
    let (source, mut incremental, page_entries) = if let Some((parts, page_entries)) = sparse {
        let mut pdf = SourcePdf::from_targeted_parts_pub(parts, source, len);
        let incremental = pdf.take_append_base_unchecked()?;
        (pdf, incremental, page_entries)
    } else {
        let mut source = SourcePdf::open(source, len)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
        assert_plaintext_base(
            &source.document,
            "Encrypted PDFs are not supported by native page ops",
        )?;
        let incremental = source.take_append_base()?;
        let resolver = PageTreeResolver::validated(&incremental.previous_document)?;
        let mut page_entries = Vec::with_capacity(page_numbers.len());
        for &page_number in page_numbers {
            let page_id = resolver.page_id(&incremental.previous_document, page_number)?;
            page_entries.push((page_number, page_id));
        }
        (source, incremental, page_entries)
    };
    let mut seen = HashSet::new();
    for (page_number, page_id) in page_entries {
        if !seen.insert(page_number) {
            continue;
        }
        incremental.opt_clone_object_to_new_document(page_id)?;
        crate::ocr_layer_contents::strip_previous_ocr_text(
            &mut incremental,
            Some(&source as StructuralSource),
            page_id,
            strip_mode,
        )?;
    }
    let increment = if !seen.is_empty() {
        build_incremental_revision(&mut incremental)?
    } else {
        Vec::new()
    };
    let report = OcrTextVisibilityReport {
        format: OCR_TEXT_VISIBILITY_FORMAT.to_string(),
        schema_version: OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
        pages: Vec::new(),
        strip_increment_base64: Some(base64::engine::general_purpose::STANDARD.encode(increment)),
    };
    Ok(serde_json::to_vec(&report)?)
}

const EVB_OCR_PREFIX_PROBE_BYTES: usize = 128;
const EVB_OCR_FLATE_PREFIX_PROBE_BYTES: usize = 512;

fn uncompressed_prefix_cannot_be_evb_ocr_layer(prefix: &[u8]) -> bool {
    let trimmed = prefix.trim_ascii_start();
    if trimmed.is_empty() {
        return false;
    }
    if !trimmed.starts_with(b"%") {
        return true;
    }
    let Some(line_end) = trimmed
        .iter()
        .position(|byte| matches!(byte, b'\n' | b'\r'))
    else {
        return false;
    };
    trimmed[1..line_end].trim_ascii() != b"EVB_VIEWER_OCR_LAYER_BEGIN"
}

fn flate_prefix_cannot_be_evb_ocr_layer(compressed_prefix: &[u8]) -> bool {
    use std::io::Read;
    let mut decoder = flate2::read::ZlibDecoder::new(compressed_prefix);
    let mut buf = [0u8; EVB_OCR_PREFIX_PROBE_BYTES];
    let mut total = 0;
    while total < buf.len() {
        match decoder.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) => break,
        }
    }
    uncompressed_prefix_cannot_be_evb_ocr_layer(&buf[..total])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvbProbeFilterKind {
    Uncompressed,
    PlainFlate,
    Other,
}

fn has_non_empty_decode_parms(document: &Document, dict: &Dictionary) -> bool {
    let Ok(raw) = dict.get(b"DecodeParms") else {
        return false;
    };
    let Ok(resolved) = document.dereference(raw) else {
        return true;
    };
    match resolved.1 {
        Object::Null => false,
        Object::Dictionary(d) => !d.is_empty(),
        Object::Array(items) => items.iter().any(|item| match document.dereference(item) {
            Ok((_, Object::Null)) => false,
            Ok((_, Object::Dictionary(d))) => !d.is_empty(),
            _ => true,
        }),
        _ => true,
    }
}

fn classify_evb_probe_filter(document: &Document, dict: &Dictionary) -> EvbProbeFilterKind {
    let Ok(raw_filter) = dict.get(b"Filter") else {
        return EvbProbeFilterKind::Uncompressed;
    };
    let Ok((_, resolved)) = document.dereference(raw_filter) else {
        return EvbProbeFilterKind::Other;
    };
    let single_name = match resolved {
        Object::Null => return EvbProbeFilterKind::Uncompressed,
        Object::Name(name) => Some(name.as_slice()),
        Object::Array(items) if items.is_empty() => return EvbProbeFilterKind::Uncompressed,
        Object::Array(items) if items.len() == 1 => match document.dereference(&items[0]) {
            Ok((_, Object::Name(name))) => Some(name.as_slice()),
            _ => None,
        },
        _ => None,
    };
    if matches!(single_name, Some(b"FlateDecode" | b"Fl"))
        && !has_non_empty_decode_parms(document, dict)
    {
        EvbProbeFilterKind::PlainFlate
    } else {
        EvbProbeFilterKind::Other
    }
}

fn ensure_stream_decode_metadata<S: ByteSource>(
    target: &mut crate::pdf_source::TargetedLoader<'_, '_, S>,
    stream_id: ObjectId,
) -> Result<()> {
    let Some(Object::Stream(stream)) = target.document.objects.get(&stream_id) else {
        return Ok(());
    };
    let filter = stream.dict.get(b"Filter").ok().cloned();
    let decode_parms = stream.dict.get(b"DecodeParms").ok().cloned();
    for raw in [filter, decode_parms].into_iter().flatten() {
        let resolved = target.ensure_resolved_object(raw)?;
        if let Object::Array(items) = resolved {
            for item in items {
                let _ = target.ensure_resolved_object(item)?;
            }
        }
    }
    Ok(())
}

fn load_page_content_stream_ids<S: ByteSource>(
    target: &mut crate::pdf_source::TargetedLoader<'_, '_, S>,
    page_id: ObjectId,
) -> Result<Vec<ObjectId>> {
    target.ensure_object(page_id)?;
    let Some(Object::Dictionary(page_dict)) = target.document.objects.get(&page_id) else {
        return Ok(Vec::new());
    };
    let Ok(raw_contents) = page_dict.get(b"Contents").cloned() else {
        return Ok(Vec::new());
    };
    let mut stream_ids = Vec::new();
    match raw_contents {
        Object::Reference(id) => {
            let resolved_id = target.resolve_object_id(id)?;
            match target.document.objects.get(&resolved_id).cloned() {
                Some(Object::Stream(_)) => {
                    ensure_stream_decode_metadata(target, resolved_id)?;
                    stream_ids.push(resolved_id);
                }
                Some(Object::Array(items)) => {
                    for item in items {
                        if let Ok(item_id) = item.as_reference() {
                            let final_id = target.resolve_object_id(item_id)?;
                            if matches!(
                                target.document.objects.get(&final_id),
                                Some(Object::Stream(_))
                            ) {
                                ensure_stream_decode_metadata(target, final_id)?;
                                stream_ids.push(final_id);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Object::Array(items) => {
            for item in items {
                if let Ok(item_id) = item.as_reference() {
                    let final_id = target.resolve_object_id(item_id)?;
                    if matches!(
                        target.document.objects.get(&final_id),
                        Some(Object::Stream(_))
                    ) {
                        ensure_stream_decode_metadata(target, final_id)?;
                        stream_ids.push(final_id);
                    }
                }
            }
        }
        _ => {}
    }
    Ok(stream_ids)
}

pub(crate) fn stream_is_evb_ocr_layer_candidate<S: ByteSource>(
    pdf: &SourcePdf<S>,
    document: &Document,
    stream_id: ObjectId,
) -> Result<bool> {
    let Ok(Object::Stream(stream)) = document.get_object(stream_id) else {
        return Ok(false);
    };
    match classify_evb_probe_filter(document, &stream.dict) {
        EvbProbeFilterKind::Uncompressed => {
            if pdf.raw_stream_range(stream_id).is_some() {
                let prefix = pdf.raw_stream_prefix(stream_id, EVB_OCR_PREFIX_PROBE_BYTES)?;
                if uncompressed_prefix_cannot_be_evb_ocr_layer(&prefix) {
                    return Ok(false);
                }
                let raw = pdf.raw_stream(stream_id, MAX_OCR_CONTENT_STREAM_BYTES)?;
                return Ok(is_evb_ocr_layer_stream(&raw));
            }
            return Ok(is_evb_ocr_layer_stream(&stream.content));
        }
        EvbProbeFilterKind::PlainFlate => {
            if pdf.raw_stream_range(stream_id).is_some() {
                let prefix = pdf.raw_stream_prefix(stream_id, EVB_OCR_FLATE_PREFIX_PROBE_BYTES)?;
                if flate_prefix_cannot_be_evb_ocr_layer(&prefix) {
                    return Ok(false);
                }
            } else {
                let prefix_len = stream.content.len().min(EVB_OCR_FLATE_PREFIX_PROBE_BYTES);
                if flate_prefix_cannot_be_evb_ocr_layer(&stream.content[..prefix_len]) {
                    return Ok(false);
                }
            }
        }
        EvbProbeFilterKind::Other => {}
    }
    let bytes = if pdf.raw_stream_range(stream_id).is_some() {
        let mut transient = stream.clone();
        transient.set_content(pdf.raw_stream(stream_id, MAX_OCR_CONTENT_STREAM_BYTES)?);
        crate::load_policy::decompressed_stream_with_limit_in_document(
            document,
            &transient,
            MAX_OCR_CONTENT_STREAM_BYTES,
        )
        .ok()
    } else {
        crate::load_policy::decompressed_stream_with_limit_in_document(
            document,
            stream,
            MAX_OCR_CONTENT_STREAM_BYTES,
        )
        .ok()
    };
    Ok(bytes.is_some_and(|decoded| is_evb_ocr_layer_stream(&decoded)))
}

pub(super) enum SparsePageResolution {
    Resolved {
        page_count: u32,
        pages: Vec<(u32, ObjectId, Vec<ObjectId>)>,
    },
    OutOfRange(u32, u32),
    FallbackFull,
}

pub(super) fn resolve_sparse_requested_pages<S: ByteSource + ?Sized>(
    target: &mut crate::pdf_source::TargetedLoader<'_, '_, S>,
    page_numbers: &[u32],
) -> SparsePageResolution {
    let Ok((root_pages_id, page_count)) = target.viewer_root() else {
        return SparsePageResolution::FallbackFull;
    };
    if page_count == 0 {
        return SparsePageResolution::FallbackFull;
    }
    if let Some(Object::Dictionary(root_pages)) = target.document.objects.get(&root_pages_id) {
        if let Ok(kids) = root_pages.get(b"Kids").cloned() {
            if let Ok(Object::Array(items)) = target.ensure_resolved_object(kids) {
                if items.len() > page_count as usize {
                    return SparsePageResolution::FallbackFull;
                }
            }
        }
    }
    let page_tree_cache =
        evb_pdf_reader::pdf_source::viewer::session::SharedPageTreeCache::default();
    let Ok((first_page_id, _)) = target.load_verified_viewer_page_branch(1, &page_tree_cache)
    else {
        return SparsePageResolution::FallbackFull;
    };
    if page_count > 1 {
        let Ok((last_page_id, _)) =
            target.load_verified_viewer_page_branch(page_count, &page_tree_cache)
        else {
            return SparsePageResolution::FallbackFull;
        };
        if last_page_id == first_page_id {
            return SparsePageResolution::FallbackFull;
        }
    }
    let mut resolved = Vec::with_capacity(page_numbers.len());
    let mut page_id_to_number: HashMap<ObjectId, u32> = HashMap::with_capacity(page_numbers.len());
    for &page_number in page_numbers {
        if page_number == 0 || page_number > page_count {
            return SparsePageResolution::OutOfRange(page_number, page_count);
        }
        match target.load_verified_viewer_page_branch(page_number, &page_tree_cache) {
            Ok((page_id, ancestors)) => {
                if let Some(&prev_number) = page_id_to_number.get(&page_id) {
                    if prev_number != page_number {
                        return SparsePageResolution::FallbackFull;
                    }
                } else {
                    page_id_to_number.insert(page_id, page_number);
                }
                resolved.push((page_number, page_id, ancestors));
            }
            Err(_) => return SparsePageResolution::FallbackFull,
        }
    }
    SparsePageResolution::Resolved {
        page_count,
        pages: resolved,
    }
}

pub(super) fn load_page_visibility_objects<S: ByteSource + ?Sized>(
    target: &mut crate::pdf_source::TargetedLoader<'_, '_, S>,
    page_id: ObjectId,
    ancestors: &[ObjectId],
) -> Result<()> {
    const VISIBILITY_INHERITED_KEYS: &[&[u8]] = &[
        b"MediaBox",
        b"CropBox",
        b"Rotate",
        b"UserUnit",
        b"Resources",
    ];
    let resolved_page_id = target.resolve_object_id(page_id)?;
    let mut seeds = Vec::new();
    if let Some(Object::Dictionary(page)) = target.document.objects.get(&resolved_page_id) {
        if let Ok(contents) = page.get(b"Contents") {
            crate::pdf_source::collect_object_references(contents, &mut seeds);
        }
    }
    let mut visited_nodes = HashSet::new();
    for &branch_id in ancestors.iter().chain(std::iter::once(&page_id)) {
        if !visited_nodes.insert(branch_id) {
            continue;
        }
        let resolved_id = target.resolve_object_id(branch_id)?;
        visited_nodes.insert(resolved_id);
        if let Some(Object::Dictionary(dict)) = target.document.objects.get(&resolved_id) {
            for &key in VISIBILITY_INHERITED_KEYS {
                if let Ok(value) = dict.get(key) {
                    crate::pdf_source::collect_object_references(value, &mut seeds);
                }
            }
        }
    }
    // Also follow `/Parent` links in case a page inherits resources or boxes
    // through a `/Parent` chain that differs from `ancestors`.
    let mut current = target
        .document
        .objects
        .get(&resolved_page_id)
        .and_then(|obj| obj.as_dict().ok())
        .and_then(|dict| dict.get(b"Parent").ok())
        .and_then(|v| v.as_reference().ok());
    let mut parent_seen = HashSet::new();
    parent_seen.insert(resolved_page_id);
    while let Some(parent_id) = current {
        if !parent_seen.insert(parent_id) {
            break;
        }
        let resolved_parent_id = target.resolve_object_id(parent_id)?;
        if resolved_parent_id != parent_id && !parent_seen.insert(resolved_parent_id) {
            break;
        }
        let mut next_parent = None;
        if let Some(Object::Dictionary(dict)) = target.document.objects.get(&resolved_parent_id) {
            if visited_nodes.insert(resolved_parent_id) {
                for &key in VISIBILITY_INHERITED_KEYS {
                    if let Ok(value) = dict.get(key) {
                        crate::pdf_source::collect_object_references(value, &mut seeds);
                    }
                }
            }
            next_parent = dict.get(b"Parent").ok().and_then(|v| v.as_reference().ok());
        }
        current = next_parent;
    }
    target.load_subgraph_stopping_at_pages(seeds)
}

/// Resolves only the `/Annots` array container on `page_id` (not the individual
/// annotation dictionaries referenced inside it), matching `prepare_overlay_page`.
pub(super) fn load_page_annots_array_only<S: ByteSource + ?Sized>(
    target: &mut crate::pdf_source::TargetedLoader<'_, '_, S>,
    page_id: ObjectId,
) -> Result<()> {
    let resolved_page_id = target.resolve_object_id(page_id)?;
    if let Some(Object::Dictionary(page)) = target.document.objects.get(&resolved_page_id) {
        if let Ok(annots) = page.get(b"Annots").cloned() {
            let _ = target.ensure_resolved_object(annots)?;
        }
    }
    Ok(())
}

/// Fast path for search's EVB OCR layer lookup: loads only the requested page
/// branches and their `/Contents` stream headers to identify pages that carry
/// an EVB OCR stream, avoiding full-document object parsing and full page-tree
/// walks on ordinary non-EVB PDFs. Pages that do carry an EVB OCR stream run
/// through full `inspect_page_text_visibility` so visibility proof and line
/// decoding stay identical.
pub(crate) fn evb_ocr_text_only_json_from_source<S: ByteSource>(
    source: S,
    len: u64,
    page_numbers: &[u32],
) -> Result<Vec<u8>> {
    let sparse: Option<Result<_>> = match crate::pdf_source::open_append_base_index(&source, len) {
        Ok((reader, index)) => {
            let mut target = crate::pdf_source::TargetedLoader::new(&reader, &index);
            if target.document.is_encrypted() {
                None
            } else {
                match resolve_sparse_requested_pages(&mut target, page_numbers) {
                    SparsePageResolution::Resolved {
                        pages: resolved_pages,
                        ..
                    } => {
                        let mut page_streams = Vec::with_capacity(resolved_pages.len());
                        for (page_number, page_id, _) in resolved_pages {
                            let stream_ids = load_page_content_stream_ids(&mut target, page_id)?;
                            page_streams.push((page_number, stream_ids));
                        }
                        Some(Ok((target.into_parts(), page_streams)))
                    }
                    SparsePageResolution::OutOfRange(page_number, page_count) => {
                        Some(Err(format!(
                            "Page {page_number} is outside the document page range 1-{page_count}"
                        )
                        .into()))
                    }
                    SparsePageResolution::FallbackFull => None,
                }
            }
        }
        Err(_) => None,
    };
    let Some(sparse_result) = sparse else {
        let mut session = OcrTextVisibilitySession::open(source, len)?;
        let report = session.inspect_pages(page_numbers, true)?;
        let evb_pages: Vec<OcrPageTextVisibility> = report
            .pages
            .into_iter()
            .filter(|page| page.evb_ocr_layer)
            .collect();
        return Ok(serde_json::to_vec(&OcrTextVisibilityReport {
            format: report.format,
            schema_version: report.schema_version,
            pages: evb_pages,
            strip_increment_base64: None,
        })?);
    };
    let (parts, page_streams) = sparse_result?;
    let pdf = SourcePdf::from_targeted_parts_pub(parts, &source, len);
    let mut candidate_pages = Vec::new();
    for (page_number, stream_ids) in page_streams {
        for stream_id in stream_ids {
            if stream_is_evb_ocr_layer_candidate(&pdf, &pdf.document, stream_id)? {
                candidate_pages.push(page_number);
                break;
            }
        }
    }
    drop(pdf);
    if candidate_pages.is_empty() {
        let report = OcrTextVisibilityReport {
            format: OCR_TEXT_VISIBILITY_FORMAT.to_string(),
            schema_version: OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
            pages: Vec::new(),
            strip_increment_base64: None,
        };
        return Ok(serde_json::to_vec(&report)?);
    }
    ocr_text_visibility_from_source(source, len, &candidate_pages, true)
}

pub(crate) fn dispatch_ocr_text_visibility<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    tail: &[u8],
) -> Result<Vec<u8>> {
    if pages.contains(&0) {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Page numbers are one-based",
        ));
    }
    if tail == b"strip-evb-ocr-increment" {
        return evb_ocr_strip_increment_json_from_source(
            source,
            len,
            pages,
            crate::ocr_layer_contents::StripHiddenText::All,
        );
    }
    if tail == b"evb-ocr-text-only" {
        return evb_ocr_text_only_json_from_source(source, len, pages);
    }
    let with_evb_ocr_text = match tail {
        b"" => false,
        b"with-evb-ocr-text" => true,
        _ => {
            return Err(
                "OCR text visibility takes no option but with-evb-ocr-text, evb-ocr-text-only or strip-evb-ocr-increment"
                    .into(),
            );
        }
    };
    ocr_text_visibility_from_source(source, len, pages, with_evb_ocr_text)
}

/// Reusable single-open index for reading bounded OCR text visibility windows
/// without re-parsing the PDF object graph on every window.
pub(crate) struct OcrTextVisibilitySession<S> {
    source: SourcePdf<S>,
    incremental: IncrementalDocument,
    resolver: PageTreeResolver,
}

impl<S: ByteSource> OcrTextVisibilitySession<S> {
    pub(crate) fn open(source: S, len: u64) -> Result<Self> {
        let mut source = SourcePdf::open(source, len)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
        assert_plaintext_base(
            &source.document,
            "Encrypted PDFs are not supported by native page ops",
        )?;
        let incremental = source.take_append_base()?;
        let resolver = PageTreeResolver::validated(&incremental.previous_document)?;
        Ok(Self {
            source,
            incremental,
            resolver,
        })
    }

    #[cfg(test)]
    pub(crate) fn source_len(&self) -> u64 {
        self.source.len()
    }

    pub(crate) fn inspect_pages(
        &mut self,
        page_numbers: &[u32],
        with_evb_ocr_text: bool,
    ) -> Result<OcrTextVisibilityReport> {
        inspect_ocr_text_visibility_with_resolver(
            &mut self.incremental,
            Some(&self.source as StructuralSource),
            &self.resolver,
            page_numbers,
            with_evb_ocr_text,
        )
    }

    pub(crate) fn inspect_pages_json(
        &mut self,
        page_numbers: &[u32],
        with_evb_ocr_text: bool,
    ) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(
            &self.inspect_pages(page_numbers, with_evb_ocr_text)?,
        )?)
    }
}

/// The `ocrTextVisibility` operation over a document read by range,
/// serialized as `ocr-text-visibility` prints it.
///
/// Loads only the requested page branches and their `/Contents`, `/Resources`,
/// and inherited geometry subgraphs via `TargetedLoader` instead of parsing the
/// entire document object graph. Falls back to `OcrTextVisibilitySession::open`
/// on unusual or damaged page trees so error semantics stay identical.
pub(crate) fn ocr_text_visibility_from_source<S: ByteSource>(
    source: S,
    len: u64,
    page_numbers: &[u32],
    with_evb_ocr_text: bool,
) -> Result<Vec<u8>> {
    let opened = crate::pdf_source::open_append_base_index(&source, len).ok();
    ocr_text_visibility_from_index(
        &source,
        len,
        opened.as_ref(),
        page_numbers,
        with_evb_ocr_text,
    )
}

/// [`ocr_text_visibility_from_source`] for a caller that asks more than once and
/// keeps the opened index of `source`. No index means the file has no usable one.
pub(crate) fn ocr_text_visibility_from_index<'a, S: ByteSource>(
    source: &'a S,
    len: u64,
    opened: Option<&(
        crate::pdf_source::Reader<'a, S>,
        crate::pdf_source::XrefIndex,
    )>,
    page_numbers: &[u32],
    with_evb_ocr_text: bool,
) -> Result<Vec<u8>> {
    let sparse: Option<Result<_>> = match opened {
        Some((reader, index)) => {
            let mut target = crate::pdf_source::TargetedLoader::new(reader, index);
            if target.document.is_encrypted() {
                None
            } else {
                target.load_trailer_id();
                match resolve_sparse_requested_pages(&mut target, page_numbers) {
                    SparsePageResolution::Resolved {
                        pages: resolved_pages,
                        ..
                    } => {
                        let mut loaded_pages = HashSet::with_capacity(resolved_pages.len());
                        let mut page_entries = Vec::with_capacity(resolved_pages.len());
                        let mut load_ok = true;
                        for (page_number, page_id, ancestors) in resolved_pages {
                            if loaded_pages.insert(page_id)
                                && load_page_visibility_objects(&mut target, page_id, &ancestors)
                                    .is_err()
                            {
                                load_ok = false;
                                break;
                            }
                            page_entries.push((page_number, page_id));
                        }
                        if load_ok {
                            Some(Ok((target.into_parts(), page_entries)))
                        } else {
                            None
                        }
                    }
                    SparsePageResolution::OutOfRange(page_number, page_count) => {
                        Some(Err(format!(
                            "Page {page_number} is outside the document page range 1-{page_count}"
                        )
                        .into()))
                    }
                    SparsePageResolution::FallbackFull => None,
                }
            }
        }
        None => None,
    };
    let Some(sparse_result) = sparse else {
        let mut session = OcrTextVisibilitySession::open(source, len)?;
        return session.inspect_pages_json(page_numbers, with_evb_ocr_text);
    };
    let (parts, page_entries) = sparse_result?;
    let mut pdf = SourcePdf::from_targeted_parts_pub(parts, source, len);
    let mut incremental = pdf.take_append_base_unchecked()?;
    let report = inspect_ocr_text_visibility_pages(
        &mut incremental,
        Some(&pdf as StructuralSource),
        &page_entries,
        with_evb_ocr_text,
    )?;
    Ok(serde_json::to_vec(&report)?)
}

fn inspect_ocr_text_visibility_pages(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_entries: &[(u32, ObjectId)],
    with_evb_ocr_text: bool,
) -> Result<OcrTextVisibilityReport> {
    let mut pages = Vec::with_capacity(page_entries.len());
    let mut text_bytes = 0;
    for &(page_number, page_id) in page_entries {
        let mut inspection = PageTextInspection::new(structural);
        let page = inspect_page_text_visibility(
            incremental,
            &mut inspection,
            page_number,
            page_id,
            with_evb_ocr_text,
        )?;
        text_bytes += page.evb_ocr_lines.as_ref().map_or(0, |lines| {
            lines.iter().map(|line| line.text.len() + 64).sum()
        });
        if text_bytes > MAX_AGGREGATE_TEXT_BYTES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Visibility report text exceeds its byte ceiling",
            ));
        }
        pages.push(page);
    }
    Ok(OcrTextVisibilityReport {
        format: OCR_TEXT_VISIBILITY_FORMAT.to_string(),
        schema_version: OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
        pages,
        strip_increment_base64: None,
    })
}

pub(crate) fn inspect_ocr_text_visibility_with_resolver(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    resolver: &PageTreeResolver,
    page_numbers: &[u32],
    with_evb_ocr_text: bool,
) -> Result<OcrTextVisibilityReport> {
    let mut page_entries = Vec::with_capacity(page_numbers.len());
    for &page_number in page_numbers {
        let page_id = resolver.page_id(&incremental.previous_document, page_number)?;
        page_entries.push((page_number, page_id));
    }
    inspect_ocr_text_visibility_pages(incremental, structural, &page_entries, with_evb_ocr_text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn image_stream(width: i64, height: i64, image_mask: bool) -> Stream {
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width,
            "Height" => height,
            "BitsPerComponent" => if image_mask { 1 } else { 8 },
        };
        if image_mask {
            dict.set("ImageMask", true);
        } else {
            dict.set("ColorSpace", "DeviceGray");
        }
        Stream::new(dict, vec![0u8; 4])
    }

    fn inspect_single_page(
        page_size: (f64, f64),
        rotation: i64,
        content_streams: Vec<Vec<u8>>,
        xobjects: Vec<(&[u8], Stream)>,
    ) -> OcrPageTextVisibility {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let mut xobj_dict = Dictionary::new();
        for (name, stream) in xobjects {
            let id = doc.add_object(stream);
            xobj_dict.set(name.to_vec(), Object::Reference(id));
        }
        let resources = dictionary! {
            "Font" => dictionary! { "F1" => font_id },
            "XObject" => xobj_dict,
        };
        let content_refs: Vec<Object> = content_streams
            .into_iter()
            .map(|bytes| Object::Reference(doc.add_object(Stream::new(Dictionary::new(), bytes))))
            .collect();
        let mut page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), page_size.0.into(), page_size.1.into()],
            "Resources" => resources,
            "Contents" => Object::Array(content_refs),
        };
        if rotation != 0 {
            page_dict.set("Rotate", rotation);
        }
        let page_id = doc.add_object(page_dict);
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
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
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let json =
            ocr_text_visibility_from_source(bytes.as_slice(), bytes.len() as u64, &[1], false)
                .unwrap();
        let report: OcrTextVisibilityReport = serde_json::from_slice(&json).unwrap();
        assert_eq!(report.schema_version, OCR_TEXT_VISIBILITY_SCHEMA_VERSION);
        report.pages.into_iter().next().unwrap()
    }

    fn clipped_scan(streams: &[&str]) -> f64 {
        let mut contents: Vec<_> = streams.iter().map(|s| s.as_bytes().to_vec()).collect();
        contents.push(b"BT /F1 10 Tf 10 80 Td (Visible text) Tj ET".to_vec());
        let page = inspect_single_page(
            (100., 100.),
            0,
            contents,
            vec![(b"Im", image_stream(128, 128, true))],
        );
        assert!(page.painted_text && !page.hidden_text);
        assert_eq!(page.image_coverage, page.bitonal_image_coverage);
        page.image_coverage
    }

    #[test]
    fn image_coverage_commits_the_complete_clip_only_at_end_of_path() {
        for rule in ["W", "W*"] {
            let start = format!("q 0 0 m 10 0 l 10 10 l 0 10 l h {rule}");
            assert_eq!(clipped_scan(&[&start, "100 0 0 100 0 0 cm /Im Do n Q"]), 1.);
            assert_eq!(
                clipped_scan(&[
                    &start,
                    "10 0 90 100 re 0 10 10 90 re n 100 0 0 100 0 0 cm /Im Do Q"
                ]),
                1.
            );
            for paint in ["n", "S", "s", "f", "F", "f*", "B", "B*", "b", "b*"] {
                assert_eq!(
                    clipped_scan(&[&start, &format!("{paint} 100 0 0 100 0 0 cm /Im Do Q")]),
                    0.01
                );
            }
        }
    }

    #[test]
    fn image_coverage_counts_only_the_filled_parts_of_compound_clips() {
        for (path, expected) in [
            ("0 0 10 10 re 90 90 10 10 re W", 0.02),
            ("0 0 100 100 re 2 2 96 96 re W*", 0.0784),
            ("0 0 100 100 re 2 98 96 -96 re W", 0.0784),
            ("0 0 100 100 re 2 2 96 96 re W", 1.),
            ("0 0 100 100 re 40 40 20 20 re W*", 0.96),
            ("0 0 m 100 0 l 100 100 l 0 100 l h W", 1.),
            ("0 1 -1 0 100 0 cm 0 0 m 10 0 l 10 10 l 0 10 l h W", 0.01),
            ("0 0 10 10 re 90 90 10 10 re W n 0 0 100 50 re W", 0.01),
        ] {
            assert_eq!(
                clipped_scan(&[&format!("q {path} n 100 0 0 100 0 0 cm /Im Do Q")]),
                expected,
                "{path}"
            );
        }
    }

    #[test]
    fn image_coverage_intersects_form_clips_in_page_space() {
        let form = Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Matrix" => vec![0.into(), 1.into(), (-1).into(), 0.into(), 100.into(), 0.into()],
            },
            b"0 0 10 10 re 90 90 10 10 re W n 100 0 0 100 0 0 cm /Im Do".to_vec(),
        );
        let page = inspect_single_page(
            (100., 100.),
            0,
            vec![b"q 0 0 100 50 re W n /Fm Do Q".to_vec()],
            vec![(b"Im", image_stream(128, 128, false)), (b"Fm", form)],
        );
        assert_eq!(page.image_coverage, 0.01);
        assert_eq!(page.bitonal_image_coverage, 0.);
    }

    #[test]
    fn image_coverage_does_not_infer_a_scan_from_malformed_clips() {
        for path in [
            "0 0 10 re W",
            "10 m W",
            "10 10 l 40 30 l W",
            "0 0 100 100 re 1 W*",
        ] {
            assert_eq!(
                clipped_scan(&[&format!("q {path} n 100 0 0 100 0 0 cm /Im Do Q")]),
                0.
            );
        }
        assert_eq!(clipped_scan(&["q W n 100 0 0 100 0 0 cm /Im Do Q"]), 1.);
        assert_eq!(
            clipped_scan(&["q 0 0 10 10 re W n Q 100 0 0 100 0 0 cm /Im Do"]),
            1.
        );
    }

    #[test]
    fn image_coverage_does_not_credit_empty_space_inside_diagonal_or_curved_bounds() {
        for path in [
            "0 0 m 100 99 l 100 100 l h",
            "0 0 m 30 30 70 70 100 100 c 100 99 l h",
        ] {
            assert!(clipped_scan(&[&format!("q {path} W n 100 0 0 100 0 0 cm /Im Do Q")]) < 0.01);
        }
        for path in [
            "0 0 m 100 0 l 100 100 l h",
            "0 0 m 100 0 100 100 0 100 c h",
            "0 0 m 100 0 100 100 v 0 100 0 0 y h",
        ] {
            let area = clipped_scan(&[&format!("q {path} W n 100 0 0 100 0 0 cm /Im Do Q")]);
            assert!((0.45..0.9).contains(&area), "{path}: {area}");
        }
    }

    #[test]
    fn measures_image_coverage_for_stencils_clips_fills_and_overlapping_tiles() {
        // Pure text page has 0 coverage.
        let text_only = inspect_single_page(
            (362.85, 566.95),
            0,
            vec![b"BT /F1 10 Tf 45 529 Td (Hello world) Tj ET".to_vec()],
            vec![],
        );
        assert_eq!(text_only.image_coverage, 0.0);
        assert!(text_only.painted_text);

        // 1x1 background fill stretched across the whole page does not count as a scan.
        let stretched_fill = inspect_single_page(
            (600.0, 800.0),
            0,
            vec![b"q 600 0 0 800 0 0 cm /Im0 Do Q BT /F1 10 Tf 40 700 Td (8) Tj ET".to_vec()],
            vec![(b"Im0", image_stream(1, 1, false))],
        );
        assert_eq!(stretched_fill.image_coverage, 0.0);

        // 1-bit CCITT stencil scan + painted page number (Demidovich page 8 geometry).
        let stencil_scan = inspect_single_page(
            (362.85, 566.95),
            0,
            vec![
                b"q 0.1 0 0 0.1 0 0 cm q 10 0 0 10 0 0 cm BT /F1 9 Tf 1 0 0 1 45.3 529.1 Tm (8) Tj ET Q q 453.25 366.75 2703.5 4849 re W n q 2703.5 0 0 4849 453.25 366.75 cm /Im0 Do Q Q Q".to_vec(),
            ],
            vec![(b"Im0", image_stream(1126, 2020, true))],
        );
        assert!(stencil_scan.painted_text);
        assert!(
            (stencil_scan.image_coverage - 0.6372).abs() < 0.002,
            "got {}",
            stencil_scan.image_coverage
        );
        assert_eq!(
            stencil_scan.bitonal_image_coverage,
            stencil_scan.image_coverage
        );
        assert_eq!(stencil_scan.rotation, 0);

        // 8-bit grayscale photo covering 20% of the page counts toward imageCoverage, not bitonalImageCoverage.
        let photo_caption = inspect_single_page(
            (600.0, 800.0),
            0,
            vec![
                b"q 300 0 0 320 150 300 cm /Im0 Do Q BT /F1 12 Tf 150 260 Td (Figure 1) Tj ET"
                    .to_vec(),
            ],
            vec![(b"Im0", image_stream(600, 640, false))],
        );
        assert!((photo_caption.image_coverage - 0.2).abs() < 0.001);
        assert_eq!(photo_caption.bitonal_image_coverage, 0.0);

        // Full-page image clipped by a single-rectangle thumbnail clip reports clipped area only.
        let clipped_thumb = inspect_single_page(
            (600.0, 800.0),
            0,
            vec![b"q 100 100 60 80 re W n 600 0 0 800 0 0 cm /Im0 Do Q".to_vec()],
            vec![(b"Im0", image_stream(1200, 1600, false))],
        );
        assert!(
            (clipped_thumb.image_coverage - 0.01).abs() < 0.001,
            "got {}",
            clipped_thumb.image_coverage
        );
        assert_eq!(clipped_thumb.bitonal_image_coverage, 0.0);

        // Overlapping scan strips use exact 2D union area (no double counting).
        let overlapping = inspect_single_page(
            (100.0, 100.0),
            0,
            vec![b"q 100 0 0 60 0 0 cm /Im0 Do Q q 100 0 0 60 0 40 cm /Im0 Do Q".to_vec()],
            vec![(b"Im0", image_stream(1000, 600, false))],
        );
        assert_eq!(overlapping.image_coverage, 1.0);
        assert_eq!(overlapping.bitonal_image_coverage, 0.0);
    }

    #[test]
    fn strip_evb_ocr_increment_omits_marked_evb_streams_while_preserving_painted_text() {
        let evb_stream = b"% EVB_VIEWER_OCR_LAYER_BEGIN\nq\n1 0 0 1 0 0 cm\nBT\n3 Tr\n/F1 12 Tf\n1 0 0 1 10 380 Tm\n<00380038> Tj\nET\nQ\n% EVB_VIEWER_OCR_LAYER_END\n".to_vec();
        let painted_stream = b"BT /F1 12 Tf 10 380 Td (88) Tj ET".to_vec();

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content_refs: Vec<Object> = vec![painted_stream, evb_stream]
            .into_iter()
            .map(|bytes| Object::Reference(doc.add_object(Stream::new(Dictionary::new(), bytes))))
            .collect();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 400.into()],
            "Rotate" => 90,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => Object::Array(content_refs),
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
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
        let mut original = Vec::new();
        doc.save_to(&mut original).unwrap();

        let before: OcrTextVisibilityReport = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                original.as_slice(),
                original.len() as u64,
                &[1],
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(before.pages[0].evb_ocr_layer && before.pages[0].painted_text);
        assert_eq!(before.pages[0].rotation, 90);

        let strip_report: OcrTextVisibilityReport = serde_json::from_slice(
            &evb_ocr_strip_increment_json_from_source(
                original.as_slice(),
                original.len() as u64,
                &[1],
                crate::ocr_layer_contents::StripHiddenText::All,
            )
            .unwrap(),
        )
        .unwrap();
        let increment = base64::engine::general_purpose::STANDARD
            .decode(strip_report.strip_increment_base64.as_deref().unwrap())
            .unwrap();
        assert!(!increment.is_empty());

        let mut stripped = original;
        stripped.extend_from_slice(&increment);
        let after: OcrTextVisibilityReport = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                stripped.as_slice(),
                stripped.len() as u64,
                &[1],
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(!after.pages[0].evb_ocr_layer);
        assert!(after.pages[0].painted_text);
        assert_eq!(after.pages[0].rotation, 90);
    }

    #[test]
    fn tiled_scan_counts_only_the_visible_bands_after_a_quarter_turn() {
        // Each tile is too small to be a scan alone. Both bands span the seam.
        let page = inspect_single_page(
            (100., 100.),
            90,
            vec![b"0 0 100 30 re 0 60 100 40 re W n
                   q 0 100 -50 0 50 0 cm /Im Do Q
                   q 0 100 -50 0 100 0 cm /Im Do Q"
                .to_vec()],
            vec![(b"Im", image_stream(64, 60, true))],
        );
        assert_eq!(page.image_coverage, 0.7);
        assert_eq!(page.bitonal_image_coverage, 0.7);
    }

    #[test]
    fn measures_a_scan_stored_as_many_tiles_or_strips() {
        let tiled = |columns: usize, rows: usize, px: (i64, i64)| {
            let (w, h) = (100.0 / columns as f64, 100.0 / rows as f64);
            let mut ops = String::new();
            for i in 0..columns * rows {
                let (x, y) = ((i % columns) as f64 * w, (i / columns) as f64 * h);
                ops.push_str(&format!("q {w:.3} 0 0 {h:.3} {x:.3} {y:.3} cm /Im Do Q\n"));
            }
            inspect_single_page(
                (100.0, 100.0),
                0,
                vec![ops.into_bytes()],
                vec![(b"Im", image_stream(px.0, px.1, false))],
            )
            .image_coverage
        };
        for (columns, rows, px) in [
            (24, 24, (128, 128)),
            (40, 52, (64, 64)),
            (1, 800, (2550, 4)),
            (3, 100, (900, 33)),
        ] {
            let covered = tiled(columns, rows, px);
            assert!(covered >= 0.98, "{columns}x{rows} of {px:?}: {covered}");
        }
        // Joined 1x1 fills are still no scan.
        assert_eq!(tiled(10, 10, (1, 1)), 0.0);
        // Neither are bullets that stand apart.
        let mut bullets = String::new();
        for i in 0..20 {
            bullets.push_str(&format!("q 2 0 0 2 5 {} cm /Im Do Q\n", i * 5));
        }
        let bullets = inspect_single_page(
            (100.0, 100.0),
            0,
            vec![bullets.into_bytes()],
            vec![(b"Im", image_stream(16, 16, false))],
        );
        assert_eq!(bullets.image_coverage, 0.0);
    }

    #[test]
    fn excludes_optional_sheared_disjoint_form_clip_and_budget_overflow_inflation() {
        // Rectangle budget overflow keeps a conservative lower bound instead of unioning across unpainted space.
        let mut overflow_ops = String::new();
        for _ in 0..MAX_IMAGE_COVERAGE_RECTS {
            overflow_ops.push_str("q 1 0 0 100 0 0 cm /Im0 Do Q\n");
        }
        overflow_ops.push_str("q 1 0 0 100 99 0 cm /Im0 Do Q\n");
        let overflow = inspect_single_page(
            (100.0, 100.0),
            0,
            vec![overflow_ops.into_bytes()],
            vec![(b"Im0", image_stream(1000, 1000, false))],
        );
        assert!(
            overflow.image_coverage <= 0.02,
            "expected conservative lower bound <= 2%, got {}",
            overflow.image_coverage
        );

        // Optional /OC Image XObject and /OC Form XObject are excluded from scan coverage.
        let mut oc_image = image_stream(1000, 1000, false);
        oc_image
            .dict
            .set("OC", dictionary! { "Type" => "OCG", "Name" => "Layer" });
        let oc_direct = inspect_single_page(
            (100.0, 100.0),
            0,
            vec![b"q 100 0 0 100 0 0 cm /Im0 Do Q".to_vec()],
            vec![(b"Im0", oc_image)],
        );
        assert_eq!(oc_direct.image_coverage, 0.0);

        // Strongly sheared diagonal strip is not credited with its full bounding box,
        // while a 90-degree rotated full-page scan still reports 100% coverage.
        let sheared = inspect_single_page(
            (100.0, 100.0),
            0,
            vec![b"q 100 100 0 10 0 -5 cm /Im0 Do Q".to_vec()],
            vec![(b"Im0", image_stream(1000, 1000, false))],
        );
        assert_eq!(sheared.image_coverage, 0.0);

        let rotated = inspect_single_page(
            (100.0, 100.0),
            0,
            vec![b"q 0 100 -100 0 100 0 cm /Im0 Do Q".to_vec()],
            vec![(b"Im0", image_stream(1000, 1000, false))],
        );
        assert_eq!(rotated.image_coverage, 1.0);

        // Disjoint clips inside a Form XObject leave zero visible area rather than inverting into [10..90].
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let img_id = doc.add_object(image_stream(1000, 1000, false));
        let form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
            },
            b"q 0 0 10 100 re W n 90 0 10 100 re W n 100 0 0 100 0 0 cm /Im0 Do Q".to_vec(),
        ));
        let content_id = doc.add_object(Stream::new(Dictionary::new(), b"/Fm0 Do".to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Fm0" => form_id } },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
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
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let report: OcrTextVisibilityReport = serde_json::from_slice(
            &ocr_text_visibility_from_source(bytes.as_slice(), bytes.len() as u64, &[1], false)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(report.pages[0].image_coverage, 0.0);

        // Strip increment path rejects duplicate leaves in a malformed page tree.
        let mut dup_doc = Document::with_version("1.5");
        let dup_pages_id = dup_doc.new_object_id();
        let dup_page_id = dup_doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => dup_pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        });
        dup_doc.objects.insert(
            dup_pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![dup_page_id.into(), dup_page_id.into()],
                "Count" => 2,
            }),
        );
        let dup_catalog_id = dup_doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => dup_pages_id,
        });
        dup_doc.trailer.set("Root", dup_catalog_id);
        let mut dup_bytes = Vec::new();
        dup_doc.save_to(&mut dup_bytes).unwrap();
        assert!(evb_ocr_strip_increment_json_from_source(
            dup_bytes.as_slice(),
            dup_bytes.len() as u64,
            &[1],
            crate::ocr_layer_contents::StripHiddenText::All,
        )
        .is_err());
    }

    #[test]
    fn coverage_geometry_clips_disjoint_bands_optional_forms_and_sheared_zero_clips() {
        let one_bit_gray = || {
            Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 100,
                    "Height" => 100,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 1,
                },
                vec![0u8; 16],
            )
        };

        let assert_exact_cov = |label: &str, content: &[u8], expected: f64| {
            let page = inspect_single_page(
                (100.0, 100.0),
                0,
                vec![content.to_vec()],
                vec![(b"Im", one_bit_gray())],
            );
            assert_eq!(page.image_coverage, expected, "{label}: image_coverage");
            assert_eq!(
                page.bitonal_image_coverage, expected,
                "{label}: bitonal_image_coverage"
            );
        };

        // 1. Negative-height and negative-width clips.
        assert_exact_cov(
            "negative-height clip",
            b"q 0 30 100 -10 re W n 100 0 0 100 0 0 cm /Im Do Q",
            0.10,
        );
        assert_exact_cov(
            "negative-width clip",
            b"q 30 0 -10 100 re W n 100 0 0 100 0 0 cm /Im Do Q",
            0.10,
        );

        // A triangle plus a 10x10 corner covers 50.5%. Sloping
        // boundaries contribute only their proven interior.
        let mixed = clipped_scan(&[
            "q 0 0 10 10 re 0 0 m 100 0 l 100 100 l h W n 100 0 0 100 0 0 cm /Im Do Q",
        ]);
        assert!((0.45..=0.505).contains(&mixed));

        // 2. One image in page, second image above / right / touching page edges.
        assert_exact_cov(
            "second image above page",
            b"q 100 0 0 20 0 0 cm /Im Do Q q 100 0 0 20 0 120 cm /Im Do Q",
            0.20,
        );
        assert_exact_cov(
            "second image right and touching edges",
            b"q 20 0 0 100 0 0 cm /Im Do Q q 20 0 0 100 120 0 cm /Im Do Q q 20 0 0 100 100 0 cm /Im Do Q q 100 0 0 20 0 100 cm /Im Do Q",
            0.20,
        );

        // 3. Two disjoint y-bands sharing x, and two disjoint x-bands.
        assert_exact_cov(
            "two disjoint y-bands sharing x",
            b"q 100 0 0 20 0 10 cm /Im Do Q q 100 0 0 20 0 60 cm /Im Do Q",
            0.40,
        );
        assert_exact_cov(
            "two disjoint x-bands",
            b"q 20 0 0 100 0 0 cm /Im Do Q q 20 0 0 100 80 0 cm /Im Do Q",
            0.40,
        );

        // Non-qualifying image dimensions: 200x4 (short edge < 8) and 50x50 (long edge < 100).
        for (w, h) in [(200, 4), (50, 50)] {
            let page = inspect_single_page(
                (100.0, 100.0),
                0,
                vec![b"q 100 0 0 100 0 0 cm /Im Do Q".to_vec()],
                vec![(b"Im", image_stream(w, h, false))],
            );
            assert_eq!(page.image_coverage, 0.0, "{w}x{h} must not qualify");
        }

        // Near-axis-aligned ~85.3° rotated image passes quad_area >= 0.85 * bbox_area only with `-`.
        let near_rot = inspect_single_page(
            (100.0, 100.0),
            0,
            vec![b"q 8.2 100 -100 8.2 100 0 cm /Im Do Q".to_vec()],
            vec![(b"Im", one_bit_gray())],
        );
        assert!(
            near_rot.image_coverage > 0.80,
            "near-axis-aligned rotated image must count, got {}",
            near_rot.image_coverage
        );

        // Over the cap of separate pictures, the largest ones count.
        let mut cap_ops = String::new();
        for i in 0..MAX_IMAGE_COVERAGE_RECTS {
            cap_ops.push_str(&format!("q .1 0 0 .1 {} 0 cm /Im Do Q\n", i as f64 * 0.3));
        }
        cap_ops.push_str("q 50 0 0 50 20 20 cm /Im Do Q\n");
        let capped = inspect_single_page(
            (100.0, 100.0),
            0,
            vec![cap_ops.into_bytes()],
            vec![(b"Im", one_bit_gray())],
        );
        assert!((capped.image_coverage - 0.2503).abs() < 0.0002);

        // 4. Plain Form (1.00) vs same Form with /OC (0.00), plus nested /OC outer -> plain inner (0.00).
        let inspect_form_cov = |outer_oc: bool,
                                nested_plain_inner: bool|
         -> OcrPageTextVisibility {
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let ocg_id = doc.add_object(dictionary! { "Type" => "OCG", "Name" => "Layer" });
            let img_id = doc.add_object(one_bit_gray());
            let (form_body, form_xobjs) = if nested_plain_inner {
                let inner_id = doc.add_object(Stream::new(
                    dictionary! {
                        "Type" => "XObject",
                        "Subtype" => "Form",
                        "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                        "Resources" => dictionary! { "XObject" => dictionary! { "Im" => img_id } },
                    },
                    b"q 100 0 0 100 0 0 cm /Im Do Q".to_vec(),
                ));
                (b"/Inner Do".to_vec(), dictionary! { "Inner" => inner_id })
            } else {
                (
                    b"q 100 0 0 100 0 0 cm /Im Do Q".to_vec(),
                    dictionary! { "Im" => img_id },
                )
            };
            let mut form_dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "XObject" => form_xobjs },
            };
            if outer_oc {
                form_dict.set("OC", ocg_id);
            }
            let form_id = doc.add_object(Stream::new(form_dict, form_body));
            let content_id = doc.add_object(Stream::new(Dictionary::new(), b"/Fm Do".to_vec()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Fm" => form_id } },
                "Contents" => content_id,
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            let report: OcrTextVisibilityReport = serde_json::from_slice(
                &ocr_text_visibility_from_source(bytes.as_slice(), bytes.len() as u64, &[1], false)
                    .unwrap(),
            )
            .unwrap();
            report.pages.into_iter().next().unwrap()
        };

        let plain_form = inspect_form_cov(false, false);
        assert_eq!(plain_form.image_coverage, 1.0);
        assert_eq!(plain_form.bitonal_image_coverage, 1.0);

        let oc_form = inspect_form_cov(true, false);
        assert_eq!(oc_form.image_coverage, 0.0);
        assert_eq!(oc_form.bitonal_image_coverage, 0.0);

        let nested_oc_form = inspect_form_cov(true, true);
        assert_eq!(nested_oc_form.image_coverage, 0.0);
        assert_eq!(nested_oc_form.bitonal_image_coverage, 0.0);

        // 5. Sheared Form with touching zero-width and touching zero-height local clips -> 0.00.
        let inspect_sheared = |bbox: [i64; 4],
                               matrix: [i64; 6],
                               body: &[u8]|
         -> OcrPageTextVisibility {
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let img_id = doc.add_object(one_bit_gray());
            let form_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => bbox.into_iter().map(Object::Integer).collect::<Vec<_>>(),
                    "Matrix" => matrix.into_iter().map(Object::Integer).collect::<Vec<_>>(),
                    "Resources" => dictionary! { "XObject" => dictionary! { "Im" => img_id } },
                },
                body.to_vec(),
            ));
            let content_id = doc.add_object(Stream::new(Dictionary::new(), b"/Fm Do".to_vec()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Fm" => form_id } },
                "Contents" => content_id,
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            let report: OcrTextVisibilityReport = serde_json::from_slice(
                &ocr_text_visibility_from_source(bytes.as_slice(), bytes.len() as u64, &[1], false)
                    .unwrap(),
            )
            .unwrap();
            report.pages.into_iter().next().unwrap()
        };

        // The transformed Form box can itself be a thin diagonal even
        // when its image cancels the shear and spans the entire page.
        let sliver = inspect_sheared(
            [0, 0, 1, 100],
            [1, 0, 1, 1, 0, 0],
            b"q 100 0 -100 100 0 0 cm /Im Do Q",
        );
        assert!(sliver.image_coverage <= 0.01);
        assert!(sliver.bitonal_image_coverage <= 0.01);

        let zero_w = inspect_sheared(
            [-100, 0, 100, 100],
            [1, 0, 1, 1, 0, 0],
            b"q 0 10 10 30 re W n 10 10 10 30 re W n 100 0 -100 100 0 0 cm /Im Do Q",
        );
        assert_eq!(zero_w.image_coverage, 0.0);
        assert_eq!(zero_w.bitonal_image_coverage, 0.0);

        let zero_h = inspect_sheared(
            [0, -100, 100, 100],
            [1, 1, 0, 1, 0, 0],
            b"q 10 0 30 10 re W n 10 10 30 10 re W n 100 -100 0 100 0 0 cm /Im Do Q",
        );
        assert_eq!(zero_h.image_coverage, 0.0);
        assert_eq!(zero_h.bitonal_image_coverage, 0.0);

        // transform_rect_bbox returns None when only x overflows to infinity.
        assert!(transform_rect_bbox(
            PdfMatrix::from_values([1e308, 0.0, 0.0, 1.0, 0.0, 0.0]),
            PdfRect {
                x1: 0.0,
                y1: 0.0,
                x2: 10.0,
                y2: 10.0,
            }
        )
        .is_none());

        // PageFormBudget::charge_bytes allows exact remaining bytes and exhausts on +1.
        let budget = PageFormBudget::new(10, 4);
        assert!(budget.charge_bytes(10));
        assert!(!budget.is_exhausted());
        assert_eq!(budget.remaining_bytes(), 0);
        assert!(!budget.charge_bytes(1));
        assert!(budget.is_exhausted());
    }

    #[test]
    fn dispatcher_enforces_session_identity_length_guard_options_and_eviction() {
        let make_text_pdf = |content: &[u8]| -> Vec<u8> {
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let content_id = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => content_id,
            });
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog_id =
                doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            bytes
        };

        let pdf_a = make_text_pdf(b"BT /F1 12 Tf 0 Tr 10 10 Td (x) Tj ET");
        let pdf_b = make_text_pdf(b"BT /F1 12 Tf 3 Tr 10 10 Td (x) Tj ET");
        let pdf_c = make_text_pdf(b"BT /F1 12 Tf 3 Tr 10 10 Td (x) Tj ET\n% longer-stream-comment");
        assert_eq!(pdf_a.len(), pdf_b.len());
        assert!(pdf_c.len() > pdf_b.len());

        let dispatch = |pdf: &[u8], tail: &[u8]| -> OcrTextVisibilityReport {
            let json = dispatch_ocr_text_visibility(pdf, pdf.len() as u64, &[1], tail).unwrap();
            serde_json::from_slice(&json).unwrap()
        };

        // Stateless dispatch handles distinct equal-length documents without aliasing.
        let r_a0 = dispatch(pdf_a.as_slice(), b"");
        assert_eq!(
            (r_a0.pages[0].painted_text, r_a0.pages[0].hidden_text),
            (true, false)
        );
        let r_b0 = dispatch(pdf_b.as_slice(), b"");
        assert_eq!(
            (r_b0.pages[0].painted_text, r_b0.pages[0].hidden_text),
            (false, true)
        );

        // One opened OcrTextVisibilitySession reuses its index across calls.
        crate::pdf_source::reset_source_pdf_open_count();
        let mut session =
            OcrTextVisibilitySession::open(pdf_a.as_slice(), pdf_a.len() as u64).unwrap();
        let r_a1: OcrTextVisibilityReport =
            serde_json::from_slice(&session.inspect_pages_json(&[1], false).unwrap()).unwrap();
        assert_eq!(
            (r_a1.pages[0].painted_text, r_a1.pages[0].hidden_text),
            (true, false)
        );
        let r_a2: OcrTextVisibilityReport =
            serde_json::from_slice(&session.inspect_pages_json(&[1], false).unwrap()).unwrap();
        assert_eq!(
            (r_a2.pages[0].painted_text, r_a2.pages[0].hidden_text),
            (true, false)
        );
        assert_eq!(crate::pdf_source::source_pdf_open_count(), 1);
        assert_eq!(session.source_len(), pdf_a.len() as u64);

        let r_c = dispatch(pdf_c.as_slice(), b"");
        assert_eq!(
            (r_c.pages[0].painted_text, r_c.pages[0].hidden_text),
            (false, true)
        );

        // Option tails: with-evb-ocr-text, strip-evb-ocr-increment, and invalid option.
        let r_lines = dispatch(pdf_b.as_slice(), b"with-evb-ocr-text");
        assert!(r_lines.pages[0].hidden_text);
        let r_strip = dispatch(pdf_b.as_slice(), b"strip-evb-ocr-increment");
        assert!(r_strip.strip_increment_base64.is_some());
        assert!(dispatch_ocr_text_visibility(
            pdf_a.as_slice(),
            pdf_a.len() as u64,
            &[1],
            b"unknown-option",
        )
        .is_err());
    }

    #[test]
    fn form_text_omission_and_visibility_handle_images_null_resources_depth_and_bad_tr() {
        let build_chain_doc =
            |depth: usize, leaf_body: &[u8], null_leaf_resources: bool| -> (Document, ObjectId) {
                let mut doc = Document::with_version("1.5");
                let img_id = doc.add_object(image_stream(100, 100, false));
                let mut leaf_dict = dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                };
                if null_leaf_resources {
                    leaf_dict.set("Resources", Object::Null);
                } else {
                    leaf_dict.set(
                        "Resources",
                        dictionary! { "XObject" => dictionary! { "Im" => img_id } },
                    );
                }
                let mut child_id = doc.add_object(Stream::new(leaf_dict, leaf_body.to_vec()));
                for level in (0..depth - 1).rev() {
                    let child_name = format!("F{}", level + 1);
                    let body = format!("/{child_name} Do").into_bytes();
                    child_id = doc.add_object(Stream::new(
                        dictionary! {
                            "Type" => "XObject",
                            "Subtype" => "Form",
                            "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                            "Resources" => dictionary! {
                                "XObject" => dictionary! { child_name.as_str() => child_id },
                            },
                        },
                        body,
                    ));
                }
                let content_id = doc.add_object(Stream::new(Dictionary::new(), b"/F0 Do".to_vec()));
                let pages_id = doc.new_object_id();
                let page_id = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "F0" => child_id, "Im" => img_id },
                    },
                    "Contents" => content_id,
                });
                doc.set_object(
                    pages_id,
                    dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
                );
                let catalog_id =
                    doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
                doc.trailer.set("Root", catalog_id);
                (doc, page_id)
            };

        // Explicit resources and /Resources null Forms drawing an Image pass form_text_omission.
        let (doc_explicit, page_explicit) = build_chain_doc(1, b"/Im Do", false);
        form_text_omission(&doc_explicit, page_explicit).unwrap();

        let (doc_null_res, page_null_res) = build_chain_doc(1, b"/Im Do", true);
        form_text_omission(&doc_null_res, page_null_res).unwrap();

        // Depth 16 passes, depth 17 is rejected.
        let (doc_16, page_16) = build_chain_doc(16, b"/Im Do", false);
        form_text_omission(&doc_16, page_16).unwrap();

        let (doc_17, page_17) = build_chain_doc(17, b"/Im Do", false);
        assert!(form_text_omission(&doc_17, page_17).is_err());

        // Malformed Tr inside Form with no painted text fails both form_text_omission and visibility.
        let (mut doc_bad_tr, page_bad_tr) = build_chain_doc(1, b"BT 3.5 Tr ET", false);
        assert!(form_text_omission(&doc_bad_tr, page_bad_tr).is_err());
        let mut bytes_bad_tr = Vec::new();
        doc_bad_tr.save_to(&mut bytes_bad_tr).unwrap();
        let vis_bad_tr: OcrTextVisibilityReport = serde_json::from_slice(
            &ocr_text_visibility_from_source(
                bytes_bad_tr.as_slice(),
                bytes_bad_tr.len() as u64,
                &[1],
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(vis_bad_tr.pages[0].uncertain.is_some());
    }

    #[test]
    fn evb_ocr_text_only_skips_non_evb_flate_streams_and_matches_full_inspection_on_evb_pages() {
        use flate2::{write::ZlibEncoder, Compression};
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct CountingSource<'a> {
            bytes: &'a [u8],
            read_bytes: AtomicU64,
        }
        impl ByteSource for &CountingSource<'_> {
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
                self.read_bytes
                    .fetch_add(buf.len() as u64, Ordering::Relaxed);
                let start = offset as usize;
                let end = start + buf.len();
                buf.copy_from_slice(&self.bytes[start..end]);
                Ok(())
            }
            fn copy_range(
                &self,
                offset: u64,
                len: u64,
                dest: &mut impl std::io::Write,
            ) -> std::io::Result<()> {
                self.read_bytes.fetch_add(len, Ordering::Relaxed);
                let start = offset as usize;
                let end = start + len as usize;
                dest.write_all(&self.bytes[start..end])
            }
        }

        let compress = |raw: &[u8]| {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(raw).unwrap();
            encoder.finish().unwrap()
        };

        // Build a large non-EVB FlateDecode content stream (> 16 KiB compressed) so we can verify
        // the prefix probe rejects it without reading the entire stream.
        let mut huge_non_evb = Vec::new();
        for i in 0..4000u32 {
            huge_non_evb.extend_from_slice(
                format!(
                    "BT /F1 10 Tf 1 0 0 1 {} {} Tm (Line {i} non-evb text) Tj ET\n",
                    i % 500,
                    i % 700
                )
                .as_bytes(),
            );
        }
        let huge_compressed = compress(&huge_non_evb);
        assert!(huge_compressed.len() > 8192);

        let evb_stream_bytes = b"% EVB_VIEWER_OCR_LAYER_BEGIN\nq\n1 0 0 1 0 0 cm\nBT\n3 Tr\n/F1 12 Tf\n1 0 0 1 10 380 Tm\n(Hello EVB) Tj\nET\nQ\n% EVB_VIEWER_OCR_LAYER_END\n";
        let evb_compressed = compress(evb_stream_bytes);

        let build_doc = |include_evb: bool| {
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let mut kids = Vec::new();

            // Page 1: large FlateDecode non-EVB stream.
            let p1_content = doc.add_object(Stream::new(
                dictionary! { "Filter" => "FlateDecode" },
                huge_compressed.clone(),
            ));
            let p1 = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => p1_content,
            });
            kids.push(p1.into());

            // Page 2: plain uncompressed non-EVB stream.
            let p2_content = doc.add_object(Stream::new(
                Dictionary::new(),
                b"BT /F1 10 Tf 10 700 Td (Ordinary page) Tj ET".to_vec(),
            ));
            let p2 = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => p2_content,
            });
            kids.push(p2.into());

            if include_evb {
                // Page 3: FlateDecode EVB OCR stream.
                let p3_content = doc.add_object(Stream::new(
                    dictionary! { "Filter" => "FlateDecode" },
                    evb_compressed.clone(),
                ));
                let p3 = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                    "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                    "Contents" => p3_content,
                });
                kids.push(p3.into());

                // Page 4: indirect /Contents array combining painted text and compressed EVB OCR.
                let p4_painted = doc.add_object(Stream::new(
                    Dictionary::new(),
                    b"BT /F1 10 Tf 10 700 Td (Painted) Tj ET".to_vec(),
                ));
                let p4_evb = doc.add_object(Stream::new(
                    dictionary! { "Filter" => "FlateDecode" },
                    evb_compressed.clone(),
                ));
                let p4_contents_array = doc.add_object(Object::Array(vec![
                    Object::Reference(p4_painted),
                    Object::Reference(p4_evb),
                ]));
                let p4 = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                    "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                    "Contents" => p4_contents_array,
                });
                kids.push(p4.into());
            }

            let count = kids.len() as i64;
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => kids,
                    "Count" => count,
                }),
            );
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", catalog_id);
            let mut out = Vec::new();
            doc.save_to(&mut out).unwrap();
            out
        };

        // 1. Non-EVB PDF returns empty pages and reads far less than the huge FlateDecode stream.
        let non_evb_pdf = build_doc(false);
        let counting = CountingSource {
            bytes: &non_evb_pdf,
            read_bytes: AtomicU64::new(0),
        };
        let fast_json = dispatch_ocr_text_visibility(
            &counting,
            non_evb_pdf.len() as u64,
            &[1, 2],
            b"evb-ocr-text-only",
        )
        .unwrap();
        let fast_report: OcrTextVisibilityReport = serde_json::from_slice(&fast_json).unwrap();
        assert!(fast_report.pages.is_empty());
        assert!(
            counting.read_bytes.load(Ordering::Relaxed) < huge_compressed.len() as u64,
            "prefix probe should avoid reading the full {}B compressed stream, read {}B",
            huge_compressed.len(),
            counting.read_bytes.load(Ordering::Relaxed)
        );

        // 2. Mixed PDF returns exact matching visibility for EVB pages (including indirect /Contents array).
        let mixed_pdf = build_doc(true);
        let full_json = ocr_text_visibility_from_source(
            mixed_pdf.as_slice(),
            mixed_pdf.len() as u64,
            &[3, 4],
            true,
        )
        .unwrap();
        let full_report: OcrTextVisibilityReport = serde_json::from_slice(&full_json).unwrap();
        let mixed_fast_json = evb_ocr_text_only_json_from_source(
            mixed_pdf.as_slice(),
            mixed_pdf.len() as u64,
            &[1, 2, 3, 4],
        )
        .unwrap();
        let mixed_fast_report: OcrTextVisibilityReport =
            serde_json::from_slice(&mixed_fast_json).unwrap();
        assert_eq!(mixed_fast_report.pages.len(), 2);
        assert_eq!(mixed_fast_report.pages[0].page_number, 3);
        assert_eq!(mixed_fast_report.pages[1].page_number, 4);
        assert!(mixed_fast_report.pages[0].evb_ocr_layer);
        assert!(mixed_fast_report.pages[1].evb_ocr_layer);
        assert!(mixed_fast_report.pages[1].painted_text);
        assert_eq!(
            serde_json::to_value(&mixed_fast_report.pages).unwrap(),
            serde_json::to_value(&full_report.pages).unwrap()
        );
    }

    #[test]
    fn sparse_visibility_matches_full_session_across_fixtures_and_bounds_loaded_objects() {
        // 1. Differential byte-exact parity against full `OcrTextVisibilitySession::open`
        //    across every readable repository fixture PDF for both payloads.
        let mut checked = 0usize;
        for path in crate::pdf_source::repository_fixture_pdfs() {
            let bytes = std::fs::read(&path).unwrap();
            let len = bytes.len() as u64;
            let Ok(mut full_session) = OcrTextVisibilitySession::open(bytes.as_slice(), len) else {
                continue;
            };
            let page_count = full_session.resolver.page_count();
            if page_count == 0 {
                continue;
            }
            let sample_pages: Vec<u32> = if page_count <= 4 {
                (1..=page_count).collect()
            } else {
                vec![1, page_count / 2, page_count]
            };
            for with_evb_ocr_text in [false, true] {
                let expected = full_session
                    .inspect_pages_json(&sample_pages, with_evb_ocr_text)
                    .unwrap();
                let got = ocr_text_visibility_from_source(
                    bytes.as_slice(),
                    len,
                    &sample_pages,
                    with_evb_ocr_text,
                )
                .unwrap();
                assert_eq!(
                    got, expected,
                    "sparse ocr_text_visibility mismatch on {} (with_evb_ocr_text={with_evb_ocr_text})",
                    path.display()
                );
            }
            let full_report = full_session.inspect_pages(&sample_pages, true).unwrap();
            let expected_evb_only = serde_json::to_vec(&OcrTextVisibilityReport {
                format: full_report.format,
                schema_version: full_report.schema_version,
                pages: full_report
                    .pages
                    .into_iter()
                    .filter(|page| page.evb_ocr_layer)
                    .collect(),
                strip_increment_base64: None,
            })
            .unwrap();
            let got_evb_only =
                evb_ocr_text_only_json_from_source(bytes.as_slice(), len, &sample_pages).unwrap();
            assert_eq!(
                got_evb_only,
                expected_evb_only,
                "sparse evb_ocr_text_only mismatch on {}",
                path.display()
            );
            checked += 1;
        }
        assert!(checked > 0, "expected at least one readable fixture PDF");

        // 2. Large 200-page nested tree with inherited /MediaBox, /Rotate, and /Resources:
        //    sparse loading must inspect only requested pages (never loading all 200 pages)
        //    and match full session byte-for-byte on both payloads and out-of-range errors.
        let mut doc = Document::with_version("1.5");
        let root_pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let mut branch_ids = Vec::new();
        for branch in 0..10u32 {
            let branch_id = doc.new_object_id();
            let mut kids = Vec::new();
            for offset in 0..20u32 {
                let page_num = branch * 20 + offset + 1;
                let content_bytes = if page_num == 42 {
                    b"% EVB_VIEWER_OCR_LAYER_BEGIN\nq\n1 0 0 1 0 0 cm\nBT\n3 Tr\n/F1 12 Tf\n1 0 0 1 10 380 Tm\n(Page 42 OCR) Tj\nET\nQ\n% EVB_VIEWER_OCR_LAYER_END\n".to_vec()
                } else {
                    format!("BT /F1 10 Tf 10 700 Td (Page {page_num}) Tj ET").into_bytes()
                };
                let content_id = doc.add_object(Stream::new(Dictionary::new(), content_bytes));
                let page_id = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => branch_id,
                    "Contents" => content_id,
                });
                kids.push(Object::Reference(page_id));
            }
            doc.set_object(
                branch_id,
                dictionary! {
                    "Type" => "Pages",
                    "Parent" => root_pages_id,
                    "Kids" => kids,
                    "Count" => 20,
                    "Rotate" => if branch % 2 == 0 { 90 } else { 0 },
                },
            );
            branch_ids.push(Object::Reference(branch_id));
        }
        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => branch_ids,
                "Count" => 200,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            },
        );
        let catalog_id =
            doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut nested_bytes = Vec::new();
        doc.save_to(&mut nested_bytes).unwrap();
        let nested_len = nested_bytes.len() as u64;

        let mut full_session =
            OcrTextVisibilitySession::open(nested_bytes.as_slice(), nested_len).unwrap();
        for pages in [&[1u32, 2, 3][..], &[41, 42, 43][..], &[198, 199, 200][..]] {
            let expected_with = full_session.inspect_pages_json(pages, true).unwrap();
            crate::pdf_source::reset_source_pdf_loaded_object_count();
            let got_with =
                ocr_text_visibility_from_source(nested_bytes.as_slice(), nested_len, pages, true)
                    .unwrap();
            let loaded_with = crate::pdf_source::source_pdf_loaded_object_count();
            assert_eq!(got_with, expected_with);
            assert!(
                loaded_with < 80,
                "sparse ocr_text_visibility loaded {loaded_with} objects for 3 of 200 pages"
            );

            let full_report = full_session.inspect_pages(pages, true).unwrap();
            let expected_only = serde_json::to_vec(&OcrTextVisibilityReport {
                format: full_report.format,
                schema_version: full_report.schema_version,
                pages: full_report
                    .pages
                    .into_iter()
                    .filter(|p| p.evb_ocr_layer)
                    .collect(),
                strip_increment_base64: None,
            })
            .unwrap();
            crate::pdf_source::reset_source_pdf_loaded_object_count();
            let got_only =
                evb_ocr_text_only_json_from_source(nested_bytes.as_slice(), nested_len, pages)
                    .unwrap();
            let loaded_only = crate::pdf_source::source_pdf_loaded_object_count();
            assert_eq!(got_only, expected_only);
            assert!(
                loaded_only < 120,
                "sparse evb_ocr_text_only loaded {loaded_only} objects for 3 of 200 pages"
            );
        }

        // Out-of-range errors match full session identically.
        assert_eq!(
            ocr_text_visibility_from_source(nested_bytes.as_slice(), nested_len, &[201], true)
                .unwrap_err()
                .to_string(),
            full_session
                .inspect_pages_json(&[201], true)
                .unwrap_err()
                .to_string()
        );
        assert_eq!(
            evb_ocr_text_only_json_from_source(nested_bytes.as_slice(), nested_len, &[201])
                .unwrap_err()
                .to_string(),
            full_session
                .inspect_pages_json(&[201], true)
                .unwrap_err()
                .to_string()
        );
    }
}
