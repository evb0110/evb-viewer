use super::*;

pub(crate) const FULL_POSTCONDITION_AUDIT: bool = false;

#[cfg(test)]
pub(crate) fn validate_appended_revision_postconditions(
    document: &(impl PdfObjectSource + OutlineProvenanceSource),
    mutations: &NativeMutationsFile,
    modified_at: &str,
) -> Result<()> {
    validate_appended_revision_postconditions_with_page_ids(document, mutations, modified_at, None)
}

#[derive(Default)]
struct PageNamedAnnotations {
    text_by_name: BTreeMap<String, Vec<(usize, ObjectId)>>,
    freetext_by_name: HashMap<String, Vec<(usize, ObjectId)>>,
    markup_by_name: HashMap<String, Vec<(usize, String, ObjectId)>>,
}

struct PageAnnotationEntry {
    refs: Vec<ObjectId>,
    ref_counts: HashMap<ObjectId, usize>,
    named: Option<PageNamedAnnotations>,
}

#[derive(Default)]
pub(crate) struct PageAnnotationIndex {
    pages: HashMap<ObjectId, PageAnnotationEntry>,
}

impl PageAnnotationIndex {
    fn entry(
        &mut self,
        document: &impl PdfObjectSource,
        page_id: ObjectId,
    ) -> Result<&mut PageAnnotationEntry> {
        match self.pages.entry(page_id) {
            std::collections::hash_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let annots = get_page_annots(document, page_id)?;
                let mut refs = Vec::new();
                let mut ref_counts = HashMap::new();
                for object_id in annots
                    .iter()
                    .filter_map(|object| object.as_reference().ok())
                {
                    refs.push(object_id);
                    *ref_counts.entry(object_id).or_insert(0) += 1;
                }
                Ok(entry.insert(PageAnnotationEntry {
                    refs,
                    ref_counts,
                    named: None,
                }))
            }
        }
    }

    pub(crate) fn contains_ref(
        &mut self,
        document: &impl PdfObjectSource,
        page_id: ObjectId,
        object_id: ObjectId,
    ) -> Result<bool> {
        Ok(self
            .entry(document, page_id)?
            .ref_counts
            .contains_key(&object_id))
    }

    pub(crate) fn ref_count(
        &mut self,
        document: &impl PdfObjectSource,
        page_id: ObjectId,
        object_id: ObjectId,
    ) -> Result<usize> {
        Ok(self
            .entry(document, page_id)?
            .ref_counts
            .get(&object_id)
            .copied()
            .unwrap_or(0))
    }

    fn named_entry(
        &mut self,
        document: &impl PdfObjectSource,
        page_id: ObjectId,
    ) -> Result<&PageNamedAnnotations> {
        let entry = self.entry(document, page_id)?;
        let refs = &entry.refs;
        Ok(entry.named.get_or_insert_with(|| {
            let mut named = PageNamedAnnotations::default();
            for (slot, &object_id) in refs.iter().enumerate() {
                let Ok(dict) = document.dictionary(object_id) else {
                    continue;
                };
                let Some(name) = read_annotation_name(dict) else {
                    continue;
                };
                match annotation_subtype(dict).as_str() {
                    "text" => {
                        named
                            .text_by_name
                            .entry(name)
                            .or_default()
                            .push((slot, object_id));
                    }
                    "freetext" => {
                        named
                            .freetext_by_name
                            .entry(name)
                            .or_default()
                            .push((slot, object_id));
                    }
                    _ => {
                        if let Some(markup_subtype) = canonical_markup_subtype(dict) {
                            named.markup_by_name.entry(name).or_default().push((
                                slot,
                                markup_subtype,
                                object_id,
                            ));
                        }
                    }
                }
            }
            named
        }))
    }

    pub(crate) fn matching_text_note_refs(
        &mut self,
        document: &impl PdfObjectSource,
        page_id: ObjectId,
        note_name: &str,
        created_at: Option<u64>,
    ) -> Result<Vec<ObjectId>> {
        let named = self.named_entry(document, page_id)?;
        let mut matched: Vec<(usize, ObjectId)> = Vec::new();
        if let Some(entries) = named.text_by_name.get(note_name) {
            matched.extend_from_slice(entries);
        }
        if let Some(stripped) = note_name.strip_prefix("evb-note:") {
            if let Some(entries) = named.text_by_name.get(stripped) {
                matched.extend_from_slice(entries);
            }
        }
        let prefixed = format!("evb-note:{note_name}");
        if let Some(entries) = named.text_by_name.get(&prefixed) {
            matched.extend_from_slice(entries);
        }
        let requested_key = note_name.strip_prefix("evb-note:").unwrap_or(note_name);
        match created_at.filter(|value| *value > 0) {
            Some(ts) => {
                let legacy_exact = format!("evb-note:{requested_key}:created:{ts}");
                if let Some(entries) = named.text_by_name.get(&legacy_exact) {
                    matched.extend_from_slice(entries);
                }
            }
            None => {
                let legacy_prefix = format!("evb-note:{requested_key}:created:");
                for (candidate_name, entries) in named.text_by_name.range(legacy_prefix.clone()..) {
                    if !candidate_name.starts_with(&legacy_prefix) {
                        break;
                    }
                    matched.extend_from_slice(entries);
                }
            }
        }
        matched.sort_unstable_by_key(|&(slot, _)| slot);
        matched.dedup_by_key(|&mut (slot, _)| slot);
        Ok(matched.into_iter().map(|(_, id)| id).collect())
    }

    pub(crate) fn matching_freetext_refs(
        &mut self,
        document: &impl PdfObjectSource,
        page_id: ObjectId,
        expected_name: &str,
    ) -> Result<Vec<ObjectId>> {
        let named = self.named_entry(document, page_id)?;
        let mut matched: Vec<(usize, ObjectId)> = Vec::new();
        if let Some(entries) = named.freetext_by_name.get(expected_name) {
            matched.extend_from_slice(entries);
        }
        if let Some(stripped) = expected_name.strip_prefix("evb-freetext:") {
            if let Some(entries) = named.freetext_by_name.get(stripped) {
                matched.extend_from_slice(entries);
            }
        }
        let prefixed = format!("evb-freetext:{expected_name}");
        if let Some(entries) = named.freetext_by_name.get(&prefixed) {
            matched.extend_from_slice(entries);
        }
        matched.sort_unstable_by_key(|&(slot, _)| slot);
        matched.dedup_by_key(|&mut (slot, _)| slot);
        Ok(matched.into_iter().map(|(_, id)| id).collect())
    }

    pub(crate) fn matching_markup_refs(
        &mut self,
        document: &impl PdfObjectSource,
        page_id: ObjectId,
        subtype: &str,
        expected_name: &str,
    ) -> Result<Vec<ObjectId>> {
        let named = self.named_entry(document, page_id)?;
        let mut matched: Vec<(usize, ObjectId)> = Vec::new();
        let mut collect = |key: &str| {
            if let Some(entries) = named.markup_by_name.get(key) {
                for (slot, entry_subtype, object_id) in entries {
                    if entry_subtype == subtype {
                        matched.push((*slot, *object_id));
                    }
                }
            }
        };
        collect(expected_name);
        if let Some(stripped) = expected_name.strip_prefix("evb-markup:") {
            collect(stripped);
        }
        let prefixed = format!("evb-markup:{expected_name}");
        collect(&prefixed);
        matched.sort_unstable_by_key(|&(slot, _)| slot);
        matched.dedup_by_key(|&mut (slot, _)| slot);
        Ok(matched.into_iter().map(|(_, id)| id).collect())
    }
}

pub(crate) fn validate_appended_revision_postconditions_with_page_ids(
    document: &(impl PdfObjectSource + OutlineProvenanceSource),
    mutations: &NativeMutationsFile,
    modified_at: &str,
    located_pages: Option<&LocatedPages>,
) -> Result<()> {
    let mut page_annots = PageAnnotationIndex::default();
    validate_note_text_document_postconditions(document, &mutations.updates, modified_at)?;
    validate_note_geometry_document_postconditions_with_index(
        document,
        &mutations.geometry_updates,
        &mutations.text_boxes,
        modified_at,
        located_pages,
        &mut page_annots,
    )?;
    for notes in [&mutations.notes, &mutations.free_text_notes] {
        validate_text_note_document_postconditions_with_index(
            document,
            notes,
            modified_at,
            located_pages,
            &mut page_annots,
        )?;
    }
    validate_text_box_document_postconditions_with_index(
        document,
        &mutations.text_boxes,
        modified_at,
        &mut page_annots,
    )?;
    validate_annotation_delete_document_postconditions(document, &mutations.deletes)?;
    validate_page_rotation_document_postconditions(
        document,
        &mutations.page_rotations,
        located_pages,
    )?;
    validate_page_crop_document_postconditions(
        document,
        &mutations.page_crops,
        &mutations.page_crop_removals,
        located_pages,
    )?;
    if let Some(page_labels) = &mutations.page_labels {
        if mutations.continuation.as_ref().is_some_and(|continuation| {
            continuation.family == NativeMutationContinuationFamily::PageLabels
        }) {
            validate_page_labels_fragment_postconditions(document, page_labels)?;
        } else {
            validate_page_labels_document_postconditions(document, page_labels)?;
        }
    }
    if let Some(bookmarks) = &mutations.bookmarks {
        if let Some(continuation) = mutations.continuation.as_ref().filter(|continuation| {
            continuation.family == NativeMutationContinuationFamily::Bookmarks
        }) {
            validate_bookmarks_fragment_postconditions(
                document,
                bookmarks,
                &continuation.bookmark_path,
                located_pages,
            )?;
        } else {
            validate_bookmarks_document_postconditions(document, bookmarks, located_pages)?;
        }
    }
    if let Some(opening_page) = &mutations.opening_page {
        validate_opening_page_document_postconditions(document, opening_page, located_pages)?;
    }
    if let Some(shapes) = &mutations.shapes {
        validate_shapes_document_postconditions(document, shapes)?;
    }
    if let Some(markup) = &mutations.markup {
        validate_markup_document_postconditions_with_index(document, markup, &mut page_annots)?;
    }
    validate_placed_image_document_postconditions(
        document,
        &mutations.placed_images,
        placed_image_chunk_index(mutations),
        modified_at,
    )?;
    validate_placed_image_geometry_postconditions(
        document,
        &mutations.placed_image_geometry_updates,
        modified_at,
    )
}

fn validate_page_rotation_document_postconditions(
    document: &impl PdfObjectSource,
    rotations: &[PageRotationMutation],
    located_pages: Option<&LocatedPages>,
) -> Result<()> {
    if rotations.is_empty() {
        return Ok(());
    }
    let pages = PageLookup::new(document, located_pages)?;
    for rotation in rotations {
        let page_number = rotation
            .page_index
            .checked_add(1)
            .ok_or("Page rotation index is outside the supported range")?;
        let page_id = pages.page_id(document, page_number)?;
        let direct_rotation = document.dictionary(page_id)?.get(b"Rotate")?.as_i64()?;
        let normalized_direct_rotation = normalize_page_rotation(direct_rotation);
        if direct_rotation != normalized_direct_rotation
            || resolve_page_rotation(document, page_id)? != normalized_direct_rotation
        {
            return Err(
                format!("Page rotation postcondition failed for page {page_number}").into(),
            );
        }
    }
    Ok(())
}

fn validate_page_crop_document_postconditions(
    document: &impl PdfObjectSource,
    crops: &[PageCropMutation],
    crop_removals: &[u32],
    located_pages: Option<&LocatedPages>,
) -> Result<()> {
    if crops.is_empty() && crop_removals.is_empty() {
        return Ok(());
    }
    let pages = PageLookup::new(document, located_pages)?;
    for crop in crops {
        let page_number = crop
            .page_index
            .checked_add(1)
            .ok_or("Page crop index is outside the supported range")?;
        let page_id = pages.page_id(document, page_number)?;
        validate_page_crop_box_postcondition(
            document,
            page_number,
            page_id,
            CropRevisionExpectation::Margins(crop.margins()),
        )?;
    }
    for &page_index in crop_removals {
        let page_number = page_index
            .checked_add(1)
            .ok_or("Page crop removal index is outside the supported range")?;
        let page_id = pages.page_id(document, page_number)?;
        validate_page_crop_box_postcondition(
            document,
            page_number,
            page_id,
            CropRevisionExpectation::RestoreMediaBox,
        )?;
    }
    Ok(())
}

/// Compare a rewritten annotation with its source while ignoring keys owned
/// by the mutation. This is used by conversion tests and is intentionally
/// small enough to reuse for other annotation migrations.
#[cfg(test)]
pub(crate) fn assert_unowned_keys_unchanged(
    before: &Dictionary,
    after: &Dictionary,
    owned_keys: &[&[u8]],
) -> Result<()> {
    let owned = owned_keys.iter().copied().collect::<HashSet<_>>();
    let mut keys = HashSet::new();
    keys.extend(before.iter().map(|(key, _)| key.to_vec()));
    keys.extend(after.iter().map(|(key, _)| key.to_vec()));
    for key in keys {
        if owned.contains(key.as_slice()) {
            continue;
        }
        if before.get(key.as_slice()).ok() != after.get(key.as_slice()).ok() {
            return Err(format!(
                "Annotation key /{} changed outside the mutation-owned set",
                String::from_utf8_lossy(&key)
            )
            .into());
        }
    }
    Ok(())
}

pub(crate) fn validate_note_text_document_postconditions(
    document: &impl PdfObjectSource,
    updates: &[NoteTextUpdate],
    modified_at: &str,
) -> Result<()> {
    for update in updates {
        let target_id = (update.object_number, update.generation_number);
        let target_dict = document.dictionary(target_id)?;
        validate_annotation_text_fields_with_intent(
            target_dict,
            &update.text,
            modified_at,
            "target annotation",
            update.text_changed,
        )?;

        if let Ok(Object::Dictionary(popup_dict)) = target_dict.get(b"Popup") {
            validate_annotation_text_fields_with_intent(
                popup_dict,
                &update.text,
                modified_at,
                "embedded popup",
                update.text_changed,
            )?;
        }
        if let Some(popup_id) = note_popup_ref(document, target_dict) {
            let popup_dict = document.dictionary(popup_id)?;
            validate_annotation_text_fields_with_intent(
                popup_dict,
                &update.text,
                modified_at,
                "popup annotation",
                update.text_changed,
            )?;
        }

        if annotation_subtype(target_dict) == "popup" {
            if let Ok(Object::Dictionary(parent_dict)) = target_dict.get(b"Parent") {
                validate_annotation_text_fields_with_intent(
                    parent_dict,
                    &update.text,
                    modified_at,
                    "embedded popup parent",
                    update.text_changed,
                )?;
            }
            if let Some(parent_id) = annotation_related_ref(target_dict, b"Parent") {
                let parent_dict = document.dictionary(parent_id)?;
                validate_annotation_text_fields_with_intent(
                    parent_dict,
                    &update.text,
                    modified_at,
                    "popup parent annotation",
                    update.text_changed,
                )?;
            }
        }
    }
    Ok(())
}

fn validate_note_geometry_document_postconditions_with_index(
    document: &impl PdfObjectSource,
    updates: &[NoteGeometryUpdate],
    text_boxes: &[TextBoxMutation],
    modified_at: &str,
    located_pages: Option<&LocatedPages>,
    page_annots: &mut PageAnnotationIndex,
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let page_resolver = PageLookup::new(document, located_pages)?;
    for update in updates {
        let page_number = update
            .page_index
            .checked_add(1)
            .ok_or("Invalid note geometry page index")?;
        let page_id = page_resolver.page_id(document, page_number)?;
        let page_view = resolve_page_view(document, page_id)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let target_id = (update.object_number, update.generation_number);
        let target = resolve_note_target(document, target_id)?;
        let target_dict = document.dictionary(target.annotation_id)?;
        let target_subtype = annotation_subtype(target_dict);
        if target_subtype != "text" && target_subtype != "freetext" {
            return Err("Note geometry target has an unsupported subtype".into());
        }
        let target_modified_at = note_geometry_target_modified_at(
            target.annotation_id,
            target_dict,
            text_boxes,
            modified_at,
        );
        validate_annotation_modified_at(
            target_dict,
            &target_modified_at,
            "Note geometry annotation",
        )?;
        let expected_rect = if target_subtype == "text" {
            text_note_pdf_rect(update.marker_rect, page_view, page_rotation)?
        } else {
            marker_rect_to_pdf_rect(update.marker_rect, page_view, page_rotation)?
        };
        if !page_annots.contains_ref(document, page_id, target.annotation_id)? {
            return Err("Note geometry target is missing from destination page Annots".into());
        }
        let actual_rect = parse_rect(target_dict.get(b"Rect")?)?;
        let actual_rect = if target_subtype == "freetext" && target_dict.has(b"EVBTextGeometry") {
            crate::text_box_font::stored_editor_geometry(
                document,
                target_dict,
                actual_rect,
                document
                    .resolved(target_dict.get(b"Rotate").unwrap_or(&Object::Integer(0)))?
                    .as_i64()?,
                page_rotation,
            )?
            .0
        } else {
            actual_rect
        };
        validate_rect_approximately(actual_rect, expected_rect, "Note geometry annotation Rect")?;
        if target_dict
            .get(b"P")
            .ok()
            .and_then(|object| object.as_reference().ok())
            .is_some_and(|target_page_id| target_page_id != page_id)
        {
            return Err("Note geometry annotation /P did not match destination page".into());
        }

        if let Ok(Object::Dictionary(popup_dict)) = target_dict.get(b"Popup") {
            validate_annotation_modified_at(
                popup_dict,
                modified_at,
                "Note geometry embedded Popup",
            )?;
            validate_rect_approximately(
                parse_rect(popup_dict.get(b"Rect")?)?,
                expected_rect,
                "Note geometry embedded Popup Rect",
            )?;
        }
        if let Some(popup_id) = target.popup_ref {
            if !page_annots.contains_ref(document, page_id, popup_id)? {
                return Err("Note geometry Popup is missing from destination page Annots".into());
            }
            let popup_dict = document.dictionary(popup_id)?;
            if annotation_subtype(popup_dict) != "popup" {
                return Err("Note geometry Popup has the wrong subtype".into());
            }
            validate_annotation_modified_at(popup_dict, modified_at, "Note geometry Popup")?;
            validate_rect_approximately(
                parse_rect(popup_dict.get(b"Rect")?)?,
                expected_rect,
                "Note geometry Popup Rect",
            )?;
            // A popup may leave out its parent, but must not name another one.
            if annotation_related_ref(popup_dict, b"Parent")
                .is_some_and(|parent_id| parent_id != target.annotation_id)
            {
                return Err("Note geometry Popup Parent did not reference its target".into());
            }
            if popup_dict
                .get(b"P")
                .ok()
                .and_then(|object| object.as_reference().ok())
                .is_some_and(|popup_page_id| popup_page_id != page_id)
            {
                return Err("Note geometry Popup /P did not match destination page".into());
            }
        }
    }
    Ok(())
}

fn note_geometry_target_modified_at(
    target_id: ObjectId,
    target_dict: &Dictionary,
    text_boxes: &[TextBoxMutation],
    modified_at: &str,
) -> String {
    text_boxes
        .iter()
        .find(|editor| {
            let annotation_id_matches = editor
                .annotation_id
                .as_deref()
                .and_then(parse_pdf_object_ref)
                == Some(target_id);
            let stable_name_matches = editor.annotation_id.is_none()
                && read_annotation_name(target_dict).is_some_and(|actual_name| {
                    annotation_names_match(&actual_name, &text_box_name(editor), &["evb-freetext:"])
                });
            annotation_id_matches || stable_name_matches
        })
        .map(|editor| shape_pdf_date(editor.modified_at, modified_at))
        .unwrap_or_else(|| modified_at.to_string())
}

fn validate_text_note_document_postconditions_with_index(
    document: &impl PdfObjectSource,
    notes: &[TextNote],
    modified_at: &str,
    located_pages: Option<&LocatedPages>,
    page_annots: &mut PageAnnotationIndex,
) -> Result<()> {
    if notes.is_empty() {
        return Ok(());
    }

    let page_resolver = PageLookup::new(document, located_pages)?;
    for note in notes {
        let page_number = note
            .page_index
            .checked_add(1)
            .ok_or("Invalid FreeText note page index")?;
        let page_id = page_resolver.page_id(document, page_number)?;
        let page_view = resolve_page_view(document, page_id)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let expected_rect = text_note_pdf_rect(note.marker_rect, page_view, page_rotation)?;
        let note_name = replayable_free_text_note_name(note);
        let matching_refs =
            page_annots.matching_text_note_refs(document, page_id, &note_name, note.created_at)?;

        if matching_refs.len() != 1 {
            return Err(format!(
                "Expected exactly one Text annotation named {note_name}, found {}",
                matching_refs.len()
            )
            .into());
        }

        let annot_ref = matching_refs[0];
        let annot_dict = document.dictionary(annot_ref)?;
        if annotation_subtype(annot_dict) != "text" {
            return Err("Text note annotation has the wrong subtype".into());
        }
        if annot_dict
            .get(b"Name")
            .ok()
            .and_then(|object| object.as_name().ok())
            != Some(b"Note")
        {
            return Err("Text note annotation has the wrong icon name".into());
        }
        validate_annotation_text_fields_with_intent(
            annot_dict,
            &note.text,
            modified_at,
            "Text note",
            note.text_changed,
        )?;
        validate_optional_author(annot_dict, note.author.as_deref(), "Text note")?;
        let actual_name = annot_dict
            .get(b"NM")
            .ok()
            .and_then(pdf_string_to_text)
            .ok_or("Text note annotation is missing NM")?;
        if !text_note_delete_name_matches(&actual_name, &note_name, note.created_at) {
            return Err("Text note annotation NM did not match requested note name".into());
        }
        if annot_dict
            .get(b"CreationDate")
            .ok()
            .and_then(pdf_string_to_text)
            .is_none()
        {
            return Err("Text note annotation is missing CreationDate".into());
        }
        if document.requires_pdf_2_0_note_appearance() {
            if !has_valid_normal_appearance(document, annot_dict) {
                return Err("PDF 2.0 text note annotation is missing a valid normal AP".into());
            }
        } else if annot_dict.get(b"AP").is_ok() {
            return Err("Text note annotation unexpectedly contains AP".into());
        }
        validate_rect_approximately(
            parse_rect(annot_dict.get(b"Rect")?)?,
            expected_rect,
            "Text note annotation Rect",
        )?;
        if annot_dict
            .get(b"P")
            .ok()
            .and_then(|object| object.as_reference().ok())
            != Some(page_id)
        {
            return Err("Text note annotation /P did not match its page".into());
        }
        let popup_ref = annotation_related_ref(annot_dict, b"Popup")
            .ok_or("Text note annotation is missing Popup")?;
        if !page_annots.contains_ref(document, page_id, popup_ref)? {
            return Err("Text note popup is missing from page Annots".into());
        }
        let popup_dict = document.dictionary(popup_ref)?;
        validate_popup_annotation_fields(popup_dict, note, expected_rect, modified_at, annot_ref)?;
        if popup_dict
            .get(b"P")
            .ok()
            .and_then(|object| object.as_reference().ok())
            != Some(page_id)
        {
            return Err("Text note Popup /P did not match its page".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_placed_image_document_postconditions(
    document: &impl PdfObjectSource,
    images: &[PlacedImage],
    chunk_index: u32,
    modified_at: &str,
) -> Result<()> {
    if images.is_empty() {
        return Ok(());
    }

    let pages = PageLookup::new(document, document.located_pages())?;
    for (index, image) in images.iter().enumerate() {
        let page_number = image
            .page_index
            .checked_add(1)
            .ok_or("Invalid placed image page index")?;
        let page_id = pages.page_id(document, page_number)?;
        let page_view = resolve_page_view(document, page_id)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let expected_geometry = placed_image_geometry(image, page_view, page_rotation)?;
        let expected_name = placed_image_annotation_name(image, index, chunk_index, modified_at);
        let stamp = resolve_placed_image_target(document, page_id, image, &expected_name)?
            .ok_or("Saved image target is missing")?;
        validate_placed_image_annotation(
            document,
            stamp,
            &expected_name,
            expected_geometry.rect,
            modified_at,
        )?;
        let validated = validate_stamp_image_graph(
            document,
            document.dictionary(stamp)?,
            page_view,
            page_rotation,
        )
        .map_err(|error| format!("Saved image appearance is invalid: {error}"))?;
        let (appearance, image_ref) = (validated.appearance_id, validated.image_id);
        let stream = document.object(image_ref)?.as_stream()?;
        let (byte_length, sha256) = placed_raster_source_identity(document, stream)?;
        if byte_length != image.byte_length || !sha256.eq_ignore_ascii_case(&image.sha256) {
            return Err("Saved image payload differs from the request".into());
        }
        validate_placed_image_transform(document, appearance, image_ref, &expected_geometry)?;
        validate_placed_image_rotation_metadata(document.dictionary(stamp)?, &expected_geometry)?;
        if image.author.is_some() {
            validate_optional_author(
                document.dictionary(stamp)?,
                image.author.as_deref(),
                "Placed image",
            )?;
        }
    }
    Ok(())
}

pub(crate) fn validate_placed_image_geometry_postconditions(
    document: &impl PdfObjectSource,
    updates: &[PlacedImageGeometryUpdate],
    modified_at: &str,
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let pages = PageLookup::new(document, document.located_pages())?;
    for update in updates {
        let page_id = pages.page_id(
            document,
            update
                .page_index
                .checked_add(1)
                .ok_or("Invalid image page")?,
        )?;
        let probe = placed_image_geometry_probe(update);
        let name = update.stable_key.as_deref().unwrap_or_default();
        let stamp = resolve_placed_image_target(document, page_id, &probe, name)?
            .ok_or("Saved image geometry target is missing")?;
        let page_view = resolve_page_view(document, page_id)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let geometry = placed_image_geometry(&probe, page_view, page_rotation)?;
        validate_placed_image_annotation(document, stamp, name, geometry.rect, modified_at)?;
        let validated = validate_stamp_image_graph(
            document,
            document.dictionary(stamp)?,
            page_view,
            page_rotation,
        )
        .map_err(|error| format!("Saved image appearance is invalid: {error}"))?;
        let (appearance_ref, image_ref) = (validated.appearance_id, validated.image_id);
        if let Some(source) = &update.source_image {
            if validate_recovery_image(document, source)? != image_ref {
                return Err("Restored stamp references the wrong image".into());
            }
        }
        validate_placed_image_transform(document, appearance_ref, image_ref, &geometry)?;
        validate_placed_image_rotation_metadata(document.dictionary(stamp)?, &geometry)?;
        if update.author.is_some() {
            validate_optional_author(
                document.dictionary(stamp)?,
                update.author.as_deref(),
                "Placed image",
            )?;
        }
    }
    Ok(())
}

fn validate_placed_image_rotation_metadata(
    dict: &Dictionary,
    geometry: &PlacedImageGeometry,
) -> Result<()> {
    let authored = dict
        .get(b"EVBImageRotation")
        .ok()
        .and_then(pdf_string_to_text)
        .and_then(|value| value.parse::<f64>().ok());
    if authored != Some(geometry.source_rotation) {
        return Err("Placed image authored rotation differs from the request".into());
    }
    Ok(())
}

fn validate_placed_image_transform(
    document: &impl PdfObjectSource,
    appearance_ref: ObjectId,
    image_ref: ObjectId,
    geometry: &PlacedImageGeometry,
) -> Result<()> {
    let actual = document.object(appearance_ref)?.as_stream()?;
    let expected =
        build_placed_image_appearance_stream(image_ref, geometry, &format!("Im{}", image_ref.0));
    for key in [b"BBox".as_slice(), b"Matrix"] {
        if !equivalent_shape_field(document, &actual.dict, &expected.dict, key)? {
            return Err("Placed image appearance geometry differs from the request".into());
        }
    }
    let bytes = decompressed_stream_with_limit(actual, 1024 * 1024)?;
    if bytes != expected.content {
        return Err("Placed image appearance transform differs from the request".into());
    }
    Ok(())
}

pub(crate) fn validate_placed_image_annotation(
    document: &impl PdfObjectSource,
    object_id: ObjectId,
    expected_name: &str,
    expected_rect: PdfRect,
    modified_at: &str,
) -> Result<()> {
    let dict = document.dictionary(object_id)?;
    if annotation_subtype(dict) != "stamp" {
        return Err("Placed image annotation has the wrong subtype".into());
    }
    let actual_name = dict
        .get(b"NM")
        .ok()
        .and_then(pdf_string_to_text)
        .ok_or("Placed image annotation is missing NM")?;
    if !placed_image_names_match(&actual_name, expected_name) {
        return Err("Placed image annotation NM did not match requested name".into());
    }
    let modified = dict
        .get(b"M")
        .ok()
        .and_then(pdf_string_to_text)
        .ok_or("Placed image annotation is missing modification timestamp")?;
    if modified != modified_at {
        return Err("Placed image annotation modification timestamp did not match".into());
    }
    let actual_rect = parse_rect(dict.get(b"Rect")?)?;
    validate_rect_approximately(actual_rect, expected_rect, "Placed image annotation Rect")?;
    validate_placed_image_appearance(document, dict)?;
    Ok(())
}

pub(crate) fn validate_placed_image_appearance(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> Result<()> {
    let ap_dict = match dict.get(b"AP")? {
        Object::Dictionary(dictionary) => dictionary,
        Object::Reference(reference) => document.dictionary(*reference)?,
        _ => return Err("Placed image annotation AP must be a dictionary".into()),
    };
    let normal_ref = ap_dict.get(b"N")?.as_reference()?;
    let appearance = document.object(normal_ref)?;
    if !matches!(appearance, Object::Stream(_)) {
        return Err("Placed image appearance must be a stream".into());
    }
    Ok(())
}

fn keeps_absent_rich_only_contents(
    dict: &Dictionary,
    expected_text: &str,
    text_changed: Option<bool>,
) -> bool {
    text_changed == Some(false)
        && expected_text.is_empty()
        && dict.has(b"RC")
        && matches!(dict.get(b"Contents"), Err(_) | Ok(Object::Null))
}

pub(crate) fn validate_annotation_text_fields_with_intent(
    dict: &Dictionary,
    expected_text: &str,
    modified_at: &str,
    label: &str,
    text_changed: Option<bool>,
) -> Result<()> {
    if !keeps_absent_rich_only_contents(dict, expected_text, text_changed) {
        let contents = dict
            .get(b"Contents")
            .ok()
            .and_then(pdf_string_to_text)
            .ok_or_else(|| format!("{label} is missing Contents"))?;
        if contents != expected_text {
            return Err(format!("{label} Contents did not match requested text").into());
        }
    }

    let modified = dict
        .get(b"M")
        .ok()
        .and_then(pdf_string_to_text)
        .ok_or_else(|| format!("{label} is missing modification timestamp"))?;
    if modified != modified_at {
        return Err(
            format!("{label} modification timestamp did not match requested timestamp").into(),
        );
    }
    Ok(())
}

fn validate_annotation_modified_at(
    dict: &Dictionary,
    modified_at: &str,
    label: &str,
) -> Result<()> {
    let modified = dict
        .get(b"M")
        .ok()
        .and_then(pdf_string_to_text)
        .ok_or_else(|| format!("{label} is missing modification timestamp"))?;
    if modified != modified_at {
        return Err(
            format!("{label} modification timestamp did not match requested timestamp").into(),
        );
    }
    Ok(())
}

pub(crate) fn validate_popup_annotation_fields(
    dict: &Dictionary,
    note: &TextNote,
    expected_rect: PdfRect,
    modified_at: &str,
    expected_parent: ObjectId,
) -> Result<()> {
    if annotation_subtype(dict) != "popup" {
        return Err("FreeText popup has the wrong subtype".into());
    }
    validate_annotation_text_fields_with_intent(
        dict,
        &note.text,
        modified_at,
        "FreeText popup",
        note.text_changed,
    )?;
    validate_optional_author(dict, note.author.as_deref(), "FreeText popup")?;
    if annotation_related_ref(dict, b"Parent") != Some(expected_parent) {
        return Err("FreeText popup Parent did not reference the FreeText annotation".into());
    }
    let actual_rect = parse_rect(dict.get(b"Rect")?)?;
    validate_rect_approximately(actual_rect, expected_rect, "FreeText popup Rect")?;
    Ok(())
}

pub(crate) fn validate_optional_author(
    dict: &Dictionary,
    expected_author: Option<&str>,
    label: &str,
) -> Result<()> {
    let expected_author = expected_author.unwrap_or("");
    let actual_author = dict
        .get(b"T")
        .ok()
        .and_then(pdf_string_to_text)
        .ok_or_else(|| format!("{label} is missing author"))?;
    if actual_author != expected_author {
        return Err(format!("{label} author did not match requested author").into());
    }
    Ok(())
}

pub(crate) fn validate_appearance(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> Result<()> {
    let ap_dict = match dict.get(b"AP")? {
        Object::Dictionary(dictionary) => dictionary,
        Object::Reference(reference) => document.dictionary(*reference)?,
        _ => return Err("Annotation AP must be a dictionary".into()),
    };
    let normal_ref = ap_dict.get(b"N")?.as_reference()?;
    document.object(normal_ref)?;
    Ok(())
}

pub(crate) fn validate_rect_approximately(
    actual: PdfRect,
    expected: PdfRect,
    label: &str,
) -> Result<()> {
    const EPSILON: f64 = 0.01;
    if (actual.x1 - expected.x1).abs() > EPSILON
        || (actual.y1 - expected.y1).abs() > EPSILON
        || (actual.x2 - expected.x2).abs() > EPSILON
        || (actual.y2 - expected.y2).abs() > EPSILON
    {
        return Err(format!("{label} did not match requested marker geometry").into());
    }
    Ok(())
}

pub(crate) fn resolve_dictionary_object<'a>(
    document: &'a impl PdfObjectSource,
    object: &'a Object,
    label: &str,
) -> Result<&'a Dictionary> {
    match object {
        Object::Dictionary(dictionary) => Ok(dictionary),
        Object::Reference(object_id) => Ok(document.dictionary(*object_id)?),
        _ => Err(format!("{label} must be a dictionary").into()),
    }
}

fn validate_raw_page_labels_nums(
    document: &impl PdfObjectSource,
    nums: &[Object],
    total_pages: u32,
) -> Result<Vec<PageLabelRange>> {
    if total_pages == 0 {
        return Err("PageLabels postcondition requires a positive page count".into());
    }
    if !nums.len().is_multiple_of(2) {
        return Err("PageLabels Nums must contain key/value pairs".into());
    }
    let max_key = i64::from(total_pages - 1);
    let mut prev_key: Option<i64> = None;
    let mut parsed = Vec::with_capacity(nums.len() / 2);
    for pair in nums.chunks_exact(2) {
        let raw_key = pair[0]
            .as_i64()
            .map_err(|_| "PageLabels Nums key must be an integer")?;
        if raw_key < 0 || raw_key > max_key {
            return Err(format!(
                "PageLabels emitted key {raw_key} exceeds valid page range 0..={max_key}"
            )
            .into());
        }
        if prev_key.is_some_and(|prev| raw_key <= prev) {
            return Err("PageLabels Nums keys must be strictly ascending".into());
        }
        prev_key = Some(raw_key);
        let range = resolve_dictionary_object(document, &pair[1], "PageLabel")?;
        if let Ok(kind) = range.get(b"Type") {
            if kind.as_name()? != b"PageLabel" {
                return Err("PageLabels dictionary has invalid /Type".into());
            }
        }
        let style = match range.get(b"S") {
            Ok(value) => {
                let name = value.as_name()?;
                if !matches!(name, b"D" | b"R" | b"r" | b"A" | b"a") {
                    return Err("PageLabels dictionary has invalid /S style".into());
                }
                Some(String::from_utf8_lossy(name).into_owned())
            }
            Err(_) => None,
        };
        let prefix = match range.get(b"P") {
            Ok(value) => lopdf::decode_text_string(value)?,
            Err(_) => String::new(),
        };
        let start_number = match range.get(b"St") {
            Ok(value) => {
                let raw = value
                    .as_i64()
                    .map_err(|_| "PageLabels /St must be an integer")?;
                if raw < 1 {
                    return Err("PageLabels /St must be positive".into());
                }
                u32::try_from(raw).map_err(|_| "PageLabels /St is out of bounds")?
            }
            Err(_) => 1,
        };
        parsed.push(PageLabelRange {
            start_page: raw_key as u32 + 1,
            style,
            prefix,
            start_number,
        });
    }
    Ok(parsed)
}

fn effective_label_tuple(
    ranges: &[PageLabelRange],
    page_1based: u32,
) -> (Option<String>, String, u32) {
    let matched = ranges
        .iter()
        .filter(|range| range.start_page <= page_1based)
        .max_by_key(|range| range.start_page);
    match matched {
        Some(range) => {
            let number = if range.style.is_some() {
                range
                    .start_number
                    .saturating_add(page_1based - range.start_page)
            } else {
                1
            };
            (range.style.clone(), range.prefix.clone(), number)
        }
        None => (Some("D".to_string()), String::new(), page_1based),
    }
}

fn validate_requested_page_label_bounds(page_labels: &PageLabelsMutation) -> Result<()> {
    if page_labels.total_pages == 0 {
        return Err("PageLabels postcondition requires a positive page count".into());
    }
    for range in &page_labels.ranges {
        if range.start_page == 0 || range.start_page > page_labels.total_pages {
            return Err(format!(
                "PageLabels requested startPage {} is outside 1..={}",
                range.start_page, page_labels.total_pages
            )
            .into());
        }
    }
    Ok(())
}

pub(crate) fn validate_opening_page_document_postconditions(
    document: &impl PdfObjectSource,
    opening_page: &OpeningPageMutation,
    located_pages: Option<&LocatedPages>,
) -> Result<()> {
    if opening_page.total_pages == 0 {
        return Err("Opening-page postcondition requires a positive page count".into());
    }
    let catalog = document.dictionary(document.root_id()?)?;
    let Some(page_index) = opening_page.page_index.filter(|&index| index > 0) else {
        if catalog.get(b"OpenAction").is_ok() {
            return Err("OpenAction should be removed for default opening page".into());
        }
        return Ok(());
    };
    if page_index >= opening_page.total_pages {
        return Err(format!(
            "Opening-page requested index {page_index} is outside 0..{}",
            opening_page.total_pages
        )
        .into());
    }
    let expected_page_id =
        PageLookup::new(document, located_pages)?.page_id(document, page_index + 1)?;
    let open_action = document.resolved(catalog.get(b"OpenAction")?)?;
    let items = open_action
        .as_array()
        .map_err(|_| "OpenAction postcondition expected destination array")?;
    if items.len() != 5
        || items[0] != Object::Reference(expected_page_id)
        || items[1].as_name().ok() != Some(b"XYZ")
        || !items[2].is_null()
        || !items[3].is_null()
        || !items[4].is_null()
    {
        return Err("OpenAction destination did not match requested opening page".into());
    }
    Ok(())
}

pub(crate) fn validate_page_labels_document_postconditions(
    document: &impl PdfObjectSource,
    page_labels: &PageLabelsMutation,
) -> Result<()> {
    validate_requested_page_label_bounds(page_labels)?;
    let catalog = document.dictionary(document.root_id()?)?;
    if is_implicit_default_page_labels(&page_labels.ranges, page_labels.total_pages) {
        if catalog.get(b"PageLabels").is_ok() {
            return Err("PageLabels should be removed for implicit default labels".into());
        }
        return Ok(());
    }

    let dict = resolve_dictionary_object(document, catalog.get(b"PageLabels")?, "PageLabels")?;
    let nums = dict.get(b"Nums")?.as_array()?;
    let emitted = validate_raw_page_labels_nums(document, nums, page_labels.total_pages)?;
    let expected_ranges = normalize_page_label_ranges(&page_labels.ranges, page_labels.total_pages);
    if nums.len() != expected_ranges.len() * 2 {
        return Err("PageLabels Nums length did not match requested ranges".into());
    }
    for (objects, expected) in nums.chunks_exact(2).zip(&expected_ranges) {
        validate_page_label_entry(objects, expected)?;
    }
    // Independently compare effective labels on boundary and tail pages against
    // the raw requested ranges (using last-wins dedup without clamping).
    let mut requested_by_page = BTreeMap::new();
    for range in &page_labels.ranges {
        requested_by_page.insert(range.start_page, range.clone());
    }
    let requested_sorted: Vec<PageLabelRange> = requested_by_page.into_values().collect();
    let mut check_pages = std::collections::BTreeSet::from([1u32, page_labels.total_pages]);
    for range in emitted.iter().chain(&requested_sorted) {
        check_pages.insert(range.start_page);
        if range.start_page > 1 {
            check_pages.insert(range.start_page - 1);
        }
    }
    for page in check_pages {
        if effective_label_tuple(&emitted, page) != effective_label_tuple(&requested_sorted, page) {
            return Err(format!("PageLabels effective label mismatch on page {page}").into());
        }
    }
    Ok(())
}

fn validate_page_label_entry(objects: &[Object], expected: &PageLabelRange) -> Result<()> {
    if objects[0].as_i64()? != i64::from(expected.start_page.saturating_sub(1)) {
        return Err("PageLabels range start did not match the requested page".into());
    }
    let range = objects[1].as_dict()?;
    match expected.style.as_deref() {
        Some(style) if range.get(b"S")?.as_name()? == style.as_bytes() => {}
        Some(_) => return Err("PageLabels range style did not match the request".into()),
        None if range.get(b"S").is_err() => {}
        None => return Err("PageLabels range unexpectedly retained a style".into()),
    }
    if expected.prefix.is_empty() {
        if range.get(b"P").is_ok() {
            return Err("PageLabels range unexpectedly retained a prefix".into());
        }
    } else if range.get(b"P")?.as_str()? != encode_pdf_text_string(&expected.prefix) {
        return Err("PageLabels range prefix did not match the request".into());
    }
    if expected.style.is_some() && expected.start_number > 1 {
        if range.get(b"St")?.as_i64()? != i64::from(expected.start_number) {
            return Err("PageLabels range start number did not match the request".into());
        }
    } else if range.get(b"St").is_ok() {
        return Err("PageLabels range unexpectedly retained a start number".into());
    }
    Ok(())
}

pub(crate) fn validate_page_labels_fragment_postconditions(
    document: &impl PdfObjectSource,
    page_labels: &PageLabelsMutation,
) -> Result<()> {
    validate_requested_page_label_bounds(page_labels)?;
    let catalog = document.dictionary(document.root_id()?)?;
    let dict = resolve_dictionary_object(document, catalog.get(b"PageLabels")?, "PageLabels")?;
    let nums = dict.get(b"Nums")?.as_array()?;
    let _emitted = validate_raw_page_labels_nums(document, nums, page_labels.total_pages)?;
    let expected_ranges = normalize_page_label_ranges(&page_labels.ranges, page_labels.total_pages);
    // A continuation writes no default page 1 range.
    let skip = usize::from(page_labels.ranges.iter().all(|range| range.start_page > 1));
    for expected in expected_ranges.iter().skip(skip) {
        let start = i64::from(expected.start_page.saturating_sub(1));
        let Some(objects) = nums
            .chunks_exact(2)
            .find(|objects| objects[0].as_i64().ok() == Some(start))
        else {
            return Err("PageLabels continuation range was not retained".into());
        };
        validate_page_label_entry(objects, expected)?;
    }
    Ok(())
}

pub(crate) fn validate_bookmarks_document_postconditions(
    document: &(impl PdfObjectSource + OutlineProvenanceSource),
    bookmarks: &BookmarksMutation,
    located_pages: Option<&LocatedPages>,
) -> Result<()> {
    let catalog = document.dictionary(document.root_id()?)?;
    let normalized = normalize_mutation_bookmark_entries(
        &bookmarks.items,
        bookmarks.total_pages,
        &bookmarks.untitled_label,
    );
    if normalized.is_empty() {
        if catalog.get(b"Outlines").is_ok() {
            return Err("Outlines should be removed for an empty bookmark mutation".into());
        }
        return Ok(());
    }

    let outlines_id = catalog.get(b"Outlines")?.as_reference()?;
    let outlines = document.dictionary(outlines_id)?;
    if outlines.get(b"Count")?.as_i64()? != i64::try_from(count_bookmark_items(&normalized))? {
        return Err("Outlines Count did not match requested bookmarks".into());
    }
    let first = outlines.get(b"First")?.as_reference()?;
    let last = outlines.get(b"Last")?.as_reference()?;
    let proven = any_bookmark_has_source_action(&normalized)
        .then(|| document.proven_outline_items())
        .flatten();
    validate_bookmark_level(
        document,
        &PageLookup::new(document, located_pages)?,
        proven.as_deref(),
        &normalized,
        outlines_id,
        first,
        last,
        None,
    )
}

fn resolve_bookmark_parent_postcondition(
    document: &impl PdfObjectSource,
    outlines_id: ObjectId,
    path: &[u32],
) -> Result<ObjectId> {
    path.iter().try_fold(outlines_id, |parent_id, index| {
        outline_level_item_at(document, parent_id, *index)
    })
}

fn validate_bookmarks_fragment_postconditions(
    document: &(impl PdfObjectSource + OutlineProvenanceSource),
    bookmarks: &BookmarksMutation,
    bookmark_path: &[u32],
    located_pages: Option<&LocatedPages>,
) -> Result<()> {
    let catalog = document.dictionary(document.root_id()?)?;
    let outlines_id = catalog.get(b"Outlines")?.as_reference()?;
    let parent_id = resolve_bookmark_parent_postcondition(document, outlines_id, bookmark_path)?;
    let normalized = normalize_mutation_bookmark_entries(
        &bookmarks.items,
        bookmarks.total_pages,
        &bookmarks.untitled_label,
    );
    if normalized.is_empty() {
        return Ok(());
    }
    let parent = document.dictionary(parent_id)?;
    let last = parent.get(b"Last")?.as_reference()?;
    let mut first = last;
    // The fragment is one outline level. Descendants are validated recursively
    // by `validate_bookmark_level`, but they are not part of this level's
    // Prev/Next chain.
    for _ in 1..normalized.len() {
        first = document.dictionary(first)?.get(b"Prev")?.as_reference()?;
    }
    let previous = document
        .dictionary(first)?
        .get(b"Prev")
        .ok()
        .and_then(|value| value.as_reference().ok());
    let proven = any_bookmark_has_source_action(&normalized)
        .then(|| document.proven_outline_items())
        .flatten();
    validate_bookmark_level(
        document,
        &PageLookup::new(document, located_pages)?,
        proven.as_deref(),
        &normalized,
        parent_id,
        first,
        last,
        previous,
    )
}

fn validate_bookmark_level(
    document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    proven: Option<&HashSet<ObjectId>>,
    items: &[MutationBookmarkEntry],
    parent_id: ObjectId,
    first: ObjectId,
    last: ObjectId,
    initial_previous: Option<ObjectId>,
) -> Result<()> {
    let mut current = Some(first);
    let mut previous = initial_previous;
    for item in items {
        let object_id = current.ok_or("Outline chain ended before all bookmarks were validated")?;
        let bookmark = document.dictionary(object_id)?;
        if bookmark.get(b"Parent")?.as_reference()? != parent_id {
            return Err("Bookmark parent did not match its outline level".into());
        }
        match previous {
            Some(previous_id) if bookmark.get(b"Prev")?.as_reference()? == previous_id => {}
            Some(_) => return Err("Bookmark Prev link did not match its sibling".into()),
            None if bookmark.get(b"Prev").is_err() => {}
            None => return Err("First bookmark unexpectedly contained a Prev link".into()),
        }
        if bookmark.get(b"Title")?.as_str()? != encode_pdf_text_string(&item.title) {
            return Err("Bookmark title did not match the request".into());
        }
        validate_bookmark_destination(document, page_resolver, proven, bookmark, item)?;

        if item.items.is_empty() {
            if bookmark.get(b"First").is_ok()
                || bookmark.get(b"Last").is_ok()
                || bookmark.get(b"Count").is_ok()
            {
                return Err("Leaf bookmark unexpectedly contained child links".into());
            }
        } else {
            let child_first = bookmark.get(b"First")?.as_reference()?;
            let child_last = bookmark.get(b"Last")?.as_reference()?;
            if bookmark.get(b"Count")?.as_i64()?
                != i64::try_from(count_bookmark_items(&item.items))?
            {
                return Err("Bookmark child count did not match the request".into());
            }
            validate_bookmark_level(
                document,
                page_resolver,
                proven,
                &item.items,
                object_id,
                child_first,
                child_last,
                None,
            )?;
        }

        previous = Some(object_id);
        current = bookmark.get(b"Next").and_then(Object::as_reference).ok();
    }
    if current.is_some() {
        return Err("Outline chain contained more bookmarks than requested".into());
    }
    if previous != Some(last) {
        return Err("Outline Last link did not match the final requested bookmark".into());
    }
    Ok(())
}

pub(crate) fn validate_shapes_document_postconditions(
    document: &impl PdfObjectSource,
    shapes: &ShapesMutation,
) -> Result<()> {
    assert_mutation_page_count(document, shapes.total_pages, "Shape mutation")?;
    let deleted_refs = collect_deleted_shape_refs(shapes);
    let expected_stable_keys: HashSet<String> = shapes
        .shapes
        .iter()
        .filter_map(|shape| normalize_managed_shape_stable_key(shape.stable_key.as_deref()))
        .collect();
    let mut found_stable_keys = HashSet::new();
    let mut refs_by_key: HashMap<(ObjectId, String), Vec<ObjectId>> = HashMap::new();
    let mut refs_by_page: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let page_resolver = PageLookup::new(document, document.located_pages())?;
    let mut touched_page_ids = HashSet::new();
    for shape in &shapes.shapes {
        let page_number = shape
            .page_index
            .checked_add(1)
            .ok_or("Invalid shape page index")?;
        touched_page_ids.insert(page_resolver.page_id(document, page_number)?);
    }
    for annotation_id in &deleted_refs.annotation_ids {
        let Some(annotation_id) = parse_pdf_object_ref(annotation_id) else {
            continue;
        };
        let Some(page_id) = annotation_page_id(document, annotation_id) else {
            continue;
        };
        touched_page_ids.insert(page_id);
    }

    let mut validate_page = |page_id| {
        for object in get_page_annots(document, page_id)? {
            let Ok(object_id) = object.as_reference() else {
                continue;
            };
            let annotation_id = format_pdf_object_ref(object_id);
            if deleted_refs.annotation_ids.contains(&annotation_id) {
                return Err("Deleted shape annotation is still referenced from page Annots".into());
            }
            let Ok(dict) = document.dictionary(object_id) else {
                continue;
            };
            refs_by_page.entry(page_id).or_default().push(object_id);
            if let Some(stable_key) = read_shape_stable_key(dict) {
                refs_by_key
                    .entry((page_id, stable_key.clone()))
                    .or_default()
                    .push(object_id);
                if deleted_refs.stable_keys.contains(&stable_key) {
                    return Err(
                        "Deleted stable-key shape is still referenced from page Annots".into(),
                    );
                }
                if expected_stable_keys.contains(&stable_key) {
                    found_stable_keys.insert(stable_key);
                }
            }
        }
        Ok(())
    };
    if FULL_POSTCONDITION_AUDIT {
        PageTreeResolver::new(document)?.for_each_page_id(document, &mut validate_page)?;
    } else {
        for page_id in touched_page_ids {
            validate_page(page_id)?;
        }
    }
    for stable_key in expected_stable_keys {
        if !found_stable_keys.contains(&stable_key) {
            return Err(format!("Saved shape stable key {stable_key} was not found").into());
        }
    }
    for shape in &shapes.shapes {
        let page_id = page_resolver.page_id(
            document,
            shape
                .page_index
                .checked_add(1)
                .ok_or("Invalid shape page")?,
        )?;
        let stable_key = normalize_managed_shape_stable_key(shape.stable_key.as_deref());
        let requested_ref = shape
            .annotation_id
            .as_deref()
            .and_then(parse_pdf_object_ref);
        let matches = if let Some(key) = stable_key {
            refs_by_key
                .get(&(page_id, key))
                .cloned()
                .unwrap_or_default()
        } else if let Some(reference) = requested_ref {
            refs_by_page
                .get(&page_id)
                .into_iter()
                .flatten()
                .filter(|id| **id == reference)
                .copied()
                .collect()
        } else {
            let view = resolve_page_view(document, page_id)?;
            let rotation = resolve_page_rotation(document, page_id)?;
            refs_by_page
                .get(&page_id)
                .into_iter()
                .flatten()
                .filter(|id| {
                    document.dictionary(**id).is_ok_and(|dict| {
                        validate_shape_semantics(document, dict, shape, view, rotation).is_ok()
                    })
                })
                .copied()
                .collect()
        };
        if matches.len() != 1 {
            return Err("Saved shape identity is missing or ambiguous".into());
        }
        validate_shape_semantics(
            document,
            document.dictionary(matches[0])?,
            shape,
            resolve_page_view(document, page_id)?,
            resolve_page_rotation(document, page_id)?,
        )?;
    }
    Ok(())
}

pub(crate) fn validate_shape_semantics(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    shape: &ShapeAnnotation,
    view: PdfRect,
    rotation: i64,
) -> Result<()> {
    if shape.author.is_some() {
        validate_optional_author(dict, shape.author.as_deref(), "Shape")?;
    }
    let mut expected = create_shape_annotation_dict(shape, view, rotation, "")?;
    // Preserve admitted imported rectangles extending beyond the crop box.
    if matches!(shape.shape_type.as_str(), "rectangle" | "circle") {
        expected.set("Rect", dict.get(b"Rect")?.clone());
        set_rect_shape_fields(
            &mut expected,
            shape,
            view,
            rotation,
            read_shape_annotation_rect(document, dict),
        )?;
    }
    for key in [
        b"Subtype".as_slice(),
        b"Rect",
        b"L",
        b"Vertices",
        b"InkList",
        b"C",
        b"IC",
        b"CA",
        b"LE",
        b"BS",
    ] {
        if !equivalent_shape_field(document, dict, &expected, key)? {
            return Err(format!(
                "Saved shape /{} differs from the request",
                String::from_utf8_lossy(key)
            )
            .into());
        }
    }
    validate_saved_shape_style(document, dict, shape)
}

pub(crate) fn validate_markup_target(
    document: &impl PdfObjectSource,
    object_id: ObjectId,
    target_subtype: &str,
    color: Option<&str>,
    opacity: Option<f64>,
    contents: Option<(&str, Option<bool>)>,
    author: Option<&str>,
) -> Result<()> {
    let dict = document.dictionary(object_id)?;
    let actual_subtype = canonical_markup_subtype(dict)
        .ok_or("Text-markup target is no longer a markup annotation")?;
    if actual_subtype != target_subtype {
        return Err("Text-markup target subtype did not match requested rewrite".into());
    }
    if let Some(expected_color) = resolve_hint_target_color(target_subtype, color) {
        let actual_color = read_markup_color(document, dict)
            .ok_or("Text-markup target is missing color after rewrite")?;
        if actual_color != expected_color {
            return Err("Text-markup target color did not match requested rewrite".into());
        }
    }
    if let Some(expected_opacity) = opacity {
        let actual_opacity = dict
            .get(b"CA")
            .ok()
            .and_then(|object| document.resolved(object).ok())
            .and_then(|object| object_to_f64(object).ok());
        if actual_opacity.is_none_or(|actual| (actual - expected_opacity).abs() > 0.01) {
            return Err("Text-markup target opacity did not match requested value".into());
        }
    }
    if let Some(expected_author) = author {
        let actual_author = dict
            .get(b"T")
            .ok()
            .and_then(|object| document.resolved(object).ok())
            .and_then(pdf_string_to_text);
        if actual_author.as_deref() != Some(expected_author) {
            return Err("Text-markup target author did not match requested value".into());
        }
    }
    if let Some((expected_contents, text_changed)) = contents {
        validate_markup_contents(document, dict, expected_contents, text_changed)?;
    }
    if target_subtype != "Highlight" && read_markup_quad_points(document, dict).is_none() {
        return Err("Text-markup target is missing QuadPoints after rewrite".into());
    }
    Ok(())
}

fn validate_markup_contents(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    expected_contents: &str,
    text_changed: Option<bool>,
) -> Result<()> {
    let validate_contents = |dictionary: &Dictionary, label: &str| -> Result<()> {
        if keeps_absent_rich_only_contents(dictionary, expected_contents, text_changed) {
            return Ok(());
        }
        let actual_contents = dictionary
            .get(b"Contents")
            .ok()
            .and_then(pdf_string_to_text)
            .ok_or_else(|| format!("{label} is missing Contents"))?;
        if actual_contents != expected_contents {
            return Err(format!("{label} Contents did not match requested text").into());
        }
        Ok(())
    };

    validate_contents(dict, "Text-markup target")?;
    if let Ok(Object::Dictionary(popup_dict)) = dict.get(b"Popup") {
        validate_contents(popup_dict, "embedded popup")?;
    }
    if let Some(popup_id) = note_popup_ref(document, dict) {
        let popup_dict = document.dictionary(popup_id)?;
        validate_contents(popup_dict, "popup annotation")?;
    }
    if annotation_subtype(dict) == "popup" {
        if let Ok(Object::Dictionary(parent_dict)) = dict.get(b"Parent") {
            validate_contents(parent_dict, "embedded popup parent")?;
        }
        if let Some(parent_id) = annotation_related_ref(dict, b"Parent") {
            let parent_dict = document.dictionary(parent_id)?;
            validate_contents(parent_dict, "popup parent annotation")?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn validate_markup_document_postconditions(
    document: &impl PdfObjectSource,
    markup: &MarkupMutation,
) -> Result<()> {
    let mut page_annots = PageAnnotationIndex::default();
    validate_markup_document_postconditions_with_index(document, markup, &mut page_annots)
}

fn validate_markup_document_postconditions_with_index(
    document: &impl PdfObjectSource,
    markup: &MarkupMutation,
    page_annots: &mut PageAnnotationIndex,
) -> Result<()> {
    let page_resolver = PageLookup::new(document, document.located_pages())?;
    for hint in &markup.hints {
        match hint.annotation_id.as_deref().and_then(parse_pdf_object_ref) {
            Some(object_id) => {
                validate_markup_target(
                    document,
                    object_id,
                    &hint.subtype,
                    hint.color.as_deref(),
                    hint.opacity,
                    hint.contents
                        .as_deref()
                        .map(|text| (text, hint.text_changed)),
                    hint.author.as_deref(),
                )?;
                if read_markup_quad_points(document, document.dictionary(object_id)?).is_none() {
                    return Err("Text-markup target is missing QuadPoints after rewrite".into());
                }
                validate_appearance(document, document.dictionary(object_id)?)?;
            }
            None => {
                if is_new_markup_hint_data(hint) {
                    validate_new_markup_target(document, &page_resolver, hint, page_annots)?;
                }
            }
        }
    }
    Ok(())
}

fn validate_new_markup_target(
    document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    hint: &MarkupSubtypeHint,
    page_annots: &mut PageAnnotationIndex,
) -> Result<()> {
    let page_number = hint
        .page_index
        .checked_add(1)
        .ok_or("Invalid text-markup hint page index")?;
    let page_id = page_resolver.page_id(document, page_number)?;
    let expected_name = markup_annotation_name(hint)
        .ok_or("New text-markup annotation is missing a stable identity")?;
    let matching_refs =
        page_annots.matching_markup_refs(document, page_id, &hint.subtype, &expected_name)?;
    if matching_refs.len() != 1 {
        return Err(format!(
            "Expected exactly one text-markup annotation named {expected_name}, found {}",
            matching_refs.len()
        )
        .into());
    }

    let object_id = matching_refs[0];
    validate_markup_target(
        document,
        object_id,
        &hint.subtype,
        hint.color.as_deref(),
        hint.opacity
            .or_else(|| (hint.subtype == "Highlight").then_some(1.0)),
        hint.contents
            .as_deref()
            .map(|text| (text, hint.text_changed)),
        hint.author.as_deref(),
    )?;
    let page_view = resolve_page_view(document, page_id)?;
    let page_rotation = resolve_page_rotation(document, page_id)?;
    let (expected_quads, expected_rect) = markup_hint_pdf_quads(hint, page_view, page_rotation)?;
    let dict = document.dictionary(object_id)?;
    let actual_quads = read_markup_quad_points(document, dict)
        .ok_or("New text-markup annotation is missing QuadPoints")?;
    if actual_quads.len() != expected_quads.len()
        || actual_quads
            .iter()
            .zip(expected_quads.iter())
            .any(|(actual, expected)| (actual - expected).abs() > 0.01)
    {
        return Err(
            "New text-markup annotation QuadPoints did not match requested geometry".into(),
        );
    }
    let actual_rect = read_pdf_rect_from_dict(document, dict)
        .ok_or("New text-markup annotation is missing Rect")?;
    validate_rect_approximately(actual_rect, expected_rect, "Text-markup annotation Rect")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_annotation_index_matches_overlapping_legacy_created_delimiter() {
        let mut document = Document::with_version("1.7");
        let annot_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "NM" => Object::string_literal("evb-note:case:created:created:123"),
        });
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Annots" => vec![Object::Reference(annot_id)],
        });
        let mut index = PageAnnotationIndex::default();
        let matched = index
            .matching_text_note_refs(&document, page_id, "case:created", None)
            .expect("legacy prefix match should succeed");
        assert_eq!(matched, vec![annot_id]);
    }
}
