use super::*;
use serde::{ser::SerializeStruct, Serialize, Serializer};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageGeometry {
    pub(crate) media_box: PdfRect,
    pub(crate) crop_box: Option<PdfRect>,
    pub(crate) rotation: i64,
    pub(crate) user_unit: f64,
}

impl Serialize for PdfRect {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut rect = serializer.serialize_struct("PdfRect", 4)?;
        rect.serialize_field("x", &self.x1)?;
        rect.serialize_field("y", &self.y1)?;
        rect.serialize_field("width", &self.width())?;
        rect.serialize_field("height", &self.height())?;
        rect.end()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CropMargins {
    pub(crate) top: f64,
    pub(crate) bottom: f64,
    pub(crate) left: f64,
    pub(crate) right: f64,
    pub(crate) physical: bool,
}

impl CropMargins {
    fn crop_box(self, document: &impl PdfObjectSource, page_id: ObjectId) -> Result<PdfRect> {
        let media = resolve_inherited_box(document, page_id, b"MediaBox")?;
        let unit = if self.physical {
            resolve_page_user_unit(document, page_id)?
        } else {
            1.0
        };
        let rect = PdfRect {
            x1: media.x1 + self.left / unit,
            y1: media.y1 + self.bottom / unit,
            x2: media.x2 - self.right / unit,
            y2: media.y2 - self.top / unit,
        };
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return Err("Crop margins consume page".into());
        }
        Ok(rect)
    }
}

pub(crate) fn get_page_geometry(
    document: &impl PdfObjectSource,
    page_number: u32,
) -> Result<PageGeometry> {
    let page_resolver = PageTreeResolver::new(document)?;
    let page_id = page_resolver.page_id(document, page_number)?;
    let media_box = resolve_inherited_box(document, page_id, b"MediaBox")?;
    let crop_box = resolve_inherited_box(document, page_id, b"CropBox")
        .ok()
        .and_then(|crop_box| intersect_rect(crop_box, media_box))
        .filter(|crop_box| !pdf_rects_equal(*crop_box, media_box));

    Ok(PageGeometry {
        media_box,
        crop_box,
        rotation: resolve_page_rotation(document, page_id)?,
        user_unit: resolve_page_user_unit(document, page_id)?,
    })
}

pub(crate) fn write_page_geometry(
    input_path: &Path,
    page_number: u32,
    output: &mut impl Write,
) -> Result<()> {
    // A read appends nothing, so any terminal revision the index reads will
    // do; encryption is refused from the index, before any decryption.
    let (file, len) = open_source_file(input_path)?;
    let document = load_page_geometry_source(file, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let geometry = get_page_geometry(&document, page_number)?;
    serde_json::to_writer(output, &geometry)?;
    Ok(())
}

/// Reads one page's geometry by range from `bytes`, touching only the
/// cross-reference index and page-tree objects.
#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn get_page_geometry_from_source<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
) -> Result<PageGeometry> {
    let document = load_page_geometry_source(bytes, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    get_page_geometry(&document, page_number)
}

#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn crop_pages_to_source<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    margins: CropMargins,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    let (_, mut incremental, resolver) = SourcePdf::open_page_geometry_append_base(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let page_count = resolver.page_count();
    crop_pages_incremental(&mut incremental, pages, margins)?;
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    let revision = appended_revision_bytes(&mut incremental)?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);
    let written = write(&revision)?;
    validate_incremental_append_bytes(
        &written,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;
    validate_crop_revision_postconditions(
        &incremental,
        pages,
        CropRevisionExpectation::Margins(margins),
    )?;
    Ok(page_count)
}

#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn remove_crop_from_pages_to_source<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    let (_, mut incremental, resolver) = SourcePdf::open_page_geometry_append_base(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let page_count = resolver.page_count();
    remove_crop_from_pages_incremental(&mut incremental, pages)?;
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    let revision = appended_revision_bytes(&mut incremental)?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);
    let written = write(&revision)?;
    validate_incremental_append_bytes(
        &written,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;
    validate_crop_revision_postconditions(
        &incremental,
        pages,
        CropRevisionExpectation::RestoreMediaBox,
    )?;
    Ok(page_count)
}

pub(crate) fn write_crop_pages_path(
    input_path: &Path,
    output_path: &Path,
    pages: &[u32],
    margins: CropMargins,
) -> Result<()> {
    let (mut incremental, _) = SourcePdf::open_page_geometry_append_base_path(input_path)?;

    crop_pages_incremental(&mut incremental, pages, margins)?;
    append_incremental_page_revision(
        input_path,
        output_path,
        &mut incremental,
        pages,
        CropRevisionExpectation::Margins(margins),
    )
}

pub(crate) fn write_remove_crop_pages_path(
    input_path: &Path,
    output_path: &Path,
    pages: &[u32],
) -> Result<()> {
    let (mut incremental, _) = SourcePdf::open_page_geometry_append_base_path(input_path)?;

    remove_crop_from_pages_incremental(&mut incremental, pages)?;
    append_incremental_page_revision(
        input_path,
        output_path,
        &mut incremental,
        pages,
        CropRevisionExpectation::RestoreMediaBox,
    )
}

#[derive(Clone, Copy)]
pub(crate) enum CropRevisionExpectation {
    Margins(CropMargins),
    RestoreMediaBox,
}

pub(crate) fn append_incremental_page_revision(
    input_path: &Path,
    output_path: &Path,
    incremental: &mut IncrementalDocument,
    pages: &[u32],
    expectation: CropRevisionExpectation,
) -> Result<()> {
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    with_staged_incremental_output(input_path, output_path, |staged_output_path| {
        assert_append_output_length(staged_output_path, incremental.previous_len())?;
        let revision_bytes = build_incremental_revision(incremental)?;
        let expected_object_ids = collect_incremental_append_object_ids(incremental);
        write_incremental_revision(
            staged_output_path,
            incremental,
            &revision_bytes,
            &expected_object_ids,
        )?;
        validate_crop_revision_postconditions(incremental, pages, expectation)
    })
}

pub(crate) fn validate_page_crop_box_postcondition(
    document: &impl PdfObjectSource,
    page_number: u32,
    page_id: ObjectId,
    expectation: CropRevisionExpectation,
) -> Result<()> {
    let expected_crop_box = match expectation {
        CropRevisionExpectation::Margins(margins) => margins.crop_box(document, page_id)?,
        CropRevisionExpectation::RestoreMediaBox => {
            resolve_inherited_box(document, page_id, b"MediaBox")?
        }
    };
    let actual_crop_box = resolve_inherited_box(document, page_id, b"CropBox")?;
    // Compare in the PDF number representation used by the writer. Real
    // coordinates are stored as f32, while the margin arithmetic uses f64.
    // Exact comparison against the unencoded result rejects ordinary crops.
    for (actual, expected) in [
        (actual_crop_box.x1, expected_crop_box.x1),
        (actual_crop_box.y1, expected_crop_box.y1),
        (actual_crop_box.x2, expected_crop_box.x2),
        (actual_crop_box.y2, expected_crop_box.y2),
    ] {
        if actual != object_to_f64(&number_object(expected))? {
            return Err(format!("Crop postcondition failed for page {page_number}").into());
        }
    }
    Ok(())
}

fn validate_crop_revision_postconditions(
    incremental: &IncrementalDocument,
    pages: &[u32],
    expectation: CropRevisionExpectation,
) -> Result<()> {
    let revision = incremental;
    let page_resolver = PageTreeResolver::new(revision)?;

    for &page_number in pages {
        let page_id = page_resolver.page_id(revision, page_number)?;
        validate_page_crop_box_postcondition(revision, page_number, page_id, expectation)?;
    }

    Ok(())
}

pub(crate) fn normalize_page_rotation(value: i64) -> i64 {
    match value.rem_euclid(360) {
        rotation @ (90 | 180 | 270) => rotation,
        _ => 0,
    }
}

fn normalize_page_rotation_real(value: f32) -> i64 {
    let value = f64::from(value);
    if !value.is_finite() || value.fract() != 0.0 {
        return 0;
    }
    // Compute the remainder before narrowing so finite integral reals outside
    // `i64` cannot saturate into a bogus quarter turn.
    normalize_page_rotation(value.rem_euclid(360.0) as i64)
}

pub(crate) fn resolve_page_rotation(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Result<i64> {
    let Some(rotate) = resolve_inherited_object(document, page_id, b"Rotate")? else {
        return Ok(0);
    };
    Ok(match document.resolved(rotate)? {
        Object::Integer(value) => normalize_page_rotation(*value),
        Object::Real(value) => normalize_page_rotation_real(*value),
        _ => 0,
    })
}

/// Finds a page by number: among the pages a page-local load located (that
/// load holds no other page-tree nodes), otherwise by walking the loaded page
/// tree.
pub(crate) enum PageLookup<'a> {
    Located(&'a LocatedPages),
    Tree(PageTreeResolver),
}

impl<'a> PageLookup<'a> {
    pub(crate) fn new(
        document: &impl PdfObjectSource,
        located_pages: Option<&'a LocatedPages>,
    ) -> Result<Self> {
        Ok(match located_pages {
            Some(located) => Self::Located(located),
            None => Self::Tree(PageTreeResolver::new(document)?),
        })
    }

    pub(crate) fn page_id(
        &self,
        document: &impl PdfObjectSource,
        page_number: u32,
    ) -> Result<ObjectId> {
        match self {
            Self::Located(located) => page_number
                .checked_sub(1)
                .and_then(|index| located.ids.get(&index))
                .copied()
                .ok_or_else(|| {
                    format!(
                        "Page {page_number} was not located in the document page range 1-{}",
                        located.count
                    )
                    .into()
                }),
            Self::Tree(resolver) => resolver.page_id(document, page_number),
        }
    }

    /// The page count the page tree declares.
    pub(crate) fn page_count(&self) -> u32 {
        match self {
            Self::Located(located) => located.count,
            Self::Tree(resolver) => resolver.page_count(),
        }
    }
}

/// Rotate pages by quarter turns. Only the selected leaf page dictionaries are
/// rewritten; an inherited `/Pages` rotation is made explicit on the leaf so
/// the resulting effective value is stable and normalized.
pub(crate) fn rotate_pages(
    document: &mut impl PdfObjectStore,
    rotations: &[PageRotationMutation],
) -> Result<()> {
    let pages = PageLookup::new(document, document.located_pages())?;
    let mut targets = Vec::with_capacity(rotations.len());
    for rotation in rotations {
        let page_number = rotation
            .page_index
            .checked_add(1)
            .ok_or("Page rotation index is outside the supported range")?;
        let page_id = pages.page_id(document, page_number)?;
        let current = resolve_page_rotation(document, page_id)?;
        targets.push((
            page_id,
            normalize_page_rotation(current.saturating_add(rotation.angle)),
        ));
    }
    for (page_id, rotation) in targets {
        let needs_letter = matches!(
            media_box_uses_letter_fallback(document, page_id, None),
            Ok(true)
        );
        let page = document.dictionary_mut(page_id)?;
        if needs_letter {
            page.set("MediaBox", us_letter_media_box_object());
        }
        page.set("Rotate", Object::Integer(rotation));
    }
    Ok(())
}

/// Applies page crops to a full or incremental document, preflighting every
/// selected page before mutating any page dictionary.
pub(crate) fn apply_page_crops(
    document: &mut impl PdfObjectStore,
    crops: &[PageCropMutation],
) -> Result<()> {
    for crop in crops {
        validate_crop_margins(crop.margins())?;
    }
    let pages = PageLookup::new(document, document.located_pages())?;
    let mut preflighted = Vec::new();
    preflighted
        .try_reserve_exact(crops.len())
        .map_err(|_| "Too many pages selected for crop")?;
    for crop in crops {
        let page_number = crop
            .page_index
            .checked_add(1)
            .ok_or("Page crop index is outside the supported range")?;
        let page_id = pages.page_id(document, page_number)?;
        let needs_letter = media_box_uses_letter_fallback(document, page_id, None)
            .map_err(|error| format!("{error} {page_number}"))?;
        let crop_box = crop
            .margins()
            .crop_box(document, page_id)
            .map_err(|error| format!("{error} {page_number}"))?;
        preflighted.push((page_id, crop_box, needs_letter));
    }
    for (page_id, crop_box, needs_letter) in preflighted {
        let page = document.dictionary_mut(page_id)?;
        if needs_letter {
            page.set("MediaBox", us_letter_media_box_object());
        }
        set_page_crop_box_on_dictionary(page, crop_box);
    }
    Ok(())
}

/// Restores `/CropBox` to each selected page's effective `/MediaBox`,
/// preflighting every selected page before mutating any page dictionary.
pub(crate) fn apply_page_crop_removals(
    document: &mut impl PdfObjectStore,
    page_indices: &[u32],
) -> Result<()> {
    let pages = PageLookup::new(document, document.located_pages())?;
    let mut preflighted = Vec::new();
    preflighted
        .try_reserve_exact(page_indices.len())
        .map_err(|_| "Too many pages selected for crop removal")?;
    for &page_index in page_indices {
        let page_number = page_index
            .checked_add(1)
            .ok_or("Page crop removal index is outside the supported range")?;
        let page_id = pages.page_id(document, page_number)?;
        let needs_letter = media_box_uses_letter_fallback(document, page_id, None)?;
        let media_box = resolve_inherited_box(document, page_id, b"MediaBox")?;
        preflighted.push((page_id, media_box, needs_letter));
    }
    for (page_id, media_box, needs_letter) in preflighted {
        let page = document.dictionary_mut(page_id)?;
        if needs_letter {
            page.set("MediaBox", us_letter_media_box_object());
        }
        set_page_crop_box_on_dictionary(page, media_box);
    }
    Ok(())
}

/// Resolve the page's direct `/UserUnit` value.
///
/// PDF.js reads this entry from the leaf page dictionary. It is not an
/// inheritable page-tree attribute, and malformed values have the PDF.js
/// default of one user-space unit. Keep this helper beside rotation so every
/// native page-geometry operation applies the same rule.
pub(crate) fn resolve_page_user_unit(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Result<f64> {
    let dict = document.dictionary(page_id)?;
    let Some(object) = dict.get(b"UserUnit").ok() else {
        return Ok(1.0);
    };
    // A reference that does not resolve is malformed too.
    let Ok(resolved) = document.resolved(object) else {
        return Ok(1.0);
    };
    let value = match resolved {
        Object::Integer(value) => *value as f64,
        Object::Real(value) => f64::from(*value),
        _ => return Ok(1.0),
    };
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Ok(1.0)
    }
}

pub(crate) fn intersect_rect(left: PdfRect, right: PdfRect) -> Option<PdfRect> {
    let rect = PdfRect {
        x1: left.x1.max(right.x1),
        y1: left.y1.max(right.y1),
        x2: left.x2.min(right.x2),
        y2: left.y2.min(right.y2),
    };
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }
    Some(rect)
}

pub(crate) fn pdf_rects_equal(left: PdfRect, right: PdfRect) -> bool {
    left.x1 == right.x1 && left.y1 == right.y1 && left.x2 == right.x2 && left.y2 == right.y2
}

pub(crate) fn resolve_page_view(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Result<PdfRect> {
    let media_box = resolve_inherited_box(document, page_id, b"MediaBox")?;
    match resolve_inherited_box(document, page_id, b"CropBox") {
        Ok(crop_box) => Ok(intersect_rect(crop_box, media_box).unwrap_or(media_box)),
        Err(_) => Ok(media_box),
    }
}

pub(crate) fn pdf_point_from_marker_point(
    marker_x: f64,
    marker_y: f64,
    page_view: PdfRect,
    page_rotation: i64,
) -> (f64, f64) {
    let mut norm_x = marker_x;
    let mut norm_y = 1.0 - marker_y;

    match page_rotation {
        90 => {
            norm_x = marker_y;
            norm_y = marker_x;
        }
        180 => {
            norm_x = 1.0 - marker_x;
            norm_y = marker_y;
        }
        270 => {
            norm_x = 1.0 - marker_y;
            norm_y = 1.0 - marker_x;
        }
        _ => {}
    }

    (
        page_view.x1 + norm_x * page_view.width(),
        page_view.y1 + norm_y * page_view.height(),
    )
}

pub(crate) fn marker_rect_to_pdf_rect(
    marker_rect: MarkerRect,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<PdfRect> {
    validate_marker_rect(marker_rect)?;
    marker_rect_to_pdf_rect_unbounded(marker_rect, page_view, page_rotation)
}

/// Canonical rotated annotations retain their unrotated rectangle. Its
/// bounds may extend outside the page while all painted corners fit inside.
pub(crate) fn marker_rect_to_pdf_rect_unbounded(
    marker_rect: MarkerRect,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<PdfRect> {
    if ![
        marker_rect.left,
        marker_rect.top,
        marker_rect.width,
        marker_rect.height,
    ]
    .iter()
    .all(|value| value.is_finite())
        || marker_rect.width <= 0.0
        || marker_rect.height <= 0.0
    {
        return Err("Invalid annotation rectangle".into());
    }
    let marker_right = marker_rect.left + marker_rect.width;
    let marker_bottom = marker_rect.top + marker_rect.height;
    let points = [
        pdf_point_from_marker_point(marker_rect.left, marker_rect.top, page_view, page_rotation),
        pdf_point_from_marker_point(marker_right, marker_rect.top, page_view, page_rotation),
        pdf_point_from_marker_point(marker_rect.left, marker_bottom, page_view, page_rotation),
        pdf_point_from_marker_point(marker_right, marker_bottom, page_view, page_rotation),
    ];
    let min_x = points
        .iter()
        .map(|point| point.0)
        .fold(f64::INFINITY, f64::min);
    let min_y = points
        .iter()
        .map(|point| point.1)
        .fold(f64::INFINITY, f64::min);
    let max_x = points
        .iter()
        .map(|point| point.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let max_y = points
        .iter()
        .map(|point| point.1)
        .fold(f64::NEG_INFINITY, f64::max);
    parse_rect(&Object::Array(vec![
        number_object(min_x),
        number_object(min_y),
        number_object(max_x),
        number_object(max_y),
    ]))
}

/// Convert a PDF-space annotation rectangle back into the normalized marker
/// coordinates used by the renderer and mutation protocol. Keep this beside
/// `marker_rect_to_pdf_rect` so parse and write cannot quietly choose different
/// rotation conventions.
pub(crate) fn pdf_rect_to_marker_rect(
    rect: PdfRect,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<MarkerRect> {
    let marker_rect = pdf_rect_to_marker_rect_unbounded(rect, page_view, page_rotation)?;
    validate_marker_rect(marker_rect)?;
    Ok(marker_rect)
}

/// Read a note icon's marker. A note on a split seam can overhang its output
/// page, so move its anchor back inside the page as `text_note_pdf_rect` does
/// for an edge click. Only a note whose centre lies on the page belongs to it,
/// the rule the split uses to place notes; the strict
/// `pdf_rect_to_marker_rect` still governs every other annotation.
pub(crate) fn pdf_rect_to_note_marker_rect(
    rect: PdfRect,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<MarkerRect> {
    let mut marker_rect = pdf_rect_to_marker_rect_unbounded(rect, page_view, page_rotation)?;
    let (x, y) = ((rect.x1 + rect.x2) / 2.0, (rect.y1 + rect.y2) / 2.0);
    if (page_view.x1..page_view.x2).contains(&x) && (page_view.y1..page_view.y2).contains(&y) {
        marker_rect.left = marker_rect.left.min(1.0 - marker_rect.width).max(0.0);
        marker_rect.top = marker_rect.top.min(1.0 - marker_rect.height).max(0.0);
    }
    validate_marker_rect(marker_rect)?;
    Ok(marker_rect)
}

pub(crate) fn pdf_rect_to_marker_rect_unbounded(
    rect: PdfRect,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<MarkerRect> {
    if !rect.x1.is_finite()
        || !rect.y1.is_finite()
        || !rect.x2.is_finite()
        || !rect.y2.is_finite()
        || rect.width() <= 0.0
        || rect.height() <= 0.0
        || !page_view.width().is_finite()
        || !page_view.height().is_finite()
        || page_view.width() <= 0.0
        || page_view.height() <= 0.0
    {
        return Err("Invalid PDF rectangle or page view".into());
    }

    let (left, top, width, height) = match normalize_page_rotation(page_rotation) {
        90 => (
            (rect.y1 - page_view.y1) / page_view.height(),
            (rect.x1 - page_view.x1) / page_view.width(),
            rect.height() / page_view.height(),
            rect.width() / page_view.width(),
        ),
        180 => (
            1.0 - (rect.x2 - page_view.x1) / page_view.width(),
            (rect.y1 - page_view.y1) / page_view.height(),
            rect.width() / page_view.width(),
            rect.height() / page_view.height(),
        ),
        270 => (
            1.0 - (rect.y2 - page_view.y1) / page_view.height(),
            1.0 - (rect.x2 - page_view.x1) / page_view.width(),
            rect.height() / page_view.height(),
            rect.width() / page_view.width(),
        ),
        _ => (
            (rect.x1 - page_view.x1) / page_view.width(),
            1.0 - (rect.y2 - page_view.y1) / page_view.height(),
            rect.width() / page_view.width(),
            rect.height() / page_view.height(),
        ),
    };

    let marker_rect = MarkerRect {
        left,
        top,
        width,
        height,
    };
    Ok(marker_rect)
}

pub(crate) fn crop_pages_incremental(
    incremental: &mut IncrementalDocument,
    pages: &[u32],
    margins: CropMargins,
) -> Result<()> {
    validate_crop_margins(margins)?;
    let selected_pages = resolve_selected_page_ids(incremental.get_prev_documents(), pages)?;
    let mut preflighted_pages = Vec::new();
    preflighted_pages
        .try_reserve_exact(selected_pages.len())
        .map_err(|_| "Too many pages selected for crop")?;
    for (page_number, page_id) in selected_pages {
        let prev = incremental.get_prev_documents();
        let needs_letter = media_box_uses_letter_fallback(prev, page_id, None)
            .map_err(|error| format!("{error} {page_number}"))?;
        preflighted_pages.push((
            page_id,
            margins
                .crop_box(prev, page_id)
                .map_err(|error| format!("{error} {page_number}"))?,
            needs_letter,
        ));
    }

    for (page_id, crop_box, needs_letter) in preflighted_pages {
        incremental.opt_clone_object_to_new_document(page_id)?;
        let page = incremental.new_document.get_dictionary_mut(page_id)?;
        if needs_letter {
            page.set("MediaBox", us_letter_media_box_object());
        }
        set_page_crop_box_on_dictionary(page, crop_box);
    }
    Ok(())
}

pub(crate) fn validate_crop_margins(margins: CropMargins) -> Result<()> {
    for (label, value) in [
        ("top", margins.top),
        ("bottom", margins.bottom),
        ("left", margins.left),
        ("right", margins.right),
    ] {
        if !value.is_finite() || value < 0.0 {
            return Err(format!("Invalid {label} crop margin").into());
        }
    }
    Ok(())
}

pub(crate) fn remove_crop_from_pages_incremental(
    incremental: &mut IncrementalDocument,
    pages: &[u32],
) -> Result<()> {
    let selected_pages = resolve_selected_page_ids(incremental.get_prev_documents(), pages)?;
    let mut preflighted_pages = Vec::new();
    preflighted_pages
        .try_reserve_exact(selected_pages.len())
        .map_err(|_| "Too many pages selected for crop removal")?;
    for (page_number, page_id) in selected_pages {
        let prev = incremental.get_prev_documents();
        let needs_letter = media_box_uses_letter_fallback(prev, page_id, None)?;
        let media_box = resolve_inherited_box(prev, page_id, b"MediaBox")?;
        preflighted_pages.push((page_number, page_id, media_box, needs_letter));
    }

    for (_page_number, page_id, media_box, needs_letter) in preflighted_pages {
        incremental.opt_clone_object_to_new_document(page_id)?;
        let page = incremental.new_document.get_dictionary_mut(page_id)?;
        if needs_letter {
            page.set("MediaBox", us_letter_media_box_object());
        }
        set_page_crop_box_on_dictionary(page, media_box);
    }
    Ok(())
}

fn resolve_selected_page_ids(
    document: &impl PdfObjectSource,
    pages: &[u32],
) -> Result<Vec<(u32, ObjectId)>> {
    let mut selected = Vec::new();
    selected
        .try_reserve_exact(pages.len())
        .map_err(|_| "Too many pages selected for crop")?;
    if pages.is_empty() {
        return Ok(selected);
    }

    let page_resolver = PageTreeResolver::new(document)?;
    for &page_number in pages {
        let page_id = page_resolver.page_id(document, page_number)?;
        selected.push((page_number, page_id));
    }
    Ok(selected)
}

pub(crate) fn resolve_page_id(
    page_map: &std::collections::BTreeMap<u32, ObjectId>,
    page_number: u32,
) -> Result<ObjectId> {
    page_map.get(&page_number).copied().ok_or_else(|| {
        format!(
            "Page {page_number} is outside the document page range 1-{}",
            page_map.len()
        )
        .into()
    })
}

/// The page properties a page takes from its ancestors when it lacks them.
pub(crate) const INHERITABLE_PAGE_KEYS: [&[u8]; 4] =
    [b"MediaBox", b"CropBox", b"Resources", b"Rotate"];

/// Reader default (US Letter, 8.5 x 11 in) when a page has no usable `/MediaBox`.
pub(crate) const US_LETTER_MEDIA_BOX: PdfRect = PdfRect {
    x1: 0.0,
    y1: 0.0,
    x2: 612.0,
    y2: 792.0,
};

const INHERITANCE_DEREF_LIMIT: usize = 128;
const INHERITANCE_TREE_DEPTH_LIMIT: usize = 256;
const ISO_32000_ANNEX_C_COORD_LIMIT: f32 = 14_400.0;

pub(crate) fn us_letter_media_box_object() -> Object {
    Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])
}

/// Whether an inheritable entry is set: absent, `null`, or a dangling indirect
/// reference counts as not set; an explicit empty dictionary `<< >>` or any
/// other non-null value counts as set and shadows ancestors.
fn inherited_entry_is_set<'a>(
    document: &'a impl PdfObjectSource,
    mut value: &'a Object,
) -> Result<bool> {
    for _ in 0..INHERITANCE_DEREF_LIMIT {
        match value {
            Object::Null => return Ok(false),
            Object::Reference(id) => match document.stored_object(*id) {
                Some(target) => value = target,
                None => return Ok(false),
            },
            _ => return Ok(true),
        }
    }
    Err("PDF reference chain exceeded the dereference limit".into())
}

fn dict_has_inheritable_value(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    key: &[u8],
) -> Result<bool> {
    let Ok(value) = dict.get(key) else {
        return Ok(false);
    };
    inherited_entry_is_set(document, value)
}

fn optional_dictionary(
    document: &impl PdfObjectSource,
    mut object_id: ObjectId,
) -> Result<Option<&Dictionary>> {
    for _ in 0..INHERITANCE_DEREF_LIMIT {
        let Some(object) = document.stored_object(object_id) else {
            return Ok(None);
        };
        match object {
            Object::Null => return Ok(None),
            Object::Reference(next_id) => object_id = *next_id,
            Object::Dictionary(dict) => return Ok(Some(dict)),
            _ => {
                return Err(format!(
                    "PDF object {}R{} is not a dictionary",
                    object_id.0, object_id.1
                )
                .into());
            }
        }
    }
    Err("PDF reference chain exceeded the dereference limit".into())
}

fn catalog_root_pages_id(document: &impl PdfObjectSource) -> Option<ObjectId> {
    let catalog = document.dictionary(document.root_id().ok()?).ok()?;
    let pages_id = catalog.get(b"Pages").ok()?.as_reference().ok()?;
    let pages = document.dictionary(pages_id).ok()?;
    (pages.get(b"Type").and_then(Object::as_name).ok() == Some(b"Pages") || pages.has(b"Kids"))
        .then_some(pages_id)
}

fn parent_kids_plausibly_contains(
    document: &impl PdfObjectSource,
    parent_dict: &Dictionary,
    child_id: ObjectId,
) -> bool {
    let Ok(kids_obj) = parent_dict.get(b"Kids") else {
        return false;
    };
    let Ok(Object::Array(kids)) = document.resolved(kids_obj) else {
        return false;
    };
    if kids.len() > 64 {
        return true;
    }
    kids.iter()
        .any(|kid| kid.as_reference().ok() == Some(child_id))
}

fn find_page_ancestors_in_tree(
    document: &impl PdfObjectSource,
    root_id: ObjectId,
    target_page_id: ObjectId,
) -> Option<Vec<ObjectId>> {
    fn visit(
        document: &impl PdfObjectSource,
        node_id: ObjectId,
        target_page_id: ObjectId,
        visited: &mut HashSet<ObjectId>,
        ancestors: &mut Vec<ObjectId>,
        depth: usize,
    ) -> bool {
        if depth >= INHERITANCE_TREE_DEPTH_LIMIT || !visited.insert(node_id) {
            return false;
        }
        let Ok(Some(dict)) = optional_dictionary(document, node_id) else {
            return false;
        };
        let Ok(kids_obj) = dict.get(b"Kids") else {
            return false;
        };
        let Ok(Object::Array(kids)) = document.resolved(kids_obj) else {
            return false;
        };
        ancestors.push(node_id);
        for kid in kids {
            let Ok(kid_id) = kid.as_reference() else {
                continue;
            };
            if kid_id == target_page_id {
                return true;
            }
            if let Ok(Some(kid_dict)) = optional_dictionary(document, kid_id) {
                if kid_dict.has(b"Kids")
                    && visit(
                        document,
                        kid_id,
                        target_page_id,
                        visited,
                        ancestors,
                        depth + 1,
                    )
                {
                    return true;
                }
            }
        }
        ancestors.pop();
        false
    }

    let mut visited = HashSet::new();
    let mut ancestors = Vec::new();
    visit(
        document,
        root_id,
        target_page_id,
        &mut visited,
        &mut ancestors,
        0,
    )
    .then_some(ancestors)
}

/// The value a page sets for an inheritable key, or its nearest ancestor's.
pub(crate) fn resolve_inherited_object<'a>(
    document: &'a impl PdfObjectSource,
    page_id: ObjectId,
    key: &[u8],
) -> Result<Option<&'a Object>> {
    resolve_inherited_object_with_ancestors(document, page_id, key, None)
}

/// The value a page sets for an inheritable key, using `ancestors` when the
/// caller recorded them while walking `/Kids`.
pub(crate) fn resolve_inherited_object_with_ancestors<'a>(
    document: &'a impl PdfObjectSource,
    page_id: ObjectId,
    key: &[u8],
    ancestors: Option<&[ObjectId]>,
) -> Result<Option<&'a Object>> {
    inherited_owner(document, page_id, key, ancestors)?
        .map(|owner| Ok(document.dictionary(owner)?.get(key)?))
        .transpose()
}

/// The page, or its nearest ancestor, that sets an inheritable key.
///
/// When `ancestors` is provided (root-to-parent order from walking `/Kids`),
/// inheritance walks that stack without consulting `/Parent`. Otherwise it
/// prefers the traversed `/Kids` path when `/Parent` is missing or disagrees
/// with the catalog page tree, falling back to `/Parent` alone when no page
/// tree context exists.
pub(crate) fn inherited_owner(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    key: &[u8],
    ancestors: Option<&[ObjectId]>,
) -> Result<Option<ObjectId>> {
    let page_dict = document.dictionary(page_id)?;
    if dict_has_inheritable_value(document, page_dict, key)? {
        return Ok(Some(page_id));
    }

    if let Some(ancestors) = ancestors {
        let mut seen = HashSet::new();
        seen.insert(page_id);
        for &ancestor_id in ancestors.iter().rev() {
            if !seen.insert(ancestor_id) {
                return Err(format!(
                    "Page tree cycle while resolving {}",
                    String::from_utf8_lossy(key)
                )
                .into());
            }
            let dict = document.dictionary(ancestor_id)?;
            if dict_has_inheritable_value(document, dict, key)? {
                return Ok(Some(ancestor_id));
            }
        }
        return Ok(None);
    }

    let root_pages_id = catalog_root_pages_id(document);
    let mut current_child = page_id;
    let mut current_parent = page_dict.get(b"Parent").and_then(Object::as_reference).ok();
    let mut seen = HashSet::new();
    seen.insert(page_id);
    let mut parent_chain = Vec::new();
    let mut parent_cycle = false;
    let mut parent_error: Option<Box<dyn Error>> = None;
    let mut parent_matches_tree = true;

    while let Some(parent_id) = current_parent {
        if !seen.insert(parent_id) {
            parent_cycle = true;
            parent_matches_tree = false;
            break;
        }
        let parent_dict = match optional_dictionary(document, parent_id) {
            Ok(Some(dict)) => dict,
            Ok(None) => {
                parent_matches_tree = false;
                break;
            }
            Err(error) => {
                parent_error = Some(error);
                parent_matches_tree = false;
                break;
            }
        };
        if root_pages_id.is_some()
            && !parent_kids_plausibly_contains(document, parent_dict, current_child)
        {
            parent_matches_tree = false;
            break;
        }
        parent_chain.push(parent_id);
        current_child = parent_id;
        current_parent = parent_dict
            .get(b"Parent")
            .and_then(Object::as_reference)
            .ok();
    }

    if let Some(root_id) = root_pages_id {
        if parent_matches_tree && parent_chain.last() == Some(&root_id) {
            for ancestor_id in parent_chain {
                let dict = document.dictionary(ancestor_id)?;
                if dict_has_inheritable_value(document, dict, key)? {
                    return Ok(Some(ancestor_id));
                }
            }
            return Ok(None);
        }
        if let Some(tree_ancestors) = find_page_ancestors_in_tree(document, root_id, page_id) {
            return inherited_owner(document, page_id, key, Some(&tree_ancestors));
        }
    }

    if parent_cycle {
        return Err(format!(
            "Page tree cycle while resolving {}",
            String::from_utf8_lossy(key)
        )
        .into());
    }
    if let Some(error) = parent_error {
        return Err(error);
    }
    for ancestor_id in parent_chain {
        let dict = document.dictionary(ancestor_id)?;
        if dict_has_inheritable_value(document, dict, key)? {
            return Ok(Some(ancestor_id));
        }
    }
    Ok(None)
}

/// Checks whether a normalized 4-number box collapsed to zero width or height
/// only because of `f32` (or `f64` for large `i64`) precision loss (L-24).
fn box_collapsed_by_precision(document: &impl PdfObjectSource, values: &[Object]) -> Result<bool> {
    let resolved = [
        document.resolved(&values[0])?,
        document.resolved(&values[1])?,
        document.resolved(&values[2])?,
        document.resolved(&values[3])?,
    ];
    let numbers = [
        object_to_f64(resolved[0])?,
        object_to_f64(resolved[1])?,
        object_to_f64(resolved[2])?,
        object_to_f64(resolved[3])?,
    ];
    let axis_collapsed_by_precision = |a: &Object, b: &Object, av: f64, bv: f64| -> bool {
        if av != bv {
            return false;
        }
        match (a, b) {
            (Object::Integer(x), Object::Integer(y)) => x != y,
            (Object::Real(r), _) | (_, Object::Real(r)) => r.abs() > ISO_32000_ANNEX_C_COORD_LIMIT,
            _ => false,
        }
    };
    Ok(
        axis_collapsed_by_precision(resolved[0], resolved[2], numbers[0], numbers[2])
            || axis_collapsed_by_precision(resolved[1], resolved[3], numbers[1], numbers[3]),
    )
}

/// Whether a page's effective `/MediaBox` is absent or non-positive and needs
/// the US Letter `[0 0 612 792]` fallback on write. Malformed or
/// precision-collapsed boxes still return an error.
pub(crate) fn media_box_uses_letter_fallback(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    ancestors: Option<&[ObjectId]>,
) -> Result<bool> {
    let Some(object) =
        resolve_inherited_object_with_ancestors(document, page_id, b"MediaBox", ancestors)?
    else {
        return Ok(true);
    };
    if read_normalized_rect(document, object)?.is_some() {
        return Ok(false);
    }
    let values = document.resolved(object)?.as_array()?;
    if values.len() == 4 && !box_collapsed_by_precision(document, values)? {
        return Ok(true);
    }
    Err("Invalid PDF rectangle dimensions".into())
}

/// Materializes one inheritable page key onto `page` through `inherited_owner`,
/// writing US Letter for absent/non-positive `/MediaBox` and an empty
/// dictionary for absent `/Resources` so written pages satisfy strict checks.
pub(crate) fn materialize_inherited_page_property(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    page: &mut Dictionary,
    key: &[u8],
    ancestors: Option<&[ObjectId]>,
) -> Result<()> {
    if key == b"MediaBox" && media_box_uses_letter_fallback(document, page_id, ancestors)? {
        page.set("MediaBox", us_letter_media_box_object());
        return Ok(());
    }
    match resolve_inherited_object_with_ancestors(document, page_id, key, ancestors)? {
        Some(object) => {
            page.set(key.to_vec(), object.clone());
        }
        None => {
            page.remove(key);
            if key == b"Resources" {
                page.set("Resources", Dictionary::new());
            }
        }
    }
    Ok(())
}

/// Materializes every inheritable page key onto `page` through `inherited_owner`.
pub(crate) fn materialize_inherited_page_properties(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    page: &mut Dictionary,
    ancestors: Option<&[ObjectId]>,
) -> Result<()> {
    for key in INHERITABLE_PAGE_KEYS {
        materialize_inherited_page_property(document, page_id, page, key, ancestors)?;
    }
    Ok(())
}

pub(crate) fn resolve_inherited_box(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    key: &[u8],
) -> Result<PdfRect> {
    let Some(object) = resolve_inherited_object(document, page_id, key)? else {
        if key == b"MediaBox" {
            return Ok(US_LETTER_MEDIA_BOX);
        }
        return Err(format!("Missing inherited {}", String::from_utf8_lossy(key)).into());
    };
    if let Some(rect) = read_normalized_rect(document, object)? {
        return Ok(rect);
    }
    if key == b"MediaBox" {
        let values = document.resolved(object)?.as_array()?;
        if values.len() == 4 && !box_collapsed_by_precision(document, values)? {
            return Ok(US_LETTER_MEDIA_BOX);
        }
    }
    Err("Invalid PDF rectangle dimensions".into())
}

pub(crate) fn parse_rect(object: &Object) -> Result<PdfRect> {
    let values = object.as_array()?;
    if values.len() != 4 {
        return Err("PDF rectangle must contain 4 values".into());
    }

    let rect = PdfRect {
        x1: object_to_f64(&values[0])?,
        y1: object_to_f64(&values[1])?,
        x2: object_to_f64(&values[2])?,
        y2: object_to_f64(&values[3])?,
    };
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return Err("Invalid PDF rectangle dimensions".into());
    }
    Ok(rect)
}

pub(crate) fn object_to_f64(object: &Object) -> Result<f64> {
    let value = match object {
        Object::Integer(value) => *value as f64,
        Object::Real(value) => f64::from(*value),
        _ => f64::from(object.as_float()?),
    };
    if !value.is_finite() {
        return Err("PDF rectangle contains a non-finite value".into());
    }
    Ok(value)
}

pub(crate) fn set_page_crop_box_on_dictionary(page: &mut Dictionary, rect: PdfRect) {
    page.set(
        "CropBox",
        Object::Array(vec![
            number_object(rect.x1),
            number_object(rect.y1),
            number_object(rect.x2),
            number_object(rect.y2),
        ]),
    );
}

pub(crate) fn number_object(value: f64) -> Object {
    let rounded = value.round();
    if (value - rounded).abs() < 0.000_001
        && rounded >= i64::MIN as f64
        && rounded <= i64::MAX as f64
    {
        Object::Integer(rounded as i64)
    } else {
        let real = if value.is_nan() { 0.0 } else { value as f32 };
        Object::Real(real.clamp(f32::MIN, f32::MAX))
    }
}
