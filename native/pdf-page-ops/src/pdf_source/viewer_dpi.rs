//! Sparse single-page physical source DPI query for `IPdfPage.getSourceDpi()`.
//!
//! Loads only the requested page's tree branch and walks it with the scan
//! cleanup raster inventory (`inspect_page_for_source_dpi`), so Form XObject
//! matrices, visible annotation appearances, optional content, inline images,
//! attached masks, and `/UserUnit` follow one canonical PDF walk with zero
//! image stream decoding.

use super::{PageRead, ViewerSourceSession};
use crate::page_sizes::FULL_PAGE_EDGE_FRACTION;
use crate::pdf_source::{open_append_base_index, ByteSource, Reader, XrefIndex};
use crate::scan_cleanup_pdf::{
    inspect_page_for_source_dpi, placement_bounds, SourceDpiPageInspection, SourceDpiRasterUse,
};
use crate::types::Result;
use crate::PdfRect;
use evb_native_support::{NativeError, NativeErrorCode};
use serde_json::{json, Value};
use std::cell::OnceCell;

const MAX_SAFE_JS_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, Copy)]
struct CandidateImage {
    area: u128,
    dpi: u64,
}

impl CandidateImage {
    fn is_better_than(self, other: Option<Self>) -> bool {
        match other {
            None => true,
            Some(prev) => self.area > prev.area || (self.area == prev.area && self.dpi > prev.dpi),
        }
    }
}

fn unsupported() -> Value {
    json!({ "kind": "unsupported" })
}

fn image_source_dpi(
    width_px: i64,
    height_px: i64,
    placement: [f64; 6],
    user_unit: f64,
) -> Option<u64> {
    if width_px <= 0 || height_px <= 0 {
        return None;
    }
    let scale_x = placement[0].hypot(placement[1]);
    let scale_y = placement[2].hypot(placement[3]);
    if !scale_x.is_finite() || !scale_y.is_finite() || scale_x <= 0.0 || scale_y <= 0.0 {
        return None;
    }
    let unit = if user_unit.is_finite() && user_unit > 0.0 {
        user_unit
    } else {
        1.0
    };
    let raw_dpi = ((width_px as f64) * 72.0 / (scale_x * unit))
        .max((height_px as f64) * 72.0 / (scale_y * unit));
    if !raw_dpi.is_finite() || raw_dpi <= 0.0 {
        return None;
    }
    let rounded = raw_dpi.round();
    let dpi = if unit == 1.0 {
        rounded
    } else {
        rounded.max(1.0)
    };
    if !dpi.is_finite() || !(1.0..=MAX_SAFE_JS_INTEGER).contains(&dpi) {
        return None;
    }
    Some(dpi as u64)
}

/// Computes the physical resolution of a page's scan: its largest image, or
/// the largest 1-bit mask (`stencil`, `mask`, `smask`, or 1-bit `image`) drawn
/// over it when the mask covers at least 95% of its pixel area and is finer.
/// Returns `None` for a page without an image.
fn resolve_page_source_dpi(uses: &[SourceDpiRasterUse], user_unit: f64) -> Option<u64> {
    let mut dominant: Option<CandidateImage> = None;
    let mut mask: Option<CandidateImage> = None;

    for use_row in uses {
        let Some(dpi) = image_source_dpi(
            use_row.width_px,
            use_row.height_px,
            use_row.placement,
            user_unit,
        ) else {
            continue;
        };
        let area = (use_row.width_px as u128) * (use_row.height_px as u128);
        let candidate = CandidateImage { area, dpi };

        if use_row.kind == "image" && candidate.is_better_than(dominant) {
            dominant = Some(candidate);
        }
        let is_bilevel_mask = use_row.kind == "stencil"
            || (use_row.bits_per_component == 1
                && matches!(use_row.kind, "image" | "mask" | "smask"));
        if is_bilevel_mask && candidate.is_better_than(mask) {
            mask = Some(candidate);
        }
    }

    let dominant = dominant?;
    if let Some(mask) = mask {
        if (mask.area as f64) >= (dominant.area as f64) * 0.95 && mask.dpi > dominant.dpi {
            return Some(mask.dpi);
        }
    }
    Some(dominant.dpi)
}

/// Computes physical source DPI for 1-based `page_number` without decoding
/// image streams.
///
/// Returns:
/// - `{"kind": "sourceDpi", "dpi": <positive integer>}` when the page paints
///   a measurable image (upgraded by any finer covering bilevel mask).
/// - `{"kind": "sourceDpi", "dpi": null}` when the page paints no image.
/// - `{"kind": "unsupported"}` when the sparse raster inventory is incomplete
///   or exceeds bounded inspection limits.
#[cfg(test)]
fn read_source_dpi<S: ByteSource>(source: S, len: u64, page_number: u32) -> Result<Value> {
    source_dpi(&mut ViewerSourceSession::request(source, len)?, page_number)
}

pub(super) fn source_dpi<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
) -> Result<Value> {
    let Some(dpi) = inspect_dpi(session, page_number)? else {
        return Ok(unsupported());
    };
    Ok(json!({
        "kind": "sourceDpi",
        "dpi": dpi,
    }))
}

/// Share of the page that images must cover for their resolution to stand for
/// the page's. Below it, most of the page is something else.
const MIN_SCAN_PAGE_SHARE: f64 = 0.5;

/// Physical DPI of the images that make up most of the page, and that of a
/// smaller picture beside other content, when measurable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageImageDpi {
    Scan(u64),
    Picture(u64),
}

/// How finely the page's images were sampled. `view` is the visible page box.
pub fn page_image_dpi<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
    view: [f64; 4],
) -> Result<Option<PageImageDpi>> {
    let Some(inspected) = inspect_rasters(session, page_number)? else {
        return Ok(None);
    };
    let Some(dpi) = resolve_page_source_dpi(&inspected.raster_uses, inspected.user_unit) else {
        return Ok(None);
    };
    let [x1, y1, x2, y2] = view;
    // The sum is an upper bound, so a page is called a scan when in doubt.
    let covered: f64 = inspected
        .raster_uses
        .iter()
        .filter(|row| matches!(row.kind, "image" | "stencil"))
        .map(|row| {
            placement_bounds(row.placement).map_or(f64::INFINITY, |b| {
                (b.x2.min(x2) - b.x1.max(x1)).max(0.0) * (b.y2.min(y2) - b.y1.max(y1)).max(0.0)
            })
        })
        .sum();
    Ok(Some(
        if covered < (x2 - x1) * (y2 - y1) * MIN_SCAN_PAGE_SHARE {
            PageImageDpi::Picture(dpi)
        } else {
            PageImageDpi::Scan(dpi)
        },
    ))
}

fn inspect_dpi<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
) -> Result<Option<Option<u64>>> {
    Ok(inspect_rasters(session, page_number)?
        .map(|inspected| resolve_page_source_dpi(&inspected.raster_uses, inspected.user_unit)))
}

fn inspect_rasters<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
) -> Result<Option<SourceDpiPageInspection>> {
    let inspected = session
        .page(page_number, PageRead::SourceDpi)
        .and_then(|(pdf, page_id)| inspect_page_for_source_dpi(&pdf, page_id));
    let inspected = match inspected {
        Ok(inspected) => inspected,
        Err(error)
            if error
                .downcast_ref::<NativeError>()
                .is_some_and(|native| native.code == NativeErrorCode::TooLarge) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !inspected.raster_inventory_complete {
        return Ok(None);
    }
    Ok(Some(inspected))
}

/// Page coverage facts for picture export. Only definite mixed evidence may
/// replace the established document scan sampling; unknown coverage is not a
/// new claim that the page is a scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportPageCoverage {
    Mixed,
    ScanOrUnknown,
    CheckClippedXObjects,
}

#[derive(Clone, Copy, Debug)]
pub struct ExportPageDpi {
    pub source_dpi: Option<u64>,
    pub picture_dpi: Option<u64>,
    /// Finest 1-bit picture or stencil that alone covers the page.
    pub bilevel_scan_dpi: Option<u64>,
    /// Native pixel dimensions along PDF X and Y when the page is one
    /// unclipped, axis-aligned, square-pixel image matching the visible box
    /// with no visible paint over it.
    pub full_page_scan_pixels: Option<(u32, u32)>,
    pub coverage: ExportPageCoverage,
}

fn full_page_scan_pixels(inspected: &SourceDpiPageInspection, view: PdfRect) -> Option<(u32, u32)> {
    if inspected.has_overlay || inspected.coverage_complex {
        return None;
    }
    let [image] = inspected.raster_uses.as_slice() else {
        return None;
    };
    if image.kind != "image" {
        return None;
    }
    let width_px = u32::try_from(image.width_px).ok().filter(|&w| w > 0)?;
    let height_px = u32::try_from(image.height_px).ok().filter(|&h| h > 0)?;
    let bounds = placement_bounds(image.placement)?;
    const EDGE_EPS: f64 = 1e-3;
    if (bounds.x1 - view.x1).abs() > EDGE_EPS
        || (bounds.y1 - view.y1).abs() > EDGE_EPS
        || (bounds.x2 - view.x2).abs() > EDGE_EPS
        || (bounds.y2 - view.y2).abs() > EDGE_EPS
    {
        return None;
    }
    let [a, b, c, d, _, _] = image.placement;
    let scale_x = a.hypot(b);
    let scale_y = c.hypot(d);
    if !scale_x.is_finite() || !scale_y.is_finite() || scale_x <= 0.0 || scale_y <= 0.0 {
        return None;
    }
    // Anisotropic scans (such as 204x98 DPI fax pages) need square-pixel resampling.
    let density_x = f64::from(width_px) / scale_x;
    let density_y = f64::from(height_px) / scale_y;
    if density_x.min(density_y) < density_x.max(density_y) * 0.99 {
        return None;
    }
    const AXIS_EPS: f64 = 1e-6;
    if b.abs() <= scale_x * AXIS_EPS && c.abs() <= scale_y * AXIS_EPS {
        Some((width_px, height_px))
    } else if a.abs() <= scale_x * AXIS_EPS && d.abs() <= scale_y * AXIS_EPS {
        Some((height_px, width_px))
    } else {
        None
    }
}

/// Inspect only geometry and existing raster facts. Summed crop-clipped bounds
/// are an upper bound, not a claim of painted coverage: intersecting pictures
/// and clipped forms cannot make a page definitely a scan.
fn export_dpi_evidence(inspected: &SourceDpiPageInspection, view: PdfRect) -> ExportPageDpi {
    let uses = &inspected.raster_uses;
    let source_dpi = resolve_page_source_dpi(uses, inspected.user_unit);
    let page_area = view.width() * view.height();
    let mut possible_area = 0.0;
    let mut picture_dpi = source_dpi;
    let full_page = page_area * FULL_PAGE_EDGE_FRACTION.powi(2);
    let mut bilevel_scan_dpi = None;
    let mut measurable = page_area.is_finite() && page_area > 0.0;
    for image in uses
        .iter()
        .filter(|row| matches!(row.kind, "image" | "stencil"))
    {
        let Some(bounds) = placement_bounds(image.placement) else {
            measurable = false;
            continue;
        };
        let width = (bounds.x2.min(view.x2) - bounds.x1.max(view.x1)).max(0.0);
        let height = (bounds.y2.min(view.y2) - bounds.y1.max(view.y1)).max(0.0);
        // Bounding rectangles can overcount sheared images. The original
        // parallelogram's area is a second upper bound on the painted area.
        let [a, b, c, d, _, _] = image.placement;
        let placed_area = (a * d - b * c).abs();
        let crop_area = width * height;
        if !placed_area.is_finite() || !crop_area.is_finite() {
            measurable = false;
            continue;
        }
        let area = placed_area.min(crop_area);
        possible_area += area;
        if area > 0.0 {
            let dpi = image_source_dpi(
                image.width_px,
                image.height_px,
                image.placement,
                inspected.user_unit,
            );
            if image.kind == "image" {
                picture_dpi = picture_dpi.max(dpi);
            }
            if area >= full_page && (image.kind == "stencil" || image.bits_per_component == 1) {
                bilevel_scan_dpi = bilevel_scan_dpi.max(dpi);
            }
        }
    }
    if inspected.has_overlay {
        picture_dpi = picture_dpi.max(bilevel_scan_dpi.take());
    }
    let coverage = if inspected.has_overlay
        || uses.is_empty()
        || (source_dpi.is_some() && measurable && possible_area < full_page)
    {
        ExportPageCoverage::Mixed
    } else if source_dpi.is_some() && inspected.coverage_complex && inspected.single_external_image
    {
        // The existing visibility walk already knows clipping; only ask it
        // where the placement inventory can't decide and the DPI would change.
        ExportPageCoverage::CheckClippedXObjects
    } else {
        ExportPageCoverage::ScanOrUnknown
    };
    ExportPageDpi {
        source_dpi,
        picture_dpi,
        bilevel_scan_dpi,
        full_page_scan_pixels: full_page_scan_pixels(inspected, view),
        coverage,
    }
}

pub fn page_export_dpi<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
    view: PdfRect,
) -> Result<Option<ExportPageDpi>> {
    Ok(inspect_rasters(session, page_number)?
        .map(|inspected| export_dpi_evidence(&inspected, view)))
}

/// At most what the pictures of a page take decoded, whatever size they are drawn
/// at: the inventory doesn't tell gray from RGB. `None` when it is incomplete.
pub fn page_picture_bytes<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
) -> Result<Option<u64>> {
    Ok(inspect_rasters(session, page_number)?.map(|inspected| {
        inspected
            .raster_uses
            .iter()
            .map(|image| {
                let side = |pixels: i64| u64::try_from(pixels).unwrap_or(0);
                let samples = side(image.width_px).saturating_mul(side(image.height_px));
                match image.bits_per_component {
                    1 => samples.div_ceil(8),
                    16 => samples.saturating_mul(6),
                    _ => samples.saturating_mul(3),
                }
            })
            .fold(0, u64::saturating_add)
    }))
}

/// Existing clipped image coverage, for ambiguous external-image pages only.
/// Every such page of a document reads the same index, opened for the first one.
pub struct ClippedPageCoverage<'a, S> {
    source: &'a S,
    len: u64,
    index: OnceCell<Option<(Reader<'a, S>, XrefIndex)>>,
}

impl<'a, S: ByteSource> ClippedPageCoverage<'a, S> {
    pub fn new(source: &'a S, len: u64) -> Self {
        Self {
            source,
            len,
            index: OnceCell::new(),
        }
    }

    /// Incomplete inspection conservatively keeps the old export choice.
    pub fn is_mixed(&self, page: u32) -> Result<bool> {
        let index = self
            .index
            .get_or_init(|| open_append_base_index(self.source, self.len).ok());
        let bytes = crate::ocr_layer::visibility::ocr_text_visibility_from_index(
            self.source,
            self.len,
            index.as_ref(),
            &[page],
            false,
        )?;
        let report: crate::ocr_layer::visibility::OcrTextVisibilityReport =
            serde_json::from_slice(&bytes)?;
        Ok(report.pages.first().is_some_and(|p| {
            p.page_number == page
                && p.uncertain.is_none()
                && p.unsupported.is_none()
                && p.image_coverage > 0.0
                && p.image_coverage < FULL_PAGE_EDGE_FRACTION.powi(2)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{read_source_dpi, resolve_page_source_dpi, unsupported, SourceDpiRasterUse};
    use crate::pdf_source::ByteSource;
    use evb_native_support::{NativeError, NativeErrorCode};
    use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
    use serde_json::{json, Value};
    use std::cell::RefCell;
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};

    struct RecordingSource<'a> {
        bytes: &'a [u8],
        reads: RefCell<Vec<(u64, u64)>>,
    }

    impl<'a> RecordingSource<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self {
                bytes,
                reads: RefCell::new(Vec::new()),
            }
        }

        fn overlaps(&self, start: u64, end: u64) -> bool {
            assert!(start < end);
            self.reads.borrow().iter().any(|&(r_start, r_len)| {
                let r_end = r_start.saturating_add(r_len);
                r_start < end && start < r_end
            })
        }
    }

    impl ByteSource for RecordingSource<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, buffer.len() as u64));
            self.bytes.read_at(offset, buffer)
        }

        fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, len));
            self.bytes.copy_range(offset, len, output)
        }
    }

    fn fixture_path(rel: &str) -> PathBuf {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        for ancestor in manifest_dir.ancestors() {
            let candidate = ancestor.join("tests/fixtures").join(rel);
            if candidate.is_file() {
                return candidate;
            }
        }
        panic!("fixture not found relative to {manifest_dir:?}: {rel}");
    }

    fn save_doc(doc: &mut Document) -> Vec<u8> {
        let mut out = Vec::new();
        doc.save_to(&mut out).expect("save synthetic pdf");
        out
    }

    fn add_image_xobject(
        doc: &mut Document,
        width: i64,
        height: i64,
        bpc: i64,
        stencil: bool,
    ) -> ObjectId {
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width,
            "Height" => height,
            "BitsPerComponent" => bpc,
        };
        if stencil {
            dict.set("ImageMask", true);
        } else {
            dict.set("ColorSpace", "DeviceGray");
        }
        doc.add_object(Stream::new(dict, vec![0u8; 4]))
    }

    fn add_form_xobject(
        doc: &mut Document,
        content: &str,
        matrix: Option<[f32; 6]>,
        bbox: [f32; 4],
        xobjects: Dictionary,
    ) -> ObjectId {
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![bbox[0].into(), bbox[1].into(), bbox[2].into(), bbox[3].into()],
        };
        if let Some(m) = matrix {
            dict.set(
                "Matrix",
                vec![
                    m[0].into(),
                    m[1].into(),
                    m[2].into(),
                    m[3].into(),
                    m[4].into(),
                    m[5].into(),
                ],
            );
        }
        if !xobjects.is_empty() {
            dict.set(
                "Resources",
                dictionary! {
                    "XObject" => xobjects,
                },
            );
        }
        doc.add_object(Stream::new(dict, content.as_bytes().to_vec()))
    }

    fn build_single_page_pdf(
        doc: &mut Document,
        content: &str,
        xobjects: Dictionary,
        annots: Vec<Object>,
        user_unit: Option<f32>,
    ) -> Vec<u8> {
        let pages_id = doc.new_object_id();
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
        let mut page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
        };
        if !xobjects.is_empty() {
            page_dict.set(
                "Resources",
                dictionary! {
                    "XObject" => xobjects,
                },
            );
        }
        if !annots.is_empty() {
            page_dict.set("Annots", annots);
        }
        if let Some(unit) = user_unit {
            page_dict.set("UserUnit", unit);
        }
        let page_id = doc.add_object(page_dict);
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        };
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        save_doc(doc)
    }

    fn dpi_of(bytes: &[u8], page_number: u32) -> Value {
        read_source_dpi(bytes, bytes.len() as u64, page_number).expect("read_source_dpi")
    }

    #[test]
    fn direct_image_and_empty_page() {
        let mut doc = Document::with_version("1.7");
        let im0 = add_image_xobject(&mut doc, 200, 400, 8, false);
        let bytes = build_single_page_pdf(
            &mut doc,
            "q 100 0 0 200 0 0 cm /Im0 Do Q",
            dictionary! { "Im0" => im0 },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 144 })
        );

        let mut empty_doc = Document::with_version("1.7");
        let empty_bytes = build_single_page_pdf(
            &mut empty_doc,
            "BT /F1 12 Tf 72 720 Td (hello) Tj ET",
            Dictionary::new(),
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&empty_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": null })
        );
    }

    #[test]
    fn nested_non_commuting_form_matrices_and_sibling_ctm_restoration() {
        // Outer [2, 0, 0, 3, 0, 0] * Inner [0, 2/3, -2, 0, 0, 0] = [0, 2, -4, 0, 0, 0]
        // then cm [100, 0, 0, 25, 0, 0] = [0, 200, -100, 0, 0, 0] => scaleX=200, scaleY=100.
        // 400x200 image => 400*72/200 = 144, 200*72/100 = 144 (reversing order gives 72/288).
        let mut doc = Document::with_version("1.7");
        let im0 = add_image_xobject(&mut doc, 400, 200, 8, false);
        let inner = add_form_xobject(
            &mut doc,
            "q 100 0 0 25 0 0 cm /Im0 Do Q",
            Some([0.0, 2.0 / 3.0, -2.0, 0.0, 0.0, 0.0]),
            [0.0, 0.0, 100.0, 100.0],
            dictionary! { "Im0" => im0 },
        );
        let outer = add_form_xobject(
            &mut doc,
            "/Inner Do",
            Some([2.0, 0.0, 0.0, 3.0, 0.0, 0.0]),
            [0.0, 0.0, 100.0, 100.0],
            dictionary! { "Inner" => inner },
        );
        let bytes = build_single_page_pdf(
            &mut doc,
            "/Outer Do",
            dictionary! { "Outer" => outer },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 144 })
        );

        // Following sibling draw after a 4x Form XObject must see restored page CTM:
        // 300x300 drawn at 100x100 pt => 216 DPI (not 54 DPI from a leaked 4x Form matrix).
        let mut doc2 = Document::with_version("1.7");
        let small = add_image_xobject(&mut doc2, 100, 100, 8, false);
        let sibling = add_image_xobject(&mut doc2, 300, 300, 8, false);
        let form = add_form_xobject(
            &mut doc2,
            "25 0 0 25 0 0 cm /Small Do",
            Some([4.0, 0.0, 0.0, 4.0, 0.0, 0.0]),
            [0.0, 0.0, 100.0, 100.0],
            dictionary! { "Small" => small },
        );
        let bytes2 = build_single_page_pdf(
            &mut doc2,
            "/Form Do 100 0 0 100 0 0 cm /Sibling Do",
            dictionary! { "Form" => form, "Sibling" => sibling },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&bytes2, 1),
            json!({ "kind": "sourceDpi", "dpi": 216 })
        );
    }

    #[test]
    fn annotation_appearance_matrices_isolation_visibility_and_malformed() {
        // Page has a 200x200 CTM with a 600x600 image (216 DPI) AND an annotation whose
        // appearance leaves an unclosed `q`, nests a Form, and paints a smaller 200x400 stamp.
        let mut doc = Document::with_version("1.7");
        let page_img = add_image_xobject(&mut doc, 600, 600, 8, false);
        let stamp_img = add_image_xobject(&mut doc, 200, 400, 8, false);
        let nested_form = add_form_xobject(
            &mut doc,
            "25 0 0 100 0 0 cm /StampImg Do",
            Some([2.0, 0.0, 0.0, 2.0 / 3.0, 0.0, 0.0]),
            [0.0, 0.0, 100.0, 100.0],
            dictionary! { "StampImg" => stamp_img },
        );
        let ap_stream = add_form_xobject(
            &mut doc,
            "q /NestedForm Do",
            Some([2.0, 0.0, 0.0, 3.0, 0.0, 0.0]),
            [0.0, 0.0, 50.0, 67.0],
            dictionary! { "NestedForm" => nested_form },
        );
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 50.into(), 100.into()],
            "AP" => dictionary! { "N" => ap_stream },
        });
        let bytes = build_single_page_pdf(
            &mut doc,
            "200 0 0 200 0 0 cm /PageImg Do",
            dictionary! { "PageImg" => page_img },
            vec![annot.into()],
            None,
        );
        assert_eq!(
            dpi_of(&bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 216 })
        );

        // When the annotation stamp is the ONLY image on the page, its placement + appearance
        // Matrix + nested Form Matrix determine the DPI:
        // placement = [0.5, 0, 0, 100/201, 0, 0], appearance = [2, 0, 0, 3, 0, 0],
        // nested = [2, 0, 0, 2/3, 0, 0], cm = [25, 0, 0, 100, 0, 0]
        // => scaleX = 50 (200*72/50 = 288), scaleY = 20000/201 (400*72/(20000/201) = 289.44 => 289).
        let mut stamp_only = Document::with_version("1.7");
        let stamp_img = add_image_xobject(&mut stamp_only, 200, 400, 8, false);
        let nested_form = add_form_xobject(
            &mut stamp_only,
            "25 0 0 100 0 0 cm /StampImg Do",
            Some([2.0, 0.0, 0.0, 2.0 / 3.0, 0.0, 0.0]),
            [0.0, 0.0, 100.0, 100.0],
            dictionary! { "StampImg" => stamp_img },
        );
        let ap_stream = add_form_xobject(
            &mut stamp_only,
            "/NestedForm Do",
            Some([2.0, 0.0, 0.0, 3.0, 0.0, 0.0]),
            [0.0, 0.0, 50.0, 67.0],
            dictionary! { "NestedForm" => nested_form },
        );
        let annot = stamp_only.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 50.into(), 100.into()],
            "AP" => dictionary! { "N" => ap_stream },
        });
        let stamp_only_bytes = build_single_page_pdf(
            &mut stamp_only,
            "",
            Dictionary::new(),
            vec![annot.into()],
            None,
        );
        assert_eq!(
            dpi_of(&stamp_only_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 289 })
        );

        // Hidden (/F 2) and NoView (/F 32) annotations do not contribute.
        let mut hidden_doc = Document::with_version("1.7");
        let hidden_img = add_image_xobject(&mut hidden_doc, 400, 400, 8, false);
        let hidden_ap = add_form_xobject(
            &mut hidden_doc,
            "100 0 0 100 0 0 cm /Img Do",
            None,
            [0.0, 0.0, 100.0, 100.0],
            dictionary! { "Img" => hidden_img },
        );
        let hidden_annot = hidden_doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "F" => 2,
            "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "AP" => dictionary! { "N" => hidden_ap },
        });
        let noview_annot = hidden_doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "F" => 32,
            "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "AP" => dictionary! { "N" => hidden_ap },
        });
        let hidden_bytes = build_single_page_pdf(
            &mut hidden_doc,
            "",
            Dictionary::new(),
            vec![hidden_annot.into(), noview_annot.into()],
            None,
        );
        assert_eq!(
            dpi_of(&hidden_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": null })
        );

        // Unreadable annotation appearance (missing /BBox) reports unsupported.
        let mut bad_doc = Document::with_version("1.7");
        let bad_img = add_image_xobject(&mut bad_doc, 200, 200, 8, false);
        let bad_ap = bad_doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Img" => bad_img },
                },
            },
            b"100 0 0 100 0 0 cm /Img Do".to_vec(),
        ));
        let bad_annot = bad_doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "AP" => dictionary! { "N" => bad_ap },
        });
        let bad_bytes = build_single_page_pdf(
            &mut bad_doc,
            "",
            Dictionary::new(),
            vec![bad_annot.into()],
            None,
        );
        assert_eq!(dpi_of(&bad_bytes, 1), json!({ "kind": "unsupported" }));

        // Degenerate zero-size annotation /BBox is skipped cleanly without marking page unsupported.
        let mut deg_doc = Document::with_version("1.7");
        let page_img = add_image_xobject(&mut deg_doc, 200, 200, 8, false);
        let deg_img = add_image_xobject(&mut deg_doc, 1000, 1000, 8, false);
        let deg_ap = add_form_xobject(
            &mut deg_doc,
            "100 0 0 100 0 0 cm /DegImg Do",
            None,
            [0.0, 0.0, 0.0, 0.0],
            dictionary! { "DegImg" => deg_img },
        );
        let deg_annot = deg_doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 50.into(), 100.into()],
            "AP" => dictionary! { "N" => deg_ap },
        });
        let deg_bytes = build_single_page_pdf(
            &mut deg_doc,
            "100 0 0 100 0 0 cm /PageImg Do",
            dictionary! { "PageImg" => page_img },
            vec![deg_annot.into()],
            None,
        );
        assert_eq!(
            dpi_of(&deg_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 144 })
        );

        // Appearance state dictionary selects the active /AS state.
        let mut state_doc = Document::with_version("1.7");
        let on_img = add_image_xobject(&mut state_doc, 300, 300, 8, false);
        let off_img = add_image_xobject(&mut state_doc, 600, 600, 8, false);
        let on_ap = add_form_xobject(
            &mut state_doc,
            "100 0 0 100 0 0 cm /OnImg Do",
            None,
            [0.0, 0.0, 100.0, 100.0],
            dictionary! { "OnImg" => on_img },
        );
        let off_ap = add_form_xobject(
            &mut state_doc,
            "100 0 0 100 0 0 cm /OffImg Do",
            None,
            [0.0, 0.0, 100.0, 100.0],
            dictionary! { "OffImg" => off_img },
        );
        let state_annot = state_doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "AS" => "On",
            "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "AP" => dictionary! {
                "N" => dictionary! { "On" => on_ap, "Off" => off_ap },
            },
        });
        let state_bytes = build_single_page_pdf(
            &mut state_doc,
            "",
            Dictionary::new(),
            vec![state_annot.into()],
            None,
        );
        assert_eq!(
            dpi_of(&state_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 216 })
        );
    }

    #[test]
    fn mask_dominance_stencil_attached_masks_and_thresholds() {
        // 1. Covering finer stencil mask upgrades 100 DPI background to 300 DPI.
        let mut doc = Document::with_version("1.7");
        let bg = add_image_xobject(&mut doc, 850, 1100, 8, false);
        let stencil = add_image_xobject(&mut doc, 2550, 3300, 1, true);
        let bytes = build_single_page_pdf(
            &mut doc,
            "612 0 0 792 0 0 cm /Bg Do /Mask Do",
            dictionary! { "Bg" => bg, "Mask" => stencil },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 300 })
        );

        // 2. Attached 1-bit /Mask stream on a foreground image upgrades 100 DPI to 300 DPI.
        let mut mask_doc = Document::with_version("1.7");
        let explicit_mask = add_image_xobject(&mut mask_doc, 2550, 3300, 1, true);
        let fg = mask_doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 850,
                "Height" => 1100,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
                "Mask" => explicit_mask,
            },
            vec![0u8; 4],
        ));
        let mask_bytes = build_single_page_pdf(
            &mut mask_doc,
            "612 0 0 792 0 0 cm /Fg Do",
            dictionary! { "Fg" => fg },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&mask_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 300 })
        );

        // 3. 8-bit /SMask (soft alpha, not bilevel) does NOT upgrade DPI.
        let mut alpha_doc = Document::with_version("1.7");
        let alpha_smask = add_image_xobject(&mut alpha_doc, 2550, 3300, 8, false);
        let bg_alpha = alpha_doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 850,
                "Height" => 1100,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
                "SMask" => alpha_smask,
            },
            vec![0u8; 4],
        ));
        let alpha_bytes = build_single_page_pdf(
            &mut alpha_doc,
            "612 0 0 792 0 0 cm /Bg Do",
            dictionary! { "Bg" => bg_alpha },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&alpha_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 100 })
        );

        // 4. Stencil smaller than 95% of dominant image pixel area does NOT upgrade DPI.
        let mut small_mask_doc = Document::with_version("1.7");
        let bg2 = add_image_xobject(&mut small_mask_doc, 1000, 1000, 8, false);
        let small_stencil = add_image_xobject(&mut small_mask_doc, 900, 1000, 1, true);
        let small_mask_bytes = build_single_page_pdf(
            &mut small_mask_doc,
            "q 720 0 0 720 0 0 cm /Bg Do Q q 216 0 0 240 0 0 cm /St Do Q",
            dictionary! { "Bg" => bg2, "St" => small_stencil },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&small_mask_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 100 })
        );

        // 5. Stencil-only page without any regular image yields dpi: null.
        let mut stencil_only_doc = Document::with_version("1.7");
        let only_stencil = add_image_xobject(&mut stencil_only_doc, 600, 600, 1, true);
        let stencil_only_bytes = build_single_page_pdf(
            &mut stencil_only_doc,
            "200 0 0 200 0 0 cm /St Do",
            dictionary! { "St" => only_stencil },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&stencil_only_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": null })
        );

        // 6. Attached 1-bit /SMask stream upgrades 100 DPI to 300 DPI.
        let mut smask_doc = Document::with_version("1.7");
        let bilevel_smask = add_image_xobject(&mut smask_doc, 2550, 3300, 1, false);
        let fg_smask = smask_doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 850,
                "Height" => 1100,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
                "SMask" => bilevel_smask,
            },
            vec![0u8; 4],
        ));
        let smask_bytes = build_single_page_pdf(
            &mut smask_doc,
            "612 0 0 792 0 0 cm /Fg Do",
            dictionary! { "Fg" => fg_smask },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&smask_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 300 })
        );

        // 7. Coarser covering stencil mask must not downgrade a finer dominant image.
        let mut coarser_doc = Document::with_version("1.7");
        let fine_img = add_image_xobject(&mut coarser_doc, 1000, 1000, 8, false);
        let coarse_stencil = add_image_xobject(&mut coarser_doc, 1000, 1000, 1, true);
        let coarser_bytes = build_single_page_pdf(
            &mut coarser_doc,
            "q 240 0 0 240 0 0 cm /Img Do Q q 720 0 0 720 0 0 cm /St Do Q",
            dictionary! { "Img" => fine_img, "St" => coarse_stencil },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&coarser_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 300 })
        );

        // 8. Equal-area images break ties by higher DPI.
        let mut tie_doc = Document::with_version("1.7");
        let img_a = add_image_xobject(&mut tie_doc, 200, 200, 8, false);
        let img_b = add_image_xobject(&mut tie_doc, 200, 200, 8, false);
        let tie_bytes = build_single_page_pdf(
            &mut tie_doc,
            "q 100 0 0 100 0 0 cm /A Do Q q 50 0 0 50 0 0 cm /B Do Q",
            dictionary! { "A" => img_a, "B" => img_b },
            Vec::new(),
            None,
        );
        assert_eq!(
            dpi_of(&tie_bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 288 })
        );
    }

    #[test]
    fn user_unit_divides_dpi_to_physical_resolution() {
        let mut doc1 = Document::with_version("1.7");
        let im1 = add_image_xobject(&mut doc1, 600, 600, 8, false);
        let bytes1 = build_single_page_pdf(
            &mut doc1,
            "200 0 0 200 0 0 cm /Im0 Do",
            dictionary! { "Im0" => im1 },
            Vec::new(),
            Some(1.0),
        );
        assert_eq!(
            dpi_of(&bytes1, 1),
            json!({ "kind": "sourceDpi", "dpi": 216 })
        );

        let mut doc2 = Document::with_version("1.7");
        let im2 = add_image_xobject(&mut doc2, 600, 600, 8, false);
        let bytes2 = build_single_page_pdf(
            &mut doc2,
            "200 0 0 200 0 0 cm /Im0 Do",
            dictionary! { "Im0" => im2 },
            Vec::new(),
            Some(2.0),
        );
        assert_eq!(
            dpi_of(&bytes2, 1),
            json!({ "kind": "sourceDpi", "dpi": 108 })
        );

        // Non-unit UserUnit clamps tiny physical DPI to 1 (matching scalePdfSourceDpiForUserUnit).
        let mut doc_tiny = Document::with_version("1.7");
        let im_tiny = add_image_xobject(&mut doc_tiny, 10, 10, 8, false);
        let bytes_tiny = build_single_page_pdf(
            &mut doc_tiny,
            "720 0 0 720 0 0 cm /Im0 Do",
            dictionary! { "Im0" => im_tiny },
            Vec::new(),
            Some(10.0),
        );
        assert_eq!(
            dpi_of(&bytes_tiny, 1),
            json!({ "kind": "sourceDpi", "dpi": 1 })
        );
    }

    #[test]
    fn inline_image_dpi_is_measured() {
        let mut doc = Document::with_version("1.7");
        let content = "q 100 0 0 200 0 0 cm BI /W 200 /H 400 /CS /G /BPC 8 ID 0000 EI Q";
        let bytes = build_single_page_pdf(&mut doc, content, Dictionary::new(), Vec::new(), None);
        assert_eq!(
            dpi_of(&bytes, 1),
            json!({ "kind": "sourceDpi", "dpi": 144 })
        );
    }

    #[test]
    fn image_stream_payload_is_never_read_or_decoded() {
        // Embed a 128 KiB deliberately invalid JPEG payload with a recognizable marker;
        // read_source_dpi must return 144 without reading or decoding the image body.
        let mut payload = vec![0xA5u8; 128 * 1024];
        let sentinel = b"EVB_UNREAD_IMAGE_PAYLOAD_SENTINEL";
        payload[4096..4096 + sentinel.len()].copy_from_slice(sentinel);

        let mut doc = Document::with_version("1.7");
        let img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 200,
                "Height" => 400,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
                "Filter" => "DCTDecode",
            },
            payload,
        ));
        let bytes = build_single_page_pdf(
            &mut doc,
            "q 100 0 0 200 0 0 cm /Im0 Do Q",
            dictionary! { "Im0" => img },
            Vec::new(),
            None,
        );
        let sentinel_offset = bytes
            .windows(sentinel.len())
            .position(|window| window == sentinel)
            .expect("locate image payload sentinel") as u64;
        let source = RecordingSource::new(&bytes);
        let result = read_source_dpi(&source, bytes.len() as u64, 1)
            .expect("read_source_dpi without decode");
        assert_eq!(result, json!({ "kind": "sourceDpi", "dpi": 144 }));
        assert!(
            !source.overlaps(sentinel_offset, sentinel_offset + sentinel.len() as u64),
            "read_source_dpi must not read image sample bytes"
        );
    }

    #[test]
    fn real_repository_fixtures_and_error_paths() {
        // Image-free fixtures -> dpi: null.
        for fixture in ["electron/generated-text.pdf", "pdf-raster/clean160.pdf"] {
            let bytes = std::fs::read(fixture_path(fixture)).expect(fixture);
            assert_eq!(
                dpi_of(&bytes, 1),
                json!({ "kind": "sourceDpi", "dpi": null }),
                "fixture {fixture}"
            );
        }

        // Scanned / image fixtures -> exact physical DPI matching Poppler pdfimages -list.
        for (fixture, expected_dpi) in [
            ("electron/test-scanned.pdf", 72u64),
            ("electron/scans/reckendorf-1895-scan-1-page.pdf", 123u64),
            ("optimize-searchable-ccitt.pdf", 400u64),
            ("optimize-typeset-photo.pdf", 600u64),
            ("release/scan-cleanup-four-page-grayscale.pdf", 100u64),
            ("release/packaged-core-ocr-smoke.pdf", 144u64),
            ("pdf-raster/complex49.pdf", 21u64),
        ] {
            let bytes = std::fs::read(fixture_path(fixture)).expect(fixture);
            assert_eq!(
                dpi_of(&bytes, 1),
                json!({ "kind": "sourceDpi", "dpi": expected_dpi }),
                "fixture {fixture}"
            );
        }

        // Encrypted fixture -> Encrypted domain error.
        let text_bytes = std::fs::read(fixture_path("electron/generated-text.pdf"))
            .expect("read generated-text.pdf");
        let encrypted_bytes =
            std::fs::read(fixture_path("pdf-raster/encrypted.pdf")).expect("read encrypted.pdf");
        let err = read_source_dpi(encrypted_bytes.as_slice(), encrypted_bytes.len() as u64, 1)
            .expect_err("encrypted PDF must fail");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );

        // Out-of-range page numbers -> error.
        assert!(read_source_dpi(text_bytes.as_slice(), text_bytes.len() as u64, 0).is_err());
        assert!(read_source_dpi(text_bytes.as_slice(), text_bytes.len() as u64, 999).is_err());
    }

    /// The scan cleanup session this query used before it loaded only the
    /// requested page's branch, kept as the oracle for the branch read.
    fn session_source_dpi(bytes: &[u8], page_number: u32) -> crate::types::Result<Value> {
        let inspected = match crate::scan_cleanup_pdf::inspect_scan_cleanup_pdf_source(
            bytes,
            bytes.len() as u64,
            &[page_number],
        ) {
            Ok(inspected) => inspected,
            Err(error)
                if error
                    .downcast_ref::<NativeError>()
                    .is_some_and(|native| native.code == NativeErrorCode::TooLarge) =>
            {
                return Ok(unsupported());
            }
            Err(error) => return Err(error),
        };
        let response: Value = serde_json::from_slice(&inspected)?;
        let page = &response["pages"][0];
        if page["rasterInventoryComplete"] != json!(true) {
            return Ok(unsupported());
        }
        let uses = page["rasterUses"]
            .as_array()
            .expect("raster uses")
            .iter()
            .map(|row| SourceDpiRasterUse {
                kind: match row["kind"].as_str().expect("kind") {
                    "image" => "image",
                    "stencil" => "stencil",
                    "mask" => "mask",
                    "smask" => "smask",
                    other => panic!("unexpected raster use kind {other}"),
                },
                width_px: row["widthPx"].as_i64().expect("width"),
                height_px: row["heightPx"].as_i64().expect("height"),
                bits_per_component: row["bitsPerComponent"].as_i64().expect("bpc"),
                placement: serde_json::from_value(row["placement"].clone()).expect("placement"),
            })
            .collect::<Vec<_>>();
        let user_unit = page["userUnit"].as_f64().expect("user unit");
        Ok(json!({
            "kind": "sourceDpi",
            "dpi": resolve_page_source_dpi(&uses, user_unit),
        }))
    }

    #[test]
    fn branch_read_matches_the_full_tree_session_on_every_repository_fixture_page() {
        let mut compared = 0;
        for path in crate::pdf_source::repository_fixture_pdfs() {
            let bytes = std::fs::read(&path).expect("read fixture");
            let Ok(session) =
                crate::ScanCleanupSourceSession::open(bytes.as_slice(), bytes.len() as u64)
            else {
                continue;
            };
            for page_number in 1..=session.page_count().min(24) {
                let Ok(expected) = session_source_dpi(&bytes, page_number) else {
                    continue;
                };
                let actual = read_source_dpi(bytes.as_slice(), bytes.len() as u64, page_number)
                    .unwrap_or_else(|error| panic!("{path:?} page {page_number}: {error}"));
                assert_eq!(actual, expected, "{path:?} page {page_number}");
                compared += 1;
            }
        }
        assert!(compared >= 150, "compared only {compared} pages");
    }

    #[test]
    fn a_second_clipped_page_reads_the_index_of_the_file_no_second_time() {
        let mut doc = Document::with_version("1.7");
        let image = add_image_xobject(&mut doc, 365, 473, 8, false);
        let mut bytes = build_single_page_pdf(
            &mut doc,
            "q 72 72 72 72 re W n 612 0 0 792 0 0 cm /Im Do Q",
            dictionary! { "Im" => image },
            Vec::new(),
            None,
        );
        // Put the pointer to the index far away from every object.
        let pointer = bytes
            .windows(9)
            .rposition(|window| window == b"startxref")
            .unwrap();
        let pointer = bytes[pointer..].to_vec();
        bytes.extend(vec![b'\n'; 1 << 20]);
        bytes.extend(pointer);
        let len = bytes.len() as u64;
        // Without the last byte, which every reading looks at for a line end.
        let (tail, end) = (len - 9, len - 1);
        let source = RecordingSource::new(&bytes);
        let clipped = super::ClippedPageCoverage::new(&source, len);
        assert!(clipped.is_mixed(1).unwrap());
        assert!(source.overlaps(tail, end));
        source.reads.borrow_mut().clear();
        assert!(clipped.is_mixed(1).unwrap());
        assert!(!source.reads.borrow().is_empty());
        assert!(!source.overlaps(tail, end));
    }

    #[test]
    fn full_page_scan_pixels_matches_only_unclipped_axis_aligned_square_scans() {
        let view = crate::PdfRect {
            x1: 0.0,
            y1: 0.0,
            x2: 612.0,
            y2: 792.0,
        };
        let inspect = |bytes: &[u8], box_rect: crate::PdfRect| {
            let mut session =
                super::ViewerSourceSession::request(bytes, bytes.len() as u64).unwrap();
            super::page_export_dpi(&mut session, 1, box_rect)
                .unwrap()
                .unwrap()
                .full_page_scan_pixels
        };

        // Upright full-page scan + invisible OCR text keeps native pixels.
        let mut doc = Document::with_version("1.7");
        let im = add_image_xobject(&mut doc, 1700, 2200, 1, false);
        let upright = build_single_page_pdf(
            &mut doc,
            "q 612 0 0 792 0 0 cm /Im Do Q BT /F1 9 Tf 3 Tr 20 80 Td (OCR) Tj ET",
            dictionary! { "Im" => im },
            Vec::new(),
            None,
        );
        assert_eq!(inspect(&upright, view), Some((1700, 2200)));

        // Content-stream 90-degree rotated scan swaps PDF X/Y pixel counts.
        let mut rot_doc = Document::with_version("1.7");
        let rot_im = add_image_xobject(&mut rot_doc, 2200, 1700, 1, false);
        let rotated = build_single_page_pdf(
            &mut rot_doc,
            "q 0 792 -612 0 612 0 cm /Im Do Q",
            dictionary! { "Im" => rot_im },
            Vec::new(),
            None,
        );
        assert_eq!(inspect(&rotated, view), Some((1700, 2200)));

        // Cropped box (image larger than view), anisotropic fax scan, and visible overlay return None.
        let cropped_view = crate::PdfRect {
            x1: 50.0,
            y1: 50.0,
            x2: 550.0,
            y2: 750.0,
        };
        assert_eq!(inspect(&upright, cropped_view), None);

        let mut fax_doc = Document::with_version("1.7");
        let fax_im = add_image_xobject(&mut fax_doc, 1700, 850, 1, false);
        let fax = build_single_page_pdf(
            &mut fax_doc,
            "q 612 0 0 792 0 0 cm /Im Do Q",
            dictionary! { "Im" => fax_im },
            Vec::new(),
            None,
        );
        assert_eq!(inspect(&fax, view), None);

        let mut over_doc = Document::with_version("1.7");
        let over_im = add_image_xobject(&mut over_doc, 1700, 2200, 1, false);
        let overlaid = build_single_page_pdf(
            &mut over_doc,
            "q 612 0 0 792 0 0 cm /Im Do Q 0 0 1 rg 10 10 20 20 re f",
            dictionary! { "Im" => over_im },
            Vec::new(),
            None,
        );
        assert_eq!(inspect(&overlaid, view), None);
    }
}
