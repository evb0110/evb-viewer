use super::*;
pub(crate) use evb_pdf_reader::page_geometry::*;

#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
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

#[derive(Clone, Copy)]
pub(crate) enum CropRevisionExpectation {
    Margins(CropMargins),
    RestoreMediaBox,
}

#[cfg(test)]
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
