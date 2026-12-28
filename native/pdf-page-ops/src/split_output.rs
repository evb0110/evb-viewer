//! Builds the output page and annotation graph once for both PDF writers.
use super::*;
use crate::annotation_threads::transform_split_annotations;
use crate::resource_pruning::{objects_reached_by_pages, prune_removed_page_resources};
use crate::split_pages::validate_content_transform;
use lopdf::dictionary;

#[allow(clippy::too_many_arguments)]
fn apply_content_transform_incremental(
    base: &Document,
    target: &mut Document,
    source_page_id: ObjectId,
    page: &mut Dictionary,
    transform: Option<SplitContentTransform>,
    clip: Option<PdfRect>,
    structural: Option<StructuralSource<'_>>,
    unavailable_base_streams: Option<&HashSet<ObjectId>>,
    scanned_balance: &mut HashMap<ObjectId, (usize, usize)>,
) -> Result<()> {
    let transform = transform.map(validate_content_transform).transpose()?;
    let mut operations = Vec::new();
    if let Some(transform) = transform {
        let (scale, x, y) = (
            transform.scale,
            transform.translate_x,
            transform.translate_y,
        );
        operations.push(placement_cm([scale, 0.0, 0.0, scale, x, y])?);
    }
    // The clip is in source user space, so it follows the placement that maps
    // that space onto the output page.
    if let Some(clip) = clip {
        let rectangle = [clip.x1, clip.y1, clip.width(), clip.height()].map(number_object);
        operations.extend([
            lopdf::content::Operation::new("re", rectangle.to_vec()),
            lopdf::content::Operation::new("W", Vec::new()),
            lopdf::content::Operation::new("n", Vec::new()),
        ]);
    }
    if operations.is_empty() {
        return Ok(());
    }
    let (underflow, open_depth) = match scanned_balance.get(&source_page_id) {
        Some(&balance) => balance,
        None => {
            let balance =
                scan_page_graphics_state(base, page, structural, unavailable_base_streams)?;
            scanned_balance.insert(source_page_id, balance);
            balance
        }
    };
    let prefix = lopdf::content::Content { operations }.encode()?;
    let wrapper_limit_error = || {
        domain_error(
            NativeErrorCode::TooLarge,
            "split-pages graphics-state wrapper exceeds byte ceiling",
        )
    };
    // Save `underflow` extra states AFTER installing placement and clip so an
    // unmatched `Q` in source content always restores a clipped state.
    let extra_saves = underflow.checked_mul(2).ok_or_else(wrapper_limit_error)?;
    let prefix_len = 2usize
        .checked_add(prefix.len())
        .and_then(|n| n.checked_add(1))
        .and_then(|n| n.checked_add(extra_saves))
        .filter(|&n| n <= MAX_DECOMPRESSED_PDF_STREAM_BYTES)
        .ok_or_else(wrapper_limit_error)?;
    let mut prefix_bytes = Vec::with_capacity(prefix_len);
    prefix_bytes.extend_from_slice(b"q ");
    prefix_bytes.extend_from_slice(&prefix);
    prefix_bytes.push(b'\n');
    for _ in 0..underflow {
        prefix_bytes.extend_from_slice(b"q\n");
    }
    let restores = open_depth.checked_add(1).ok_or_else(wrapper_limit_error)?;
    let suffix_len = restores
        .checked_mul(2)
        .and_then(|n| n.checked_add(1))
        .filter(|&n| n <= MAX_DECOMPRESSED_PDF_STREAM_BYTES)
        .ok_or_else(wrapper_limit_error)?;
    let mut suffix_bytes = Vec::with_capacity(suffix_len);
    suffix_bytes.push(b'\n');
    for _ in 0..restores {
        suffix_bytes.extend_from_slice(b"Q\n");
    }
    let mut streams =
        vec![target.add_object(Object::Stream(Stream::new(Dictionary::new(), prefix_bytes)))];
    streams.extend(content_stream_ids_from_base(base, target, page)?);
    streams.push(target.add_object(Object::Stream(Stream::new(Dictionary::new(), suffix_bytes))));
    page.set(
        "Contents",
        Object::Array(streams.into_iter().map(Object::Reference).collect()),
    );
    Ok(())
}

fn split_source_page_number(source_page_index: usize) -> Result<u32> {
    source_page_index
        .checked_add(1)
        .and_then(|page_number| u32::try_from(page_number).ok())
        .ok_or_else(|| {
            domain_error(
                NativeErrorCode::InvalidRequest,
                "split-pages sourcePageIndex is too large",
            )
        })
}

pub(crate) struct SplitOutputPage {
    pub(crate) source_id: ObjectId,
    pub(crate) id: ObjectId,
    pub(crate) page: Dictionary,
    pub(crate) preserve_page: bool,
    pub(crate) crop: PdfRect,
    /// This output's own clip in source space, if any.
    pub(crate) source_clip: Option<PdfRect>,
    /// The source clip of the other output cut from the same page, in source
    /// space: a note inside it is that output's, though this box reaches it.
    pub(crate) facing_clip: Option<PdfRect>,
    /// Zero-based index of this output within its source page's outputs.
    pub(crate) source_output_index: usize,
    /// The part of the source page that was kept on purpose, with the matrix that
    /// maps source space onto it.
    pub(crate) kept_region: Option<([f64; 6], PdfRect)>,
    pub(crate) transform: Option<SplitContentTransform>,
}

pub(crate) type SplitAnnotationMap = HashMap<ObjectId, Vec<(ObjectId, ObjectId)>>;

#[derive(Default)]
pub(crate) struct SplitGraphReport {
    pub(crate) accessibility_tags_removed: bool,
    pub(crate) signatures_detached: bool,
    pub(crate) xfa_dropped: bool,
    pub(crate) dropped_links: usize,
}

pub(crate) fn build_split_output(
    source: &Document,
    source_reals: Option<&HashMap<ObjectId, RealSpellings>>,
    target: &mut Document,
    target_reals: &mut HashMap<ObjectId, RealSpellings>,
    instructions: &SplitPagesFile,
    structural: Option<StructuralSource<'_>>,
    unavailable_base_streams: Option<&HashSet<ObjectId>>,
    progress: &mut dyn FnMut(u32, u32) -> Result<()>,
) -> Result<(HashMap<ObjectId, ObjectId>, split_forms::FieldWalk, SplitGraphReport)> {
    let source_view = DocumentWithSpellings::new(source, source_reals);
    let source_pages = source.get_pages();
    let detach = if instructions.page_operation {
        Some(crate::page_structure_edit::form_detachment(source, source_pages.values().copied(), 0, true)?)
    } else {
        None
    };
    let page_index = page_index_by_id(&source_pages);
    let pages_id = target.new_object_id();
    let mut pages = Vec::new();
    let mut page_origins = HashMap::new();
    let mut scanned_balance = HashMap::new();

    let total = u32::try_from(instructions.pages.len())?;
    for (index, instruction) in instructions.pages.iter().enumerate() {
        if instructions.page_operation { progress(u32::try_from(index)?, total)?; }
        if !(0..=3).contains(&instruction.rotation_quarter_turns) {
            return Err("split-pages rotationQuarterTurns must be between 0 and 3".into());
        }
        if !(1..=2).contains(&instruction.outputs.len()) {
            return Err("split-pages requires one or two outputs per source page".into());
        }
        let page_number = split_source_page_number(instruction.source_page_index)?;
        let source_page_id = resolve_page_id(&source_pages, page_number)?;
        let source_rotation = resolve_page_rotation(&source_view, source_page_id)?;
        let clips = instruction
            .outputs
            .iter()
            .map(|output| {
                output
                    .source_clip_rect
                    .map(|rect| validate_split_rect(rect, "sourceClipRect"))
                    .transpose()
            })
            .collect::<Result<Vec<_>>>()?;
        let kept_region = instruction
            .kept_region
            .map(|region| region.validated("split-pages keptRegion"))
            .transpose()?;
        for (index, output_instruction) in instruction.outputs.iter().enumerate() {
            let mut crop = validate_crop_rect(output_instruction.crop_rect)?;
            // An untouched scan leaf repeats the inspection's f32 page box.
            // Only an exact match of all four edges is the original view.
            if instructions.from_scan_inspection
                && instruction.whole_page
                && instruction.outputs.len() == 1
                && output_instruction.content_transform.is_none()
                && clips[index].is_none()
            {
                let inspected = resolve_page_view(source, source_page_id)?;
                if [crop.x1, crop.y1, crop.x2, crop.y2]
                    == [inspected.x1, inspected.y1, inspected.x2, inspected.y2]
                {
                    crop = resolve_page_view(&source_view, source_page_id)?;
                }
            }
            let mut page = materialized_page_dictionary(&source_view, source_page_id)?;
            let preserve_page = instructions.page_operation && instruction.whole_page;
            let page_id = if preserve_page { source_page_id } else { target.new_object_id() };
            page_origins.insert(page_id, source_page_id);
            apply_content_transform_incremental(
                source,
                target,
                source_page_id,
                &mut page,
                output_instruction.content_transform,
                clips[index],
                structural,
                unavailable_base_streams,
                &mut scanned_balance,
            )?;
            if preserve_page {
                // Inherited direct real boxes have their decimal spellings on
                // the old parent, not the leaf now being written.
                for key in [b"MediaBox".as_slice(), b"CropBox"] {
                    if page.has(key) && !source.get_dictionary(source_page_id)?.has(key) {
                        if let Ok(rect) = resolve_inherited_box(&source_view, source_page_id, key) {
                            let (value, spellings) = exact_box_object_and_spellings(key, rect)?;
                            page.set(key.to_vec(), value);
                            target_reals.entry(page_id).or_default().extend(
                                spellings.into_iter().map(|(path,bits,text)| (path,(bits,text))),
                            );
                        }
                    }
                }
            } else {
                let (media_obj, media_spellings) = exact_box_object_and_spellings(b"MediaBox", crop)?;
                let (crop_obj, crop_spellings) = exact_box_object_and_spellings(b"CropBox", crop)?;
                page.set("MediaBox", media_obj);
                page.set("CropBox", crop_obj);
                if !media_spellings.is_empty() || !crop_spellings.is_empty() {
                    let entry = target_reals.entry(page_id).or_default();
                    for (path, bits, text) in media_spellings.into_iter().chain(crop_spellings) {
                        entry.insert(path, (bits, text));
                    }
                }
                for key in [b"BleedBox".as_slice(), b"TrimBox", b"ArtBox"] {
                    if instructions.page_operation {
                        if page.has(key) {
                            let rect = resolve_inherited_box(&source_view, source_page_id, key)?;
                            if let Some(clipped) = intersect_rect(rect, crop) {
                                let (value, spellings) = exact_box_object_and_spellings(key, clipped)?;
                                page.set(key.to_vec(), value);
                                target_reals.entry(page_id).or_default().extend(
                                    spellings.into_iter().map(|(path, bits, text)| (path, (bits, text))),
                                );
                                continue;
                            }
                        }
                    }
                    page.remove(key);
                }
                if instructions.page_operation { page.remove(b"Thumb"); }
                page.set(
                    "Rotate",
                    normalize_page_rotation(source_rotation + instruction.rotation_quarter_turns * 90),
                );
            }
            page.set("Parent", pages_id);
            pages.push(SplitOutputPage {
                source_id: source_page_id,
                id: page_id,
                page,
                preserve_page,
                crop,
                source_clip: clips[index],
                facing_clip: clips.get(1 - index).copied().flatten(),
                source_output_index: index,
                kept_region,
                transform: output_instruction.content_transform,
            });
        }
    }

    let annotations = transform_split_annotations(source, target, &mut pages, &page_index, detach.as_ref(), &mut || {
        if instructions.page_operation { progress(total,total)?; }
        Ok(())
    })?;
    let kids = pages
        .iter()
        .map(|page| Object::Reference(page.id))
        .collect::<Vec<_>>();
    target.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => i64::try_from(pages.len())?,
        }
        .into(),
    );

    let catalog_id = source.trailer.get(b"Root")?.as_reference()?;
    let (mut catalog, mut fields, dropped_links) = split_catalog(
        source,
        target,
        catalog_id,
        pages_id,
        instructions.catalog,
        &mut pages,
        &annotations,
        instructions.page_operation,
    )?;
    if let Some(detach) = &detach {
        crate::page_structure_edit::detach_form_catalog(target, &mut catalog, detach);
        if detach.signed {
            for (&original, &copy) in &fields.kept {
                if source.get_dictionary(original).is_ok_and(|field| crate::page_structure_edit::has_signature_value(source, field)) {
                    target.get_dictionary_mut(copy)?.remove(b"V");
                }
            }
        }
    }
    if matches!(instructions.catalog, SplitCatalog::Source) {
        // /Fields can omit widgets. Match by source slot as direct annotations
        // have no object id, and a spread can keep either or both copies.
        let mut retained = HashSet::new();
        for page in &pages {
            if page.preserve_page {
                retained.extend(source_annotation_entries(source, page.source_id)?.iter().enumerate().map(|(slot, _)| (page.source_id, slot)));
                continue;
            }
            for entry in page
                .page
                .get(b"Annots")
                .and_then(Object::as_array)
                .into_iter()
                .flatten()
            {
                let Ok(id) = entry.as_reference() else {
                    continue;
                };
                if let Ok(copy) = target.get_dictionary_mut(id) {
                    if let Some(Object::Integer(slot)) = copy.remove(SOURCE_ANNOTATION_SLOT) {
                        retained.insert((page.source_id, slot as usize));
                    }
                }
            }
        }
        for &page in source_pages.values() {
            // A damaged page that is left out must not refuse the others. One that is kept was read above.
            let Ok(annotations) = page_annotation_array(source, source.get_dictionary(page)?)
            else {
                continue;
            };
            for (slot, entry) in annotations.iter().enumerate() {
                if retained.contains(&(page, slot)) {
                    continue;
                }
                let Ok((id, Object::Dictionary(widget))) = source.dereference(entry) else {
                    continue;
                };
                if widget
                    .get_deref(b"Subtype", source)
                    .and_then(Object::as_name)
                    .ok()
                    == Some(b"Widget")
                {
                    fields.dropped += 1;
                    fields.original.extend(id);
                }
            }
        }
    }
    if instructions.page_operation && fields.dropped > 0 {
        return Err("Cannot retain every form field while splitting pages".into());
    }
    let report = SplitGraphReport {
        accessibility_tags_removed: matches!(instructions.catalog, SplitCatalog::Source)
            && source.catalog()?.has(b"StructTreeRoot") && !catalog.has(b"StructTreeRoot"),
        signatures_detached: detach.as_ref().is_some_and(|d| d.signed),
        xfa_dropped: detach.as_ref().is_some_and(|d| d.xfa),
        dropped_links,
    };
    for page in pages {
        if page.preserve_page {
            for entry in source_annotation_entries(source, page.source_id)? {
                if let Ok((Some(id), original)) = source.dereference(&entry) {
                    if target.objects.get(&id) == Some(original) {
                        // No reason to emit a new version of an unchanged annotation.
                        target.objects.remove(&id);
                    }
                }
            }
        }
        target.set_object(page.id, page.page);
    }
    target.set_object(catalog_id, Object::Dictionary(catalog));
    if matches!(instructions.catalog, SplitCatalog::Assembly) {
        let previous = target.trailer.remove(b"Prev");
        target.trailer = dictionary! {"Root" => catalog_id};
        if let Some(previous) = previous {
            target.trailer.set("Prev", previous);
            // Explicit nulls stop readers inheriting Info/ID from an old trailer.
            target.trailer.set("Info", Object::Null);
            target.trailer.set("ID", Object::Null);
        }
    }
    stamp_split_info(source, target, instructions)?;
    Ok((page_origins, fields, report))
}

/// Full-rewrite `split-pages` through the shared indexed writer, preserving
/// source real spellings, exact f64 output boxes, and range-backed stream data.
#[cfg(test)]
pub(crate) fn write_split_pages_full<S: ByteSource, W: Write>(
    source: SourcePdf<S>,
    instructions: &SplitPagesFile,
    output: W,
) -> Result<(u32, bool, W)> {
    let (pages, report, output) = write_split_pages_full_report(source, instructions, output, &mut |_,_| Ok(()))?;
    Ok((pages, report.accessibility_tags_removed, output))
}

pub(crate) fn write_split_pages_full_report<S: ByteSource, W: Write>(
    mut source: SourcePdf<S>,
    instructions: &SplitPagesFile,
    output: W,
    progress: &mut dyn FnMut(u32,u32) -> Result<()>,
) -> Result<(u32, SplitGraphReport, W)> {
    let mut source_doc = std::mem::take(&mut source.document);
    let source_pages = source_doc.get_pages();
    let packed = packs_objects([&source_doc]);
    for instruction in &instructions.pages {
        if instruction
            .outputs
            .iter()
            .any(|out| out.content_transform.is_some())
        {
            let page_number = split_source_page_number(instruction.source_page_index)?;
            let source_page_id = resolve_page_id(&source_pages, page_number)?;
            if let Ok(annots) = source_doc
                .get_dictionary(source_page_id)
                .and_then(|page| page.get(b"Annots"))
                .cloned()
            {
                source.read_streams_into(
                    &mut source_doc,
                    &annots,
                    |_| false,
                    MAX_ENCODED_PDF_BYTES,
                )?;
            }
        }
    }
    let mut unread = HashSet::new();
    for id in source.stream_ids() {
        if let Some(Object::Stream(stream)) = source_doc.objects.get_mut(&id) {
            if stream.content.is_empty() {
                stream.start_position = Some(0);
                unread.insert(id);
            }
        }
    }
    let mut target = Document::with_version(source_doc.version.clone());
    target.max_id = source_doc.max_id;
    target.trailer = source_doc.trailer.clone();
    let mut target_reals = HashMap::new();
    let kept_pages = instructions
        .pages
        .iter()
        .filter_map(|page| u32::try_from(page.source_page_index).ok()?.checked_add(1))
        .collect::<HashSet<_>>();
    let removed = objects_reached_by_pages(
        &source_doc,
        source_pages
            .iter()
            .filter(|(number, _)| !kept_pages.contains(number))
            .map(|(_, id)| *id),
    );
    let (page_origins, fields, report) = build_split_output(
        &source_doc,
        Some(source.reals()),
        &mut target,
        &mut target_reals,
        instructions,
        Some(&source as StructuralSource),
        Some(&unread),
        progress,
    )?;
    let subset = matches!(instructions.catalog, SplitCatalog::Source)
        && (fields.dropped > 0 || kept_pages.len() < source_pages.len());
    let original = subset
        .then(|| fields.original_answers(&source_doc))
        .transpose()?;
    for (id, object) in source_doc.objects {
        if !matches!(object, Object::Null) {
            target.objects.entry(id).or_insert(object);
        }
    }
    // References in a full Split keep source ids, including shared answer streams.
    let omitted = match original {
        Some(original) => fields.omitted_answers(&mut target, original, Some)?,
        None => HashSet::new(),
    };
    let output_pages = target.get_pages().into_values().collect::<Vec<_>>();
    prune_removed_page_resources(&mut target, &output_pages, &removed, |id, stream| {
        source
            .with_bytes(id, stream, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
            .ok()
            .map(std::borrow::Cow::into_owned)
    });
    target.prune_objects();
    verify_omitted_answers(&target, &omitted)?;
    let pages = u32::try_from(target.get_pages().len())?;
    if matches!(instructions.catalog, SplitCatalog::Source) {
        target
            .trailer
            .set("ID", file_identifiers(None, &pages.to_le_bytes())?);
    }
    let total = u32::try_from(instructions.pages.len())?;
    if instructions.page_operation { progress(total,total)?; }
    let written = write_like_sources(
        &target,
        packed,
        |id| source.stream_range(id),
        |id, path, value| {
            lookup_real_spelling(&target_reals, id, path, value).or_else(|| {
                if let Some(&src_page) = page_origins.get(&id) {
                    if id != src_page && matches!(path_first_key(path), Some(b"MediaBox" | b"CropBox")) {
                        return None;
                    }
                    return source.spelling(src_page, path, value);
                }
                source.spelling(id, path, value)
            })
        },
        output,
    )?;
    if instructions.page_operation { progress(total,total)?; }
    Ok((pages, report, written))
}

pub(crate) fn split_annotation_matrix(transform: Option<SplitContentTransform>) -> [f64; 6] {
    transform.map_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], |transform| {
        [
            transform.scale,
            0.0,
            0.0,
            transform.scale,
            transform.translate_x,
            transform.translate_y,
        ]
    })
}

type PendingSplitAnnotations = Vec<(usize, ObjectId, Dictionary)>;

pub(crate) fn allocate_split_annotations(
    source: &Document,
    target: &mut Document,
    pages: &mut [SplitOutputPage],
    page_operation: bool,
    poll: &mut dyn FnMut() -> Result<()>,
) -> Result<(SplitAnnotationMap, PendingSplitAnnotations)> {
    let mut copies = SplitAnnotationMap::new();
    let mut pending = Vec::new();
    let mut listed_by_page: HashMap<ObjectId, (HashSet<ObjectId>, PdfRect, i64)> = HashMap::new();
    let mut original_owners = HashMap::new();
    for index in 0..pages.len() {
        poll()?;
        let output = &pages[index];
        let entries = source_annotation_entries(source, output.source_id)?;
        if page_operation && entries.iter().any(|entry| entry.as_dict().is_ok_and(|dict|
            dict.get_deref(b"Subtype", source).and_then(Object::as_name).ok() == Some(b"Widget")
                || [b"IRT".as_slice(), b"Parent", b"Popup"].iter().any(|key| dict.has(key))
        )) {
            return Err("Cannot retain a direct annotation or field relationship while splitting pages".into());
        }
        if page_operation {
            for entry in &entries {
                if let Ok((Some(id), _)) = source.dereference(entry) {
                    if original_owners.insert(id, output.source_id).is_some_and(|owner| owner != output.source_id) {
                        return Err("Cannot retain an annotation shared across different source pages while splitting pages".into());
                    }
                }
            }
        }
        if output.preserve_page {
            for entry in entries {
                let Some((Some(id), annotation)) = source.dereference(&entry).ok()
                    .and_then(|(id, object)| Some((id, object.as_dict().ok()?.clone()))) else {
                    continue;
                };
                let copies = copies.entry(id).or_default();
                if copies.is_empty() {
                    copies.push((output.id, id));
                    pending.push((index, id, annotation));
                }
            }
            continue;
        }
        let mut kept = Vec::with_capacity(entries.len());
        let page_context = if entries.is_empty() {
            None
        } else {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                listed_by_page.entry(output.source_id)
            {
                slot.insert((
                    crate::annotation_threads::page_listed_annotation_ids(
                        source,
                        output.source_id,
                    )?,
                    resolve_page_view(source, output.source_id)?,
                    resolve_page_rotation(source, output.source_id)?,
                ));
            }
            listed_by_page.get(&output.source_id)
        };
        for (slot, entry) in entries.into_iter().enumerate() {
            let Some((source_id, mut annotation)) = source
                .dereference(&entry)
                .ok()
                .and_then(|(id, object)| Some((id, object.as_dict().ok()?.clone())))
            else {
                kept.push(entry);
                continue;
            };
            let (listed, source_view, source_rotation) = page_context.expect("non-empty entries");
            if !crate::annotation_threads::keep_split_annotation(
                source,
                pages,
                index,
                &annotation,
                listed,
                *source_view,
                *source_rotation,
                page_operation,
            )? {
                continue;
            }
            let copy_id = if let Some(source_id) = source_id {
                let copies = copies.entry(source_id).or_default();
                if let Some((_, id)) = copies.iter().find(|(page, _)| *page == output.id) {
                    kept.push(Object::Reference(*id));
                    continue;
                }
                let id = target.new_object_id();
                copies.push((output.id, id));
                id
            } else {
                target.new_object_id()
            };
            if let Ok(subtype) = annotation.get(b"Subtype") {
                annotation.set("Subtype", source.resolved(subtype)?.clone());
            }
            annotation.set(SOURCE_ANNOTATION_SLOT, i64::try_from(slot)?);
            kept.push(Object::Reference(copy_id));
            pending.push((index, copy_id, annotation));
        }
        let page = &mut pages[index].page;
        if page.has(b"Annots") {
            page.set("Annots", kept);
        }
    }
    if page_operation {
        let mut replacements = HashMap::new();
        for (&source_id, copies) in &mut copies {
            if let [(_, id)] = copies.as_mut_slice() {
                if *id != source_id {
                    replacements.insert(*id, source_id);
                    *id = source_id;
                }
            }
        }
        for (_, id, _) in &mut pending {
            if let Some(replacement) = replacements.get(id) { *id = *replacement; }
        }
        for page in pages.iter_mut().filter(|p| !p.preserve_page) {
            if let Ok(Object::Array(annots)) = page.page.get_mut(b"Annots") {
                for annotation in annots {
                    if let Ok(id) = annotation.as_reference() {
                        if let Some(replacement) = replacements.get(&id) { *annotation = Object::Reference(*replacement); }
                    }
                }
            }
        }
    }
    Ok((copies, pending))
}
