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
fn apply_crop_to_source<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    expectation: CropRevisionExpectation,
    mutate: impl FnOnce(&mut IncrementalDocument) -> Result<()>,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    let (_, mut incremental, resolver) = SourcePdf::open_page_geometry_append_base(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let page_count = resolver.page_count();
    mutate(&mut incremental)?;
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
    validate_crop_revision_postconditions(&incremental, pages, expectation)?;
    Ok(page_count)
}

#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn crop_pages_to_source<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    margins: CropMargins,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    apply_crop_to_source(
        source,
        len,
        pages,
        CropRevisionExpectation::Margins(margins),
        |incremental| crop_pages_incremental(incremental, pages, margins),
        write,
    )
}

#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn remove_crop_from_pages_to_source<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    apply_crop_to_source(
        source,
        len,
        pages,
        CropRevisionExpectation::RestoreMediaBox,
        |incremental| remove_crop_from_pages_incremental(incremental, pages),
        write,
    )
}

fn write_crop_path(
    input_path: &Path,
    output_path: &Path,
    pages: &[u32],
    expectation: CropRevisionExpectation,
    mutate: impl FnOnce(&mut IncrementalDocument) -> Result<()>,
) -> Result<()> {
    let (file, len) = open_source_file(input_path)?;
    let (_, mut incremental, _) = SourcePdf::open_page_geometry_append_base(file, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    mutate(&mut incremental)?;
    append_incremental_page_revision(
        input_path,
        output_path,
        &mut incremental,
        pages,
        expectation,
    )
}

pub(crate) fn write_crop_pages_path(
    input_path: &Path,
    output_path: &Path,
    pages: &[u32],
    margins: CropMargins,
) -> Result<()> {
    write_crop_path(
        input_path,
        output_path,
        pages,
        CropRevisionExpectation::Margins(margins),
        |doc| crop_pages_incremental(doc, pages, margins),
    )
}

pub(crate) fn write_remove_crop_pages_path(
    input_path: &Path,
    output_path: &Path,
    pages: &[u32],
) -> Result<()> {
    write_crop_path(
        input_path,
        output_path,
        pages,
        CropRevisionExpectation::RestoreMediaBox,
        |doc| remove_crop_from_pages_incremental(doc, pages),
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
    for (actual, expected) in [
        (actual_crop_box.x1, expected_crop_box.x1),
        (actual_crop_box.y1, expected_crop_box.y1),
        (actual_crop_box.x2, expected_crop_box.x2),
        (actual_crop_box.y2, expected_crop_box.y2),
    ] {
        let expected_value = if document.has_real_spellings() {
            expected
        } else {
            object_to_f64(&exact_box_number(expected)?.0)?
        };
        if actual != expected_value {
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

fn normalize_page_rotation_f64(value: f64) -> i64 {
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
    resolve_page_rotation_with_ancestors(document, page_id, None)
}

pub(crate) fn resolve_page_rotation_with_ancestors(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    ancestors: Option<&[ObjectId]>,
) -> Result<i64> {
    let Some(owner) = inherited_owner(document, page_id, b"Rotate", ancestors)? else {
        return Ok(0);
    };
    let rotate = document.dictionary(owner)?.get(b"Rotate")?;
    let mut path = Vec::new();
    path_key(&mut path, b"Rotate");
    let (resolved_owner, resolved) =
        resolve_with_location(document, Some(owner), &mut path, rotate)?;
    Ok(match resolved {
        Object::Integer(value) => normalize_page_rotation(*value),
        Object::Real(value) => real_to_f64(document, resolved_owner, &path, *value)
            .map(normalize_page_rotation_f64)
            .unwrap_or(0),
        _ => 0,
    })
}

/// Finds the unique root-to-parent `/Kids` chain for `target_page_id`. Returns
/// `None` if the page is unreachable, appears under more than one branch
/// (ambiguous ancestry), or exceeds the depth limit.
fn find_unique_page_ancestors_in_tree(
    document: &impl PdfObjectSource,
    root_id: ObjectId,
    target_page_id: ObjectId,
) -> Option<Vec<ObjectId>> {
    enum LookupOutcome {
        NotFound,
        Found(Vec<ObjectId>),
        Ambiguous,
    }

    fn visit(
        document: &impl PdfObjectSource,
        node_id: ObjectId,
        target_page_id: ObjectId,
        in_path: &mut HashSet<ObjectId>,
        ancestors: &mut Vec<ObjectId>,
        depth: usize,
        found: &mut LookupOutcome,
    ) {
        if matches!(found, LookupOutcome::Ambiguous) || depth >= INHERITANCE_TREE_DEPTH_LIMIT {
            *found = LookupOutcome::Ambiguous;
            return;
        }
        if !in_path.insert(node_id) {
            *found = LookupOutcome::Ambiguous;
            return;
        }
        let Ok(Some(dict)) = optional_dictionary(document, node_id) else {
            in_path.remove(&node_id);
            return;
        };
        let Ok(kids_obj) = dict.get(b"Kids") else {
            in_path.remove(&node_id);
            return;
        };
        let Ok(Object::Array(kids)) = document.resolved(kids_obj) else {
            in_path.remove(&node_id);
            return;
        };
        ancestors.push(node_id);
        for kid in kids {
            if matches!(found, LookupOutcome::Ambiguous) {
                break;
            }
            let Ok(kid_id) = kid.as_reference() else {
                continue;
            };
            if kid_id == target_page_id {
                *found = match found {
                    LookupOutcome::NotFound => LookupOutcome::Found(ancestors.clone()),
                    LookupOutcome::Found(_) | LookupOutcome::Ambiguous => LookupOutcome::Ambiguous,
                };
                continue;
            }
            if let Ok(Some(kid_dict)) = optional_dictionary(document, kid_id) {
                if kid_dict.has(b"Kids") {
                    visit(
                        document,
                        kid_id,
                        target_page_id,
                        in_path,
                        ancestors,
                        depth + 1,
                        found,
                    );
                }
            }
        }
        ancestors.pop();
        in_path.remove(&node_id);
    }

    let mut in_path = HashSet::new();
    let mut ancestors = Vec::new();
    let mut outcome = LookupOutcome::NotFound;
    visit(
        document,
        root_id,
        target_page_id,
        &mut in_path,
        &mut ancestors,
        0,
        &mut outcome,
    );
    match outcome {
        LookupOutcome::Found(chain) => Some(chain),
        LookupOutcome::NotFound | LookupOutcome::Ambiguous => None,
    }
}

/// Resolves the effective quarter-turn `/Rotate` value that Poppler 26.02.0
/// (`poppler/Page.cc:112-181`, `PageAttrs::PageAttrs`) computes for `page_id`,
/// or `None` when Poppler's interpretation cannot be determined statically
/// (dangling indirect `/Rotate`, dereference limit overflow, unreadable node,
/// or ambiguous page ancestry).
///
/// Poppler walks the `/Kids` tree top-down from root `/Pages` to the leaf
/// `/Page`, inheriting the parent's integer rotation and overriding it ONLY
/// when the dereferenced `/Rotate` entry is a 32-bit signed PDF Integer
/// (`Object::isInt()`). Real numbers (e.g. `90.0`, `0.0`), 64-bit integers
/// outside `i32`, non-numeric types, and `null` do NOT override the inherited
/// value. Finally, Poppler wraps into `[0, 360)` and treats any value other
/// than 90, 180, or 270 as upright (`0`).
pub(crate) fn resolve_poppler_page_rotation(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    ancestors: Option<&[ObjectId]>,
) -> Option<i64> {
    let owned_ancestors;
    let chain: &[ObjectId] = match ancestors {
        Some(chain) => chain,
        None => {
            let root_id = catalog_root_pages_id(document)?;
            owned_ancestors = find_unique_page_ancestors_in_tree(document, root_id, page_id)?;
            &owned_ancestors
        }
    };

    let mut effective_rotate: i32 = 0;
    for node_id in chain.iter().copied().chain(std::iter::once(page_id)) {
        let dict = document.dictionary(node_id).ok()?;
        let Ok(mut object) = dict.get(b"Rotate") else {
            continue;
        };
        let mut resolved = None;
        for _ in 0..PDF_REFERENCE_LIMIT {
            match object {
                Object::Reference(next_id) => {
                    // A dangling indirect reference triggers Poppler xref
                    // reconstruction, so the effective rotation is unknown.
                    object = document.stored_object(*next_id)?;
                }
                other => {
                    resolved = Some(other);
                    break;
                }
            }
        }
        let resolved = resolved?;
        if let Object::Integer(value) = resolved {
            if let Ok(poppler_int) = i32::try_from(*value) {
                effective_rotate = poppler_int;
            }
        }
    }
    Some(normalize_page_rotation(i64::from(effective_rotate)))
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
        if needs_letter {
            clear_box_spellings(document, page_id, b"MediaBox");
        }
        let page = document.dictionary_mut(page_id)?;
        if needs_letter {
            page.set("MediaBox", us_letter_media_box_object());
        }
        page.set("Rotate", Object::Integer(rotation));
    }
    Ok(())
}

fn preflight_page_crop(
    document: &impl PdfObjectSource,
    page_number: u32,
    page_id: ObjectId,
    margins: CropMargins,
) -> Result<(ObjectId, PdfRect, bool)> {
    let needs_letter = media_box_uses_letter_fallback(document, page_id, None)
        .map_err(|error| format!("{error} {page_number}"))?;
    let crop_box = margins
        .crop_box(document, page_id)
        .map_err(|error| format!("{error} {page_number}"))?;
    Ok((page_id, crop_box, needs_letter))
}

fn restore_page_crop_ids(document: &mut impl PdfObjectStore, page_ids: &[ObjectId]) -> Result<()> {
    let preflighted = page_ids
        .iter()
        .map(|&page_id| {
            let (restored, needs_letter) = prepare_restored_crop_box(document, page_id)?;
            Ok((page_id, restored, needs_letter))
        })
        .collect::<Result<Vec<_>>>()?;
    for (page_id, restored, needs_letter) in preflighted {
        apply_restored_crop_box_on_store(document, page_id, restored, needs_letter)?;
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
    let preflighted = crops
        .iter()
        .map(|crop| {
            let page_number = crop
                .page_index
                .checked_add(1)
                .ok_or("Page crop index is outside the supported range")?;
            let page_id = pages.page_id(document, page_number)?;
            preflight_page_crop(document, page_number, page_id, crop.margins())
        })
        .collect::<Result<Vec<_>>>()?;
    for (page_id, crop_box, needs_letter) in preflighted {
        set_page_crop_box_on_store(document, page_id, crop_box, needs_letter)?;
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
    let page_ids = page_indices
        .iter()
        .map(|&page_index| {
            let page_number = page_index
                .checked_add(1)
                .ok_or("Page crop removal index is outside the supported range")?;
            pages.page_id(document, page_number)
        })
        .collect::<Result<Vec<_>>>()?;
    restore_page_crop_ids(document, &page_ids)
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
    let mut path = Vec::new();
    path_key(&mut path, b"UserUnit");
    // A reference that does not resolve is malformed too.
    let Ok((resolved_owner, resolved)) =
        resolve_with_location(document, Some(page_id), &mut path, object)
    else {
        return Ok(1.0);
    };
    let value = match resolved {
        Object::Integer(value) => *value as f64,
        Object::Real(value) => match real_to_f64(document, resolved_owner, &path, *value) {
            Ok(value) => value,
            Err(_) => return Ok(1.0),
        },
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
    let [p0, p1, p2, p3] = [
        pdf_point_from_marker_point(marker_rect.left, marker_rect.top, page_view, page_rotation),
        pdf_point_from_marker_point(marker_right, marker_rect.top, page_view, page_rotation),
        pdf_point_from_marker_point(marker_rect.left, marker_bottom, page_view, page_rotation),
        pdf_point_from_marker_point(marker_right, marker_bottom, page_view, page_rotation),
    ];
    let min_x = p0.0.min(p1.0).min(p2.0).min(p3.0);
    let min_y = p0.1.min(p1.1).min(p2.1).min(p3.1);
    let max_x = p0.0.max(p1.0).max(p2.0).max(p3.0);
    let max_y = p0.1.max(p1.1).max(p2.1).max(p3.1);
    parse_rect(&Object::Array(vec![
        number_object(min_x),
        number_object(min_y),
        number_object(max_x),
        number_object(max_y),
    ]))
}

fn snap_f32_edge(value: f64, bound: f64, outside: bool) -> f64 {
    if outside && (value as f32) == (bound as f32) {
        bound
    } else {
        value
    }
}

/// Convert a PDF-space annotation rectangle back into normalized marker coordinates.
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
    mut rect: PdfRect,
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
    if (page_view.x1 as f32) < (page_view.x2 as f32) {
        rect.x1 = snap_f32_edge(rect.x1, page_view.x1, rect.x1 < page_view.x1);
        rect.x2 = snap_f32_edge(rect.x2, page_view.x2, rect.x2 > page_view.x2);
    }
    if (page_view.y1 as f32) < (page_view.y2 as f32) {
        rect.y1 = snap_f32_edge(rect.y1, page_view.y1, rect.y1 < page_view.y1);
        rect.y2 = snap_f32_edge(rect.y2, page_view.y2, rect.y2 > page_view.y2);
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

    let mut marker_rect = MarkerRect {
        left,
        top,
        width,
        height,
    };
    if rect.x1 >= page_view.x1
        && rect.x2 <= page_view.x2
        && rect.y1 >= page_view.y1
        && rect.y2 <= page_view.y2
    {
        marker_rect.left = marker_rect.left.clamp(0.0, 1.0);
        marker_rect.top = marker_rect.top.clamp(0.0, 1.0);
        marker_rect.width = marker_rect.width.min(1.0 - marker_rect.left);
        marker_rect.height = marker_rect.height.min(1.0 - marker_rect.top);
    }
    Ok(marker_rect)
}

pub(crate) fn crop_pages_incremental(
    incremental: &mut IncrementalDocument,
    pages: &[u32],
    margins: CropMargins,
) -> Result<()> {
    validate_crop_margins(margins)?;
    let selected_pages = resolve_selected_page_ids(&*incremental, pages)?;
    let preflighted = selected_pages
        .into_iter()
        .map(|(page_number, page_id)| {
            preflight_page_crop(&*incremental, page_number, page_id, margins)
        })
        .collect::<Result<Vec<_>>>()?;
    for (page_id, crop_box, needs_letter) in preflighted {
        set_page_crop_box_on_store(incremental, page_id, crop_box, needs_letter)?;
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
    let page_ids: Vec<_> = resolve_selected_page_ids(&*incremental, pages)?
        .into_iter()
        .map(|(_, page_id)| page_id)
        .collect();
    restore_page_crop_ids(incremental, &page_ids)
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

const I64_MIN_F64: f64 = i64::MIN as f64;
const I64_UPPER_EXCL_F64: f64 = 9_223_372_036_854_775_808.0;

fn resolve_with_location<'a>(
    document: &'a impl PdfObjectSource,
    mut owner: Option<ObjectId>,
    path: &mut Vec<u8>,
    mut object: &'a Object,
) -> Result<(Option<ObjectId>, &'a Object)> {
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(next_id) = object.as_reference() else {
            return Ok((owner, object));
        };
        object = document
            .stored_object(next_id)
            .ok_or_else(|| format!("Object {}R{} was not found", next_id.0, next_id.1))?;
        owner = Some(next_id);
        path.clear();
    }
    Err("PDF reference chain exceeded the dereference limit".into())
}

fn real_to_f64(
    document: &impl PdfObjectSource,
    owner: Option<ObjectId>,
    path: &[u8],
    value: f32,
) -> Result<f64> {
    let parsed = if let Some(text) = owner.and_then(|id| document.real_spelling(id, path, value)) {
        text.parse::<f64>()
            .map_err(|_| "PDF real spelling is not a valid number")?
    } else if document.has_real_spellings() && value.is_finite() {
        value
            .to_string()
            .parse::<f64>()
            .unwrap_or_else(|_| f64::from(value))
    } else {
        f64::from(value)
    };
    if !parsed.is_finite() {
        return Err("PDF rectangle contains a non-finite value".into());
    }
    Ok(parsed)
}

fn resolved_object_to_f64(
    document: &impl PdfObjectSource,
    owner: Option<ObjectId>,
    path: &[u8],
    object: &Object,
) -> Result<f64> {
    match object {
        Object::Integer(value) => Ok(*value as f64),
        Object::Real(value) => real_to_f64(document, owner, path, *value),
        _ => object_to_f64(object),
    }
}

pub(crate) fn read_normalized_rect(
    document: &impl PdfObjectSource,
    object: &Object,
) -> Result<Option<PdfRect>> {
    read_normalized_rect_at(document, None, &[], object)
}

fn read_normalized_rect_at(
    document: &impl PdfObjectSource,
    owner: Option<ObjectId>,
    path: &[u8],
    object: &Object,
) -> Result<Option<PdfRect>> {
    let mut array_path = path.to_vec();
    let (array_owner, resolved_array) =
        resolve_with_location(document, owner, &mut array_path, object)?;
    let values = resolved_array.as_array()?;
    if values.len() != 4 {
        return Ok(None);
    }
    let mut numbers = [0.0; 4];
    for (index, (slot, value)) in numbers.iter_mut().zip(values).enumerate() {
        let mut elem_path = array_path.clone();
        path_index(&mut elem_path, index);
        let (elem_owner, elem_obj) =
            resolve_with_location(document, array_owner, &mut elem_path, value)?;
        *slot = resolved_object_to_f64(document, elem_owner, &elem_path, elem_obj)?;
    }
    let rect = PdfRect {
        x1: numbers[0].min(numbers[2]),
        y1: numbers[1].min(numbers[3]),
        x2: numbers[0].max(numbers[2]),
        y2: numbers[1].max(numbers[3]),
    };
    Ok((rect.width() > 0.0 && rect.height() > 0.0).then_some(rect))
}

/// Checks whether a normalized 4-number box collapsed to zero width or height
/// only because of `f32` (or `f64` for extreme coordinates) precision loss (L-24).
fn box_collapsed_by_precision_at(
    document: &impl PdfObjectSource,
    owner: Option<ObjectId>,
    path: &[u8],
    object: &Object,
) -> Result<bool> {
    let mut array_path = path.to_vec();
    let (array_owner, resolved_array) =
        resolve_with_location(document, owner, &mut array_path, object)?;
    let values = resolved_array.as_array()?;
    if values.len() != 4 {
        return Ok(false);
    }
    let mut resolved = Vec::with_capacity(4);
    let mut numbers = [0.0; 4];
    let mut spellings: [Option<String>; 4] = [None, None, None, None];
    for (index, value) in values.iter().enumerate() {
        let mut elem_path = array_path.clone();
        path_index(&mut elem_path, index);
        let (elem_owner, elem_obj) =
            resolve_with_location(document, array_owner, &mut elem_path, value)?;
        numbers[index] = resolved_object_to_f64(document, elem_owner, &elem_path, elem_obj)?;
        spellings[index] = match elem_obj {
            Object::Integer(i) => Some(i.to_string()),
            Object::Real(r) => elem_owner
                .and_then(|id| document.real_spelling(id, &elem_path, *r))
                .map(str::to_owned)
                .or_else(|| document.has_real_spellings().then(|| r.to_string())),
            _ => None,
        };
        resolved.push(elem_obj);
    }
    let axis_collapsed = |i: usize, j: usize| -> bool {
        if numbers[i] != numbers[j] {
            return false;
        }
        if let (Some(sa), Some(sb)) = (&spellings[i], &spellings[j]) {
            if crate::pdf_source::decimal(sa) != crate::pdf_source::decimal(sb) {
                return true;
            }
        }
        match (resolved[i], resolved[j]) {
            (Object::Integer(x), Object::Integer(y)) => x != y,
            (Object::Real(r), _) | (_, Object::Real(r)) if !document.has_real_spellings() => {
                r.abs() > ISO_32000_ANNEX_C_COORD_LIMIT
            }
            _ => false,
        }
    };
    Ok(axis_collapsed(0, 2) || axis_collapsed(1, 3))
}

/// Whether a page's effective `/MediaBox` is absent or non-positive and needs
/// the US Letter `[0 0 612 792]` fallback on write. Malformed or
/// precision-collapsed boxes still return an error.
pub(crate) fn media_box_uses_letter_fallback(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    ancestors: Option<&[ObjectId]>,
) -> Result<bool> {
    let Some(owner) = inherited_owner(document, page_id, b"MediaBox", ancestors)? else {
        return Ok(true);
    };
    let object = document.dictionary(owner)?.get(b"MediaBox")?;
    let mut path = Vec::new();
    path_key(&mut path, b"MediaBox");
    if read_normalized_rect_at(document, Some(owner), &path, object)?.is_some() {
        return Ok(false);
    }
    let values = document.resolved(object)?.as_array()?;
    if values.len() == 4 && !box_collapsed_by_precision_at(document, Some(owner), &path, object)? {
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
    let Some(owner) = inherited_owner(document, page_id, key, None)? else {
        return if key == b"MediaBox" {
            Ok(US_LETTER_MEDIA_BOX)
        } else {
            Err(format!("Missing inherited {}", String::from_utf8_lossy(key)).into())
        };
    };
    let object = document.dictionary(owner)?.get(key)?;
    let mut path = Vec::new();
    path_key(&mut path, key);
    if let Some(rect) = read_normalized_rect_at(document, Some(owner), &path, object)? {
        return Ok(rect);
    }
    if key == b"MediaBox" && media_box_uses_letter_fallback(document, page_id, None)? {
        return Ok(US_LETTER_MEDIA_BOX);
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

pub(crate) fn exact_box_number(value: f64) -> Result<(Object, Option<Box<str>>)> {
    if !value.is_finite() {
        return Err("PDF rectangle contains a non-finite value".into());
    }
    if value.fract() == 0.0 && (I64_MIN_F64..I64_UPPER_EXCL_F64).contains(&value) {
        return Ok((Object::Integer(value as i64), None));
    }
    let mut text = value.to_string();
    if !text.contains('.') {
        text.push_str(".0");
    }
    let placeholder = (value as f32).clamp(f32::MIN, f32::MAX);
    Ok((Object::Real(placeholder), Some(text.into_boxed_str())))
}

pub(crate) fn exact_box_object_and_spellings(
    key: &[u8],
    rect: PdfRect,
) -> Result<(Object, Vec<RealSpellingEntry>)> {
    let mut items = Vec::with_capacity(4);
    let mut spellings = Vec::new();
    let mut base_path = Vec::new();
    path_key(&mut base_path, key);
    for (index, value) in [rect.x1, rect.y1, rect.x2, rect.y2].into_iter().enumerate() {
        let (object, spelling) = exact_box_number(value)?;
        if let (Object::Real(placeholder), Some(text)) = (&object, spelling) {
            let mut entry_path = base_path.clone();
            path_index(&mut entry_path, index);
            spellings.push((entry_path.into_boxed_slice(), placeholder.to_bits(), text));
        }
        items.push(object);
    }
    Ok((Object::Array(items), spellings))
}

fn clear_box_spellings(document: &mut impl PdfObjectStore, page_id: ObjectId, key: &[u8]) {
    let mut prefix = Vec::new();
    path_key(&mut prefix, key);
    document.set_real_spellings(page_id, &prefix, Vec::new());
}

pub(crate) fn set_page_crop_box_on_store(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    rect: PdfRect,
    needs_letter: bool,
) -> Result<()> {
    let crop = exact_box_object_and_spellings(b"CropBox", rect)?;
    apply_restored_crop_box_on_store(document, page_id, crop, needs_letter)
}

fn prepare_restored_crop_box(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Result<((Object, Vec<RealSpellingEntry>), bool)> {
    if media_box_uses_letter_fallback(document, page_id, None)? {
        return Ok(((us_letter_media_box_object(), Vec::new()), true));
    }
    let _ = resolve_inherited_box(document, page_id, b"MediaBox")?;
    let owner = inherited_owner(document, page_id, b"MediaBox", None)?
        .ok_or("Missing inherited MediaBox")?;
    let media_object = document.dictionary(owner)?.get(b"MediaBox")?.clone();
    let mut spellings = Vec::new();
    if let Object::Array(items) = &media_object {
        let (mut src_prefix, mut dst_prefix) = (Vec::new(), Vec::new());
        path_key(&mut src_prefix, b"MediaBox");
        path_key(&mut dst_prefix, b"CropBox");
        for (index, item) in items.iter().enumerate() {
            if let Object::Real(value) = item {
                let mut src_path = src_prefix.clone();
                path_index(&mut src_path, index);
                if let Some(text) = document.real_spelling(owner, &src_path, *value) {
                    let mut dst_path = dst_prefix.clone();
                    path_index(&mut dst_path, index);
                    spellings.push((dst_path.into_boxed_slice(), value.to_bits(), text.into()));
                }
            }
        }
    }
    Ok(((media_object, spellings), false))
}

fn apply_restored_crop_box_on_store(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    (object, spellings): (Object, Vec<RealSpellingEntry>),
    needs_letter: bool,
) -> Result<()> {
    let mut crop_prefix = Vec::new();
    path_key(&mut crop_prefix, b"CropBox");
    if needs_letter {
        clear_box_spellings(document, page_id, b"MediaBox");
    }
    document.set_real_spellings(page_id, &crop_prefix, spellings);
    let page = document.dictionary_mut(page_id)?;
    if needs_letter {
        page.set("MediaBox", us_letter_media_box_object());
    }
    page.set("CropBox", object);
    Ok(())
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
