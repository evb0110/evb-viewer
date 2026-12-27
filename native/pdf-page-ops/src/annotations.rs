use super::*;
pub(crate) use crate::text_box_appearance::{
    build_text_box_appearance, fit_text_box, line_origin, patch_default_appearance,
    text_box_content, TextAlignment, TextSizePolicy,
};
use lopdf::dictionary;
use std::collections::hash_map::Entry;

/// PDF's standard sticky-note icon is a 20 point square. The mutation
/// protocol still carries the marker's normalized anchor, so the writer
/// expands that anchor into the physical icon rectangle on disk.
pub(crate) const TEXT_NOTE_ICON_SIZE_PT: f64 = 20.0;

pub(crate) struct NoteTarget {
    pub(crate) annotation_id: ObjectId,
    pub(crate) annotation_subtype: String,
    pub(crate) popup_ref: Option<ObjectId>,
    pub(crate) target_is_popup: bool,
}

pub(crate) fn ensure_nonzero_annotation_object_id(object_id: ObjectId, label: &str) -> Result<()> {
    if object_id.0 == 0 {
        return Err(format!("{label} must have a positive PDF object number").into());
    }
    Ok(())
}

pub(crate) fn ensure_annotation_editable_flags(
    document: &impl PdfObjectSource,
    object_id: ObjectId,
) -> Result<()> {
    let dict = document.dictionary(object_id)?;
    if crate::annotation_parse::annotation_is_restricted(document, dict)? {
        return Err(format!(
            "Annotation {}R{} has visibility or edit restrictions",
            object_id.0, object_id.1
        )
        .into());
    }
    Ok(())
}

/// The popup a note names. A reference to an object that is not in the file reads as `null` and
/// names none; one that was not loaded stays, so that writing it fails.
pub(crate) fn note_popup_ref(
    document: &impl PdfObjectSource,
    note: &Dictionary,
) -> Option<ObjectId> {
    annotation_related_ref(note, b"Popup")
        .filter(|id| !matches!(document.stored_object(*id), Some(Object::Null)))
}

pub(crate) fn resolve_note_target(
    document: &impl PdfObjectSource,
    target_id: ObjectId,
) -> Result<NoteTarget> {
    ensure_nonzero_annotation_object_id(target_id, "Note target")?;
    let target_dict = document.dictionary(target_id)?;
    let target_subtype = annotation_subtype(target_dict);
    if target_subtype == "popup" {
        let parent_id = annotation_related_ref(target_dict, b"Parent")
            .ok_or("Popup note target is missing its Parent reference")?;
        ensure_nonzero_annotation_object_id(parent_id, "Popup note parent target")?;
        let parent_dict = document.dictionary(parent_id)?;
        return Ok(NoteTarget {
            annotation_id: parent_id,
            annotation_subtype: annotation_subtype(parent_dict),
            popup_ref: Some(target_id),
            target_is_popup: true,
        });
    }

    Ok(NoteTarget {
        annotation_id: target_id,
        annotation_subtype: target_subtype,
        popup_ref: note_popup_ref(document, target_dict),
        target_is_popup: false,
    })
}

/// Scans every page for the one whose `/Annots` lists the note, trying a
/// targeted popup before its parent. Only a geometry move and a text update of
/// a legacy FreeText marker candidate need the page; other text updates do not.
pub(crate) fn find_note_target_page(
    document: &impl PdfObjectSource,
    target: &NoteTarget,
) -> Option<ObjectId> {
    target
        .popup_ref
        .filter(|_| target.target_is_popup)
        .and_then(|popup_id| find_annotation_page_from_annots(document, popup_id).ok())
        .or_else(|| find_annotation_page_from_annots(document, target.annotation_id).ok())
}

pub(crate) fn text_note_pdf_rect(
    marker_rect: MarkerRect,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<PdfRect> {
    // A quarter-turn swaps the normalized axes. Account for that swap so the
    // resulting PDF-space rectangle remains a 20 point square on rectangular
    // pages as well as square pages.
    let (width, height) = match normalize_page_rotation(page_rotation) {
        90 | 270 => (
            TEXT_NOTE_ICON_SIZE_PT / page_view.height(),
            TEXT_NOTE_ICON_SIZE_PT / page_view.width(),
        ),
        _ => (
            TEXT_NOTE_ICON_SIZE_PT / page_view.width(),
            TEXT_NOTE_ICON_SIZE_PT / page_view.height(),
        ),
    };
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || width > 1.0
        || height > 1.0
    {
        return Err("Text note icon does not fit within the PDF page dimensions".into());
    }

    // Expand around the marker's centre, keeping the icon inside the page.
    let anchor = MarkerRect {
        left: (marker_rect.left + (marker_rect.width - width) / 2.0).clamp(0.0, 1.0 - width),
        top: (marker_rect.top + (marker_rect.height - height) / 2.0).clamp(0.0, 1.0 - height),
        width,
        height,
    };
    marker_rect_to_pdf_rect(anchor, page_view, page_rotation)
}

fn text_note_pdf_rect_from_existing(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<PdfRect> {
    let existing_rect = parse_rect(document.resolved(dict.get(b"Rect")?)?)?;
    let marker_rect = pdf_rect_to_marker_rect(existing_rect, page_view, page_rotation)?;
    text_note_pdf_rect(marker_rect, page_view, page_rotation)
}

pub(crate) fn update_note_text(
    document: &mut impl PdfObjectStore,
    updates: &[NoteTextUpdate],
    modified_at: &str,
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let listing = AnnotationListing::new(document);
    let mut updated_count = 0;
    for update in updates {
        let target_id = (update.object_number, update.generation_number);
        ensure_nonzero_annotation_object_id(target_id, "Note text update target")?;
        if update_annotation_text_by_ref_with_intent(
            document,
            &listing,
            target_id,
            &update.text,
            modified_at,
            RichTextIntent::from_flag(update.text_changed),
        )? {
            updated_count += 1;
        }
    }
    if updated_count != updates.len() {
        return Err(format!(
            "Updated {updated_count} of {} requested note annotation(s)",
            updates.len()
        )
        .into());
    }
    Ok(())
}

fn find_annotation_page_from_annots(
    document: &impl PdfObjectSource,
    target_id: ObjectId,
) -> Result<ObjectId> {
    let lists_target = |page_id| {
        get_page_annots(document, page_id).map(|annots| {
            annots
                .iter()
                .any(|object| object.as_reference().ok() == Some(target_id))
        })
    };
    // The page the annotation names is checked first: a page-local load
    // holds that page but not the page tree.
    if let Some(page_id) = annotation_page_id(document, target_id) {
        if lists_target(page_id)? {
            return Ok(page_id);
        }
    }
    for page_id in document.page_ids().into_values() {
        if lists_target(page_id)? {
            return Ok(page_id);
        }
    }
    Err(format!(
        "Note geometry target {}R{} is not referenced from page Annots",
        target_id.0, target_id.1
    )
    .into())
}

fn set_annotation_geometry_dict(
    dict: &mut Dictionary,
    page_id: ObjectId,
    pdf_rect: PdfRect,
    modified_at: &str,
) {
    dict.set("Rect", rect_object(pdf_rect));
    dict.set("P", Object::Reference(page_id));
    set_annotation_modified_at(dict, modified_at);
}

fn remove_annotation_refs_from_page(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    refs: &[ObjectId],
) -> Result<bool> {
    let refs_to_remove: HashSet<ObjectId> = refs.iter().copied().collect();
    let annots = get_page_annots(document, page_id)?;
    let (filtered, removed) = filter_annots_without_refs(annots, &refs_to_remove);
    if removed {
        document
            .dictionary_mut(page_id)?
            .set("Annots", Object::Array(filtered));
    }
    Ok(removed)
}

pub(crate) fn update_note_geometry(
    document: &mut impl PdfObjectStore,
    updates: &[NoteGeometryUpdate],
    modified_at: &str,
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let listing = AnnotationListing::new(document);
    let located = document.located_pages().cloned();
    let page_resolver = PageLookup::new(document, located.as_ref())?;
    for update in updates {
        let target_id = (update.object_number, update.generation_number);
        ensure_nonzero_annotation_object_id(target_id, "Note geometry target")?;
        let target = resolve_note_target(document, target_id)?;
        if target.annotation_subtype != "text" && target.annotation_subtype != "freetext" {
            return Err(format!(
                "Note geometry target {}R{} is not a Text annotation",
                target_id.0, target_id.1
            )
            .into());
        }
        listing.ensure_annotation_editable(document, target.annotation_id)?;
        let source_page_id = find_note_target_page(document, &target)
            .ok_or("Note geometry target is not referenced from page Annots")?;
        let page_number = mutation_page_number(update.page_index)?;
        let destination_page_id = page_resolver.page_id(document, page_number)?;
        let page_view = resolve_page_view(document, destination_page_id)?;
        let page_rotation = resolve_page_rotation(document, destination_page_id)?;
        let source_page_view = resolve_page_view(document, source_page_id)?;
        let source_page_rotation = resolve_page_rotation(document, source_page_id)?;
        let marker_form = target.annotation_subtype == "freetext"
            && is_free_text_note_marker(
                document,
                document.dictionary(target.annotation_id)?,
                source_page_view,
                source_page_rotation,
            );
        let pdf_rect = if target.annotation_subtype == "text" || marker_form {
            text_note_pdf_rect(update.marker_rect, page_view, page_rotation)?
        } else {
            marker_rect_to_pdf_rect(update.marker_rect, page_view, page_rotation)?
        };

        let color = read_annotation_color(document, document.dictionary(target.annotation_id)?);
        let target_dict = document.dictionary_mut(target.annotation_id)?;
        let placement = (destination_page_id, pdf_rect, modified_at);
        let pdf_rect = place_note_target(target_dict, marker_form, placement, update);
        if marker_form {
            attach_pdf_2_0_note_appearance_to_object(document, target.annotation_id)?;
        } else if target.annotation_subtype == "text" {
            recolor_note_picture(document, target.annotation_id, color)?;
        }
        if let Some(popup_id) = target.popup_ref {
            let popup_dict = document.dictionary_mut(popup_id)?;
            set_annotation_geometry_dict(popup_dict, destination_page_id, pdf_rect, modified_at);
        }

        let refs: Vec<_> = std::iter::once(target.annotation_id)
            .chain(target.popup_ref)
            .collect();
        if source_page_id != destination_page_id {
            remove_annotation_refs_from_page(document, source_page_id, &refs)?;
        }
        append_annots_to_page(document, destination_page_id, &refs)?;
    }
    Ok(())
}

pub(crate) fn upsert_text_notes_with_counter<'a, I>(
    document: &mut impl PdfObjectStore,
    notes: I,
    modified_at: &str,
    annotation_visits: &mut usize,
    identity_bindings: &mut Option<&mut Vec<AnnotationIdentityBinding>>,
) -> Result<()>
where
    I: IntoIterator<Item = &'a TextNote>,
{
    let notes = notes.into_iter().collect::<Vec<_>>();
    if notes.is_empty() {
        return Ok(());
    }

    let located = document.located_pages().cloned();
    let page_resolver = PageLookup::new(document, located.as_ref())?;
    let mut note_pages = Vec::with_capacity(notes.len());
    let mut annotation_indexes = HashMap::new();
    for note in &notes {
        let page_number = mutation_page_number(note.page_index)?;
        let page_id = page_resolver.page_id(document, page_number)?;
        page_index(
            &mut annotation_indexes,
            document,
            page_id,
            annotation_visits,
        )?;
        note_pages.push(page_id);
    }

    let listing = std::cell::OnceCell::new();
    for (note, page_id) in notes.iter().zip(note_pages) {
        let page_view = resolve_page_view(document, page_id)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let pdf_rect = text_note_pdf_rect(note.marker_rect, page_view, page_rotation)?;
        let note_name = replayable_free_text_note_name(note);
        let existing = annotation_indexes
            .get(&page_id)
            .and_then(|index| index.first_text_note_named(&note_name));

        if let Some(annot_id) = existing {
            listing
                .get_or_init(|| AnnotationListing::new(document))
                .ensure_annotation_editable(document, annot_id)?;
            let (subtype, popup_ref, preserve_existing_ap) = {
                let annot_dict = document.dictionary(annot_id)?;
                let subtype = annotation_subtype(annot_dict);
                let preserve_existing_ap = document.requires_pdf_2_0_note_appearance()
                    && subtype == "text"
                    && has_valid_normal_appearance(document, annot_dict);
                (
                    subtype,
                    annotation_related_ref(annot_dict, b"Popup"),
                    preserve_existing_ap,
                )
            };
            let popup_ref = match popup_ref {
                Some(popup_ref) => popup_ref,
                None => document.new_object_id(),
            };
            let inline_popup =
                document
                    .dictionary(annot_id)
                    .ok()
                    .and_then(|dict| match dict.get(b"Popup") {
                        Ok(Object::Dictionary(popup)) => Some(popup.clone()),
                        _ => None,
                    });
            let note_fields = (*note, note_name.as_str(), pdf_rect, modified_at);
            rewrite_text_note(
                document.dictionary_mut(annot_id)?,
                subtype == "freetext",
                preserve_existing_ap,
                note_fields,
                (page_id, popup_ref),
            );
            if !preserve_existing_ap {
                attach_pdf_2_0_note_appearance_to_object(document, annot_id)?;
            }
            if document.stored_object(popup_ref).is_none() {
                let mut popup_dict = inline_popup.unwrap_or_else(|| {
                    build_popup_annotation_dict(note, pdf_rect, modified_at, annot_id)
                });
                set_popup_annotation_fields(&mut popup_dict, note, pdf_rect, modified_at, annot_id);
                popup_dict.set("P", Object::Reference(page_id));
                document.put_object(popup_ref, Object::Dictionary(popup_dict));
            } else {
                let popup_dict = document.dictionary_mut(popup_ref)?;
                set_popup_annotation_fields(popup_dict, note, pdf_rect, modified_at, annot_id);
                popup_dict.set("P", Object::Reference(page_id));
            }
            apply_annotation_root_and_popup_text_with_intent(
                document,
                annot_id,
                &note.text,
                modified_at,
                RichTextIntent::from_flag(note.text_changed),
            )?;
            annotation_indexes
                .get_mut(&page_id)
                .expect("Text note pages are indexed before mutation")
                .append_missing_refs(&[popup_ref]);
            continue;
        }

        let annot_ref = document.new_object_id();
        let popup_ref = document.new_object_id();
        if let Some(data) = note.recovery_data.as_deref() {
            let number = mutation_page_number(note.page_index)?;
            let notes = (annot_ref, popup_ref);
            let members = restore_note_recovery(document, data, notes, number, &page_resolver)?;
            for (member, page) in members {
                page_index(&mut annotation_indexes, document, page, annotation_visits)?
                    .append_missing_refs(&[member]);
            }
        }
        let note_fields = (*note, note_name.as_str(), pdf_rect, modified_at);
        write_text_note_pair(document, note_fields, page_id, (annot_ref, popup_ref))?;
        report_annotation_identity_binding(identity_bindings, &note.stable_key, annot_ref);
        annotation_indexes
            .get_mut(&page_id)
            .expect("Text note pages are indexed before mutation")
            .append_text_note(&note_name, annot_ref, popup_ref);
    }
    for (page_id, index) in annotation_indexes {
        write_page_annotation_index(document, page_id, index)?;
    }
    Ok(())
}

/// Report a newly created note or text box's durable identity so the caller
/// can refresh its object references after the save. Both writers identify
/// their annotations by stable key; the writer keeps no other canonical
/// identity.
fn report_annotation_identity_binding(
    identity_bindings: &mut Option<&mut Vec<AnnotationIdentityBinding>>,
    stable_key: &str,
    annot_ref: ObjectId,
) {
    append_annotation_identity_binding(identity_bindings, Some(stable_key), None, annot_ref);
}

/// The annotation index of a page, built and counted on first use.
fn page_index<'a>(
    indexes: &'a mut HashMap<ObjectId, PageAnnotationIndex>,
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    visits: &mut usize,
) -> Result<&'a mut PageAnnotationIndex> {
    Ok(match indexes.entry(page_id) {
        Entry::Occupied(index) => index.into_mut(),
        Entry::Vacant(entry) => {
            let (index, scanned) = build_page_annotation_index(document, page_id)?;
            *visits = visits.saturating_add(scanned);
            entry.insert(index)
        }
    })
}

pub(crate) fn upsert_text_boxes_with_counter(
    document: &mut impl PdfObjectStore,
    editors: &[TextBoxMutation],
    modified_at: &str,
    annotation_visits: &mut usize,
    identity_bindings: &mut Option<&mut Vec<AnnotationIdentityBinding>>,
) -> Result<()> {
    if editors.is_empty() {
        return Ok(());
    }
    let located = document.located_pages().cloned();
    let page_resolver = PageLookup::new(document, located.as_ref())?;
    let mut annotation_indexes = HashMap::new();
    let listing = std::cell::OnceCell::new();
    let mut fonts = crate::text_box_font::SharedFonts::default();
    for editor in editors {
        let page_number = mutation_page_number(editor.page_index)?;
        let page_id = page_resolver.page_id(document, page_number)?;
        page_index(
            &mut annotation_indexes,
            document,
            page_id,
            annotation_visits,
        )?;
        let page_view = resolve_page_view(document, page_id)?;
        let mut rect = validate_text_box_rect(editor, page_view)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let name = text_box_name(editor);
        let target = resolve_text_box_target(document, page_id, editor)?.or_else(|| {
            annotation_indexes
                .get(&page_id)
                .and_then(|index| index.first_free_text_named(&name))
        });
        if let Some(annotation_ref) = target {
            listing
                .get_or_init(|| AnnotationListing::new(document))
                .ensure_annotation_editable(document, annotation_ref)?;
        }
        if let Some(original) = &editor.original_appearance {
            let current = target
                .map(|id| document.dictionary(id).cloned())
                .transpose()?;
            let annotation_ref = match target {
                Some(target) => target,
                None => document.new_object_id(),
            };
            restore_text_box_recovery(
                document,
                original,
                annotation_ref,
                (page_id, page_rotation, rect),
                current.as_ref(),
                editor,
                modified_at,
            )?;
            if target.is_none() {
                report_annotation_identity_binding(
                    identity_bindings,
                    &editor.stable_key,
                    annotation_ref,
                );
                annotation_indexes
                    .get_mut(&page_id)
                    .expect("Text box page is indexed")
                    .append_free_text_without_popup(&name, annotation_ref);
            }
            continue;
        }
        let existing = target
            .map(|id| existing_text_box_values(document, id, editor, &mut rect))
            .transpose()?
            .or_else(|| {
                editor
                    .source
                    .as_ref()
                    .map(|source| (None, None, Some(source.frame(rect))))
            });
        let frame = existing.as_ref();
        let appearance =
            build_text_box_appearance(document, editor, rect, page_rotation, &mut fonts, frame)?;
        if let Some(annotation_ref) = target {
            take_in_contents(document, annotation_ref)?;
            let dict = document.dictionary_mut(annotation_ref)?;
            set_text_box_fields(
                dict,
                editor,
                &name,
                rect,
                modified_at,
                appearance,
                page_rotation,
                false,
                existing,
            );
            continue;
        }
        let annotation_ref = document.new_object_id();
        let mut dict = dictionary! {"Type" => "Annot", "Subtype" => "FreeText", "F" => 4};
        if let Some(source) = &editor.source {
            source.write_frame(&mut dict);
        }
        set_text_box_fields(
            &mut dict,
            editor,
            &name,
            rect,
            modified_at,
            appearance,
            page_rotation,
            true,
            existing,
        );
        document.put_object(annotation_ref, Object::Dictionary(dict));
        report_annotation_identity_binding(identity_bindings, &editor.stable_key, annotation_ref);
        annotation_indexes
            .get_mut(&page_id)
            .expect("FreeText editor pages are indexed before mutation")
            .append_free_text_without_popup(&name, annotation_ref);
    }
    fonts.embed(document, &crate::text_box_font::FONTS)?;
    for (page_id, index) in annotation_indexes {
        write_page_annotation_index(document, page_id, index)?;
    }
    Ok(())
}

pub(crate) fn text_box_name(editor: &TextBoxMutation) -> String {
    editor.stable_key.trim().to_string()
}

/// Classify existing targets before any same-save geometry or text updates.
/// Those updates can temporarily leave canonical layout metadata stale.
/// The 1-based page number of a mutation's 0-based page index.
pub(crate) fn mutation_page_number(page_index: u32) -> Result<u32> {
    Ok(page_index
        .checked_add(1)
        .ok_or("Invalid annotation page index")?)
}

pub(crate) fn validate_text_box_targets(
    document: &impl PdfObjectSource,
    mutations: &NativeMutationsFile,
) -> Result<()> {
    if mutations.text_boxes.is_empty() {
        return Ok(());
    }
    let pages = PageLookup::new(document, document.located_pages())?;
    let listing = std::cell::OnceCell::new();
    let mut indexes = HashMap::new();
    for editor in &mutations.text_boxes {
        let page_id = pages.page_id(document, mutation_page_number(editor.page_index)?)?;
        if let Entry::Vacant(entry) = indexes.entry(page_id) {
            entry.insert(build_page_annotation_index(document, page_id)?.0);
        }
        let index = &indexes[&page_id];
        let name = text_box_name(editor);
        let id = match editor.annotation_id.as_deref() {
            Some(id) => {
                Some(parse_pdf_object_ref(id).ok_or("Invalid imported FreeText annotation id")?)
            }
            None => index.first_free_text_named(&name).or_else(|| {
                mutations
                    .geometry_updates
                    .iter()
                    .filter(|update| update.page_index == editor.page_index)
                    .find_map(|update| {
                        let id = (update.object_number, update.generation_number);
                        document
                            .dictionary(id)
                            .ok()
                            .filter(|dict| {
                                annotation_subtype(dict) == "freetext"
                                    && read_annotation_name(dict).as_deref() == Some(name.as_str())
                            })
                            .map(|_| id)
                    })
            }),
        };
        let Some(id) = id else { continue };
        // Geometry updates may move an existing box between pages later in
        // this save. Classification still belongs to its original page frame.
        let source_page = if index.annotation_refs.contains(&id) {
            page_id
        } else {
            find_annotation_page_from_annots(document, id)?
        };
        let dict = document.dictionary(id)?;
        if annotation_subtype(dict) != "freetext" {
            return Err("Imported FreeText target is not a FreeText annotation".into());
        }
        listing
            .get_or_init(|| AnnotationListing::new(document))
            .ensure_annotation_editable(document, id)?;
        crate::annotation_parse::parse_text_box_entry(
            document,
            dict,
            id,
            u64::from(editor.page_index),
            resolve_page_view(document, source_page)?,
            resolve_page_rotation(document, source_page)?,
            &name,
        )
        .and_then(|entry| {
            if entry.read_only {
                return Err("its border style is not editable".to_string());
            }
            // A horizontal foreign form inherits the source page's turn.
            // Only regenerate it at a different angle if the editor used
            // that same page frame. A stale client may have defaulted to
            // zero, and a translation cannot turn the original paint.
            if crate::text_box_font::editor_geometry(dict).is_none()
                && entry.rotation != 0
                && entry.rotation != i64::from(editor.rotation)
                && (editor.original_appearance.is_some()
                    || editor.page_rotation.map(i64::from) != Some(entry.rotation))
            {
                return Err("its page-relative rotation was lost".to_string());
            }
            Ok(())
        })
        .map_err(|reason| format!("FreeText target {}R{} is read-only: {reason}", id.0, id.1))?;
    }
    Ok(())
}

fn resolve_text_box_target(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    editor: &TextBoxMutation,
) -> Result<Option<ObjectId>> {
    let Some(annotation_id) = editor.annotation_id.as_deref() else {
        return Ok(None);
    };
    let object_id =
        parse_pdf_object_ref(annotation_id).ok_or("Invalid imported FreeText annotation id")?;
    if !get_page_annots(document, page_id)?
        .iter()
        .any(|annotation| annotation.as_reference().ok() == Some(object_id))
    {
        return Err("Imported FreeText annotation is not owned by the requested page".into());
    }
    let dict = document.dictionary(object_id)?;
    if dict
        .get(b"Subtype")
        .ok()
        .and_then(|value| value.as_name().ok())
        != Some(b"FreeText")
    {
        return Err("Imported FreeText target is not a FreeText annotation".into());
    }
    Ok(Some(object_id))
}

pub(crate) fn validate_text_box_rect(
    editor: &TextBoxMutation,
    page_view: PdfRect,
) -> Result<PdfRect> {
    if !matches!(editor.rotation, 0 | 90 | 180 | 270) {
        return Err("Invalid FreeText editor rotation".into());
    }
    if !editor.font_size.is_finite() || editor.font_size <= 0.0 || editor.font_size > 512.0 {
        return Err("Invalid FreeText editor font size".into());
    }
    let [x1, y1, x2, y2] = editor.rect;
    let source = PdfRect { x1, y1, x2, y2 };
    // Rotating around the center can put the unrotated canonical box outside
    // the page while all visible corners remain inside it.
    let rect = crate::text_box_font::geometry(source, i64::from(editor.rotation), 0)?.bounds;
    // PDF.js can place the editor border a couple of points beyond the page
    // box after viewport-to-PDF coordinate conversion. Preserve that exact
    // rectangle, but reject larger excursions that cannot be border rounding.
    const PAGE_EDGE_TOLERANCE: f64 = 4.0;
    if rect.x1 < page_view.x1 - PAGE_EDGE_TOLERANCE
        || rect.y1 < page_view.y1 - PAGE_EDGE_TOLERANCE
        || rect.x2 > page_view.x2 + PAGE_EDGE_TOLERANCE
        || rect.y2 > page_view.y2 + PAGE_EDGE_TOLERANCE
        || rect.width() <= 0.0
        || rect.height() <= 0.0
    {
        return Err("FreeText editor rectangle is outside the PDF page bounds".into());
    }
    Ok(rect)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn set_text_box_fields(
    dict: &mut Dictionary,
    editor: &TextBoxMutation,
    name: &str,
    rect: PdfRect,
    modified_at: &str,
    appearance: TextBoxAppearance,
    page_rotation: i64,
    is_new: bool,
    existing: Option<ExistingTextBox>,
) {
    let TextBoxAppearance {
        object_id: appearance_ref,
        font_size,
        ..
    } = appearance;
    let (existing_appearance, existing_default_appearance, frame) = existing.unwrap_or_default();
    crate::text_box_font::write_editor_geometry(
        dict,
        editor.rect,
        i64::from(editor.rotation),
        page_rotation,
        rect,
    );
    drop_stale_rich_text_with_intent(
        dict,
        &editor.text,
        RichTextIntent::from_flag(editor.text_changed),
    );
    dict.set("Contents", text_object(&editor.text));
    let effective_modified_at = shape_pdf_date(editor.modified_at, modified_at);
    dict.set(
        "M",
        Object::string_literal(effective_modified_at.into_bytes()),
    );
    if read_annotation_name(dict).is_none() {
        write_annotation_name(dict, name);
    }
    if is_new && editor.source.is_none() {
        dict.set("Border", vec![0.into(), 0.into(), 0.into()]);
    }
    let color = editor.color.map(|component| f64::from(component) / 255.0);
    // A new box starts from an empty DA, which gains the Tf and rg it lacks.
    let default_appearance = existing_default_appearance.as_deref();
    let mut default_appearance = patch_default_appearance(default_appearance, font_size, color);
    frame.inspect(|frame| frame.keep_in(dict, &mut default_appearance));
    dict.set("DA", Object::string_literal(default_appearance));
    let mut appearance = existing_appearance.unwrap_or_default();
    appearance.set("N", Object::Reference(appearance_ref));
    dict.set("AP", appearance);
    if is_new || editor.author.is_some() {
        dict.set("T", text_object(editor.author.as_deref().unwrap_or("")));
    }
    if is_new || editor.created_at.is_some() {
        dict.set(
            "CreationDate",
            Object::string_literal(shape_pdf_date(editor.created_at, modified_at).into_bytes()),
        );
    }
}

pub(crate) fn has_valid_normal_appearance(
    source: &impl PdfObjectSource,
    annotation: &Dictionary,
) -> bool {
    let Some(appearances) = annotation
        .get(b"AP")
        .ok()
        .and_then(|value| source.resolved(value).ok())
        .and_then(|value| value.as_dict().ok())
    else {
        return false;
    };
    let Some(normal) = appearances
        .get(b"N")
        .ok()
        .and_then(|value| source.resolved(value).ok())
    else {
        return false;
    };
    let Some(stream) = normal.as_stream().ok().or_else(|| {
        let state = annotation
            .get(b"AS")
            .ok()
            .and_then(|value| source.resolved(value).ok())
            .and_then(|value| value.as_name().ok())?;
        normal
            .as_dict()
            .ok()?
            .get(state)
            .ok()
            .and_then(|value| source.resolved(value).ok())
            .and_then(|value| value.as_stream().ok())
    }) else {
        return false;
    };
    let Some(bbox) = stream
        .dict
        .get(b"BBox")
        .ok()
        .and_then(|value| annotation_numbers(source, value))
        .filter(|values| values.len() == 4)
    else {
        return false;
    };
    if !bbox.iter().all(|v| v.is_finite()) || bbox[2] <= bbox[0] || bbox[3] <= bbox[1] {
        return false;
    }
    if let Ok(matrix) = stream.dict.get(b"Matrix") {
        let Some(m) = annotation_numbers(source, matrix).filter(|values| values.len() == 6) else {
            return false;
        };
        if !m.iter().all(|v| v.is_finite()) || m[0] * m[3] - m[1] * m[2] == 0.0 {
            return false;
        }
    }
    true
}

fn attach_pdf_2_0_note_appearance_to_dict(
    document: &mut impl PdfObjectStore,
    annotation: &mut Dictionary,
) {
    if !document.requires_pdf_2_0_note_appearance() {
        return;
    }
    let Some(stream) = synthesized_note_icon_stream(document, annotation) else {
        return;
    };
    let appearance_ref = document.add_object(stream);
    annotation.set(
        "AP",
        dictionary! {
            "N" => Object::Reference(appearance_ref),
        },
    );
}

fn attach_pdf_2_0_note_appearance_to_object(
    document: &mut impl PdfObjectStore,
    object_id: ObjectId,
) -> Result<()> {
    if !document.requires_pdf_2_0_note_appearance() {
        return Ok(());
    }
    let Some(stream) = synthesized_note_icon_stream(document, document.dictionary(object_id)?)
    else {
        return Ok(());
    };
    let appearance_ref = document.add_object(stream);
    document.dictionary_mut(object_id)?.set(
        "AP",
        dictionary! {
            "N" => Object::Reference(appearance_ref),
        },
    );
    Ok(())
}

/// A picture stored with a note shows the colour it was drawn in, and print and other programs draw
/// the picture. A note that was `color` before an update gets a new picture when it is another now.
fn recolor_note_picture(
    document: &mut impl PdfObjectStore,
    object_id: ObjectId,
    color: Option<String>,
) -> Result<()> {
    let note = document.dictionary(object_id)?;
    if !note.has(b"AP") || read_annotation_color(document, note) == color {
        return Ok(());
    }
    let Some(stream) = synthesized_note_icon_stream(document, note) else {
        return Ok(());
    };
    let picture = document.add_object(stream);
    let note = document.dictionary_mut(object_id)?;
    note.set("AP", dictionary! { "N" => Object::Reference(picture) });
    note.remove(b"AS");
    Ok(())
}

/// Rewrites an existing note, or a legacy FreeText marker, in canonical form.
fn rewrite_text_note(
    dict: &mut Dictionary,
    marker: bool,
    preserve_ap: bool,
    (note, note_name, pdf_rect, modified_at): (&TextNote, &str, PdfRect, &str),
    (page_id, popup_ref): (ObjectId, ObjectId),
) {
    if marker {
        convert_free_text_marker_to_text(dict, pdf_rect, modified_at);
    } else {
        if !preserve_ap {
            dict.remove(b"AP");
        }
        dict.remove(b"DA");
    }
    set_text_note_annotation_fields(dict, note, note_name, pdf_rect, modified_at);
    dict.set("Popup", Object::Reference(popup_ref));
    dict.set("P", Object::Reference(page_id));
}

/// PDF 1.7 readers commonly cap a string at 65,535 bytes. A long paste
/// can fit in PDFDocEncoding even when the UTF-16BE version would overflow.
/// Keep the usual Unicode encoding for everything outside the shared subset.
fn note_contents(text: &str) -> Object {
    if text.len() > (65_535 - 2) / 2
        && text
            .bytes()
            .all(|b| matches!(b, b' '..=b'~' | b'\t' | b'\r' | b'\n'))
    {
        Object::string_literal(text)
    } else {
        text_object(text)
    }
}

/// Writes a note and its Popup in canonical form over any earlier ones on `page_id`.
fn write_text_note_pair(
    document: &mut impl PdfObjectStore,
    (note, note_name, pdf_rect, modified_at): (&TextNote, &str, PdfRect, &str),
    page_id: ObjectId,
    (annot_ref, popup_ref): (ObjectId, ObjectId),
) -> Result<()> {
    let recovered_annot = document.dictionary(annot_ref).ok().cloned();
    let inline_popup = recovered_annot
        .as_ref()
        .and_then(|dict| match dict.get(b"Popup") {
            Ok(Object::Dictionary(popup)) => Some(popup.clone()),
            _ => None,
        });
    let preserved_ap = recovered_annot
        .as_ref()
        .filter(|dict| {
            document.requires_pdf_2_0_note_appearance()
                && annotation_subtype(dict) == "text"
                && has_valid_normal_appearance(document, dict)
        })
        .and_then(|dict| dict.get(b"AP").ok().cloned());
    let mut annot_dict = recovered_annot
        .unwrap_or_else(|| build_text_note_annotation_dict(note, note_name, pdf_rect, modified_at));
    convert_free_text_marker_to_text(&mut annot_dict, pdf_rect, modified_at);
    set_text_note_annotation_fields(&mut annot_dict, note, note_name, pdf_rect, modified_at);
    annot_dict.set("P", Object::Reference(page_id));
    annot_dict.set("Popup", Object::Reference(popup_ref));
    if let Some(appearance) = preserved_ap {
        annot_dict.set("AP", appearance);
    } else {
        attach_pdf_2_0_note_appearance_to_dict(document, &mut annot_dict);
    }
    let mut popup_dict = document
        .dictionary(popup_ref)
        .ok()
        .cloned()
        .or(inline_popup)
        .unwrap_or_else(|| build_popup_annotation_dict(note, pdf_rect, modified_at, annot_ref));
    set_popup_annotation_fields(&mut popup_dict, note, pdf_rect, modified_at, annot_ref);
    popup_dict.set("P", Object::Reference(page_id));
    document.put_object(annot_ref, Object::Dictionary(annot_dict));
    document.put_object(popup_ref, Object::Dictionary(popup_dict));
    apply_annotation_root_and_popup_text_with_intent(
        document,
        annot_ref,
        &note.text,
        modified_at,
        RichTextIntent::from_flag(note.text_changed),
    )
}

/// Populate the non-text fields owned by the canonical sticky-note writer.
/// Callers apply `/Contents` and `/RC` through
/// `apply_annotation_root_and_popup_text_with_intent` so recovered and
/// existing notes follow the same text-intent rules.
pub(crate) fn set_text_note_annotation_fields(
    dict: &mut Dictionary,
    note: &TextNote,
    note_name: &str,
    pdf_rect: PdfRect,
    modified_at: &str,
) {
    dict.set("Subtype", Object::Name(b"Text".to_vec()));
    dict.set("Name", Object::Name(b"Note".to_vec()));
    dict.set("F", Object::Integer(4));
    dict.set("Rect", rect_object(pdf_rect));
    if !dict.has(b"Contents") && !dict.has(b"RC") {
        dict.set("Contents", text_object(&note.text));
    }
    dict.set("T", text_object(note.author.as_deref().unwrap_or("")));
    dict.set("M", Object::string_literal(modified_at.as_bytes().to_vec()));
    if dict
        .get(b"CreationDate")
        .ok()
        .and_then(pdf_string_to_text)
        .is_none()
    {
        let created_at = shape_pdf_date(note.created_at, modified_at);
        dict.set(
            "CreationDate",
            Object::string_literal(created_at.into_bytes()),
        );
    }
    if read_annotation_name(dict).is_none() {
        write_annotation_name(dict, note_name);
    }
    set_rgb_color(dict, "C", note.color.as_deref());
    dict.set("Open", Object::Boolean(note.open));
}

/// Moves a note's target, a legacy marker converted, and a popup it holds
/// inline to `pdf_rect` on its page, with the update's colour and state.
fn place_note_target(
    dict: &mut Dictionary,
    marker_form: bool,
    (page_id, pdf_rect, modified_at): (ObjectId, PdfRect, &str),
    update: &NoteGeometryUpdate,
) -> PdfRect {
    // A note that did not move keeps its written numbers, as a text box does.
    let pdf_rect = settled(dict, pdf_rect);
    if marker_form {
        convert_free_text_marker_to_text(dict, pdf_rect, modified_at);
    }
    set_annotation_geometry_dict(dict, page_id, pdf_rect, modified_at);
    apply_note_style_update(dict, update);
    if let Ok(Object::Dictionary(popup)) = dict.get_mut(b"Popup") {
        set_annotation_geometry_dict(popup, page_id, pdf_rect, modified_at);
    }
    pdf_rect
}

fn apply_note_style_update(dict: &mut Dictionary, update: &NoteGeometryUpdate) {
    // A FreeText's colour is its DA's, which the text-box writer keeps; /C fills it.
    let free_text = dict
        .get(b"Subtype")
        .and_then(Object::as_name)
        .is_ok_and(|s| s == b"FreeText");
    if let Some(color) = update.color.as_ref().filter(|_| !free_text) {
        set_rgb_color(dict, "C", color.as_deref());
    }
    if let Some(open) = update.open {
        dict.set("Open", Object::Boolean(open));
    }
}

fn set_annotation_modified_at(dict: &mut Dictionary, modified_at: &str) {
    dict.set("M", Object::string_literal(modified_at.as_bytes().to_vec()));
}

pub(crate) fn build_text_note_annotation_dict(
    note: &TextNote,
    note_name: &str,
    pdf_rect: PdfRect,
    modified_at: &str,
) -> Dictionary {
    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"Annot".to_vec()));
    set_text_note_annotation_fields(&mut dict, note, note_name, pdf_rect, modified_at);
    dict
}

/// Convert the legacy marker representation in place. Only fields owned by
/// the representation change. Replies, `/NM`, Popup links, and foreign keys
/// remain untouched.
pub(crate) fn convert_free_text_marker_to_text(
    dict: &mut Dictionary,
    pdf_rect: PdfRect,
    modified_at: &str,
) {
    let creation_date = dict
        .get(b"CreationDate")
        .ok()
        .and_then(pdf_string_to_text)
        .or_else(|| dict.get(b"M").ok().and_then(pdf_string_to_text))
        .unwrap_or_else(|| modified_at.to_string());
    dict.set("Subtype", Object::Name(b"Text".to_vec()));
    dict.set("Name", Object::Name(b"Note".to_vec()));
    dict.set("F", Object::Integer(4));
    dict.set("Rect", rect_object(pdf_rect));
    dict.set(
        "CreationDate",
        Object::string_literal(creation_date.into_bytes()),
    );
    dict.set("M", Object::string_literal(modified_at.as_bytes().to_vec()));
    dict.remove(b"AP");
    dict.remove(b"DA");
}

pub(crate) fn build_popup_annotation_dict(
    note: &TextNote,
    pdf_rect: PdfRect,
    modified_at: &str,
    parent_ref: ObjectId,
) -> Dictionary {
    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"Annot".to_vec()));
    dict.set("Subtype", Object::Name(b"Popup".to_vec()));
    dict.set("F", Object::Integer(28));
    set_popup_annotation_fields(&mut dict, note, pdf_rect, modified_at, parent_ref);
    dict
}

pub(crate) fn set_popup_annotation_fields(
    dict: &mut Dictionary,
    note: &TextNote,
    pdf_rect: PdfRect,
    modified_at: &str,
    parent_ref: ObjectId,
) {
    dict.set("Type", Object::Name(b"Annot".to_vec()));
    dict.set("Subtype", Object::Name(b"Popup".to_vec()));
    if !dict.has(b"F") {
        dict.set("F", Object::Integer(28));
    }
    dict.set("Parent", Object::Reference(parent_ref));
    dict.set("Rect", rect_object(pdf_rect));
    if !dict.has(b"Contents") && !dict.has(b"RC") {
        dict.set("Contents", text_object(&note.text));
    }
    dict.set("M", Object::string_literal(modified_at.as_bytes().to_vec()));
    dict.set("T", text_object(note.author.as_deref().unwrap_or("")));
}

pub(crate) fn replayable_free_text_note_name_from_parts(
    stable_key: &str,
    _created_at: Option<u64>,
) -> String {
    stable_key.trim().to_string()
}

pub(crate) fn replayable_free_text_note_name(note: &FreeTextNote) -> String {
    replayable_free_text_note_name_from_parts(&note.stable_key, note.created_at)
}

pub(crate) struct PageAnnotationIndex {
    annots: Vec<Object>,
    annotation_refs: HashSet<ObjectId>,
    first_text_note_by_name: HashMap<String, ObjectId>,
    named_text_notes: Vec<(ObjectId, String)>,
    first_free_text_by_name: HashMap<String, ObjectId>,
    named_free_text: Vec<(ObjectId, String)>,
    dirty: bool,
}

impl PageAnnotationIndex {
    fn first_text_note_named(&self, note_name: &str) -> Option<ObjectId> {
        self.first_text_note_by_name
            .get(note_name)
            .copied()
            .or_else(|| {
                self.named_text_notes.iter().find_map(|(object_id, name)| {
                    text_note_names_match(name, note_name).then_some(*object_id)
                })
            })
    }

    fn first_free_text_named(&self, note_name: &str) -> Option<ObjectId> {
        self.first_free_text_by_name
            .get(note_name)
            .copied()
            .or_else(|| {
                self.named_free_text.iter().find_map(|(object_id, name)| {
                    annotation_names_match(name, note_name, &["evb-freetext:"])
                        .then_some(*object_id)
                })
            })
    }

    pub(crate) fn append_missing_refs(&mut self, refs: &[ObjectId]) {
        for object_id in refs {
            if self.annotation_refs.insert(*object_id) {
                self.annots.push(Object::Reference(*object_id));
                self.dirty = true;
            }
        }
    }

    fn append_text_note(&mut self, note_name: &str, annot_ref: ObjectId, popup_ref: ObjectId) {
        self.first_text_note_by_name
            .entry(note_name.to_string())
            .or_insert(annot_ref);
        self.named_text_notes
            .push((annot_ref, note_name.to_string()));
        self.append_missing_refs(&[annot_ref, popup_ref]);
    }

    fn append_free_text_without_popup(&mut self, name: &str, annot_ref: ObjectId) {
        self.first_free_text_by_name
            .entry(name.to_string())
            .or_insert(annot_ref);
        self.named_free_text.push((annot_ref, name.to_string()));
        self.append_missing_refs(&[annot_ref]);
    }

    fn matching_stable_delete_refs(&self, delete: &AnnotationDelete) -> Vec<ObjectId> {
        let Some(stable_key) = delete.stable_key.as_deref().map(str::trim) else {
            return Vec::new();
        };
        if stable_key.is_empty() {
            return Vec::new();
        }
        let requested_name =
            replayable_free_text_note_name_from_parts(stable_key, delete.created_at);
        self.named_text_notes
            .iter()
            .chain(self.named_free_text.iter())
            .filter_map(|(object_id, note_name)| {
                let matches =
                    text_note_delete_name_matches(note_name, &requested_name, delete.created_at)
                        || annotation_names_match(note_name, &requested_name, &["evb-freetext:"]);
                matches.then_some(*object_id)
            })
            .collect()
    }
}

pub(crate) fn build_page_annotation_index(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Result<(PageAnnotationIndex, usize)> {
    let annots = get_page_annots(document, page_id)?;
    let mut annotation_refs = HashSet::new();
    let mut first_text_note_by_name = HashMap::new();
    let mut named_text_notes = Vec::new();
    let mut first_free_text_by_name = HashMap::new();
    let mut named_free_text = Vec::new();
    let mut page_geometry = None;
    let mut scanned = 0usize;
    for object in &annots {
        scanned += 1;
        let Ok(object_id) = object.as_reference() else {
            continue;
        };
        annotation_refs.insert(object_id);
        let Ok(dictionary) = document.dictionary(object_id) else {
            continue;
        };
        let subtype = annotation_subtype(dictionary);
        let marker_form =
            if subtype == "freetext" && annotation_related_ref(dictionary, b"Popup").is_some() {
                let geometry = page_geometry.get_or_insert_with(|| {
                    resolve_page_view(document, page_id).and_then(|page_view| {
                        resolve_page_rotation(document, page_id)
                            .map(|page_rotation| (page_view, page_rotation))
                    })
                });
                geometry.as_ref().is_ok_and(|(page_view, page_rotation)| {
                    is_free_text_note_marker(document, dictionary, *page_view, *page_rotation)
                })
            } else {
                false
            };
        if subtype == "text" || marker_form {
            if crate::annotation_parse::classify_annotation_relationship(document, dictionary)
                .ok()
                .flatten()
                .is_some()
            {
                continue;
            }
            let Some(note_name) = read_annotation_name(dictionary) else {
                continue;
            };
            first_text_note_by_name
                .entry(note_name.clone())
                .or_insert(object_id);
            named_text_notes.push((object_id, note_name));
            continue;
        }
        if subtype != "freetext" {
            continue;
        }
        let Some(note_name) = read_annotation_name(dictionary) else {
            continue;
        };
        first_free_text_by_name
            .entry(note_name.clone())
            .or_insert(object_id);
        named_free_text.push((object_id, note_name));
    }
    Ok((
        PageAnnotationIndex {
            annots,
            annotation_refs,
            first_text_note_by_name,
            named_text_notes,
            first_free_text_by_name,
            named_free_text,
            dirty: false,
        },
        scanned,
    ))
}

pub(crate) fn write_page_annotation_index(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    index: PageAnnotationIndex,
) -> Result<()> {
    if index.dirty {
        document
            .dictionary_mut(page_id)?
            .set("Annots", Object::Array(index.annots));
    }
    Ok(())
}

pub(crate) fn get_page_annots(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Result<Vec<Object>> {
    let page = document.dictionary(page_id)?;
    Ok(page_annotation_array(document, page)?.to_vec())
}

/// Appends each of `refs` that `annots` does not list; whether any was.
fn append_missing(annots: &mut Vec<Object>, refs: &[ObjectId]) -> bool {
    let listed = annots.len();
    if annots.len().saturating_mul(refs.len()) > 64 {
        let mut seen: HashSet<ObjectId> = annots
            .iter()
            .filter_map(|object| object.as_reference().ok())
            .collect();
        for id in refs {
            if seen.insert(*id) {
                annots.push(Object::Reference(*id));
            }
        }
    } else {
        for id in refs {
            if !annots.contains(&Object::Reference(*id)) {
                annots.push(Object::Reference(*id));
            }
        }
    }
    annots.len() > listed
}

/// Lists each of `refs` on the page once; a page that lists them all is unchanged.
pub(crate) fn append_annots_to_page(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    refs: &[ObjectId],
) -> Result<()> {
    let mut annots = get_page_annots(document, page_id)?;
    if append_missing(&mut annots, refs) {
        document.dictionary_mut(page_id)?.set("Annots", annots);
    }
    Ok(())
}

#[path = "annotation_deletes.rs"]
mod deletes;
pub(crate) use deletes::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RichTextIntent {
    /// Legacy callers without explicit text-change intent: keep `/RC` when the
    /// existing plain `/Contents` (treating missing or `Null` as empty) matches `text`.
    ComparePlain,
    /// The reader explicitly edited or cleared the text: remove `/RC`.
    ChangedOrCleared,
    /// The reader did not edit the text (e.g. move, resize, or recolour): keep `/RC`.
    Unchanged,
}

impl RichTextIntent {
    pub(crate) fn from_flag(text_changed: Option<bool>) -> Self {
        match text_changed {
            Some(true) => Self::ChangedOrCleared,
            Some(false) => Self::Unchanged,
            None => Self::ComparePlain,
        }
    }
}

/// Sets a note's text on the annotation `target_id` names, its popup and its
/// parent. A legacy FreeText note marker becomes a native `/Text` note.
/// `false` when `target_id` is no annotation.
#[cfg(test)]
pub(crate) fn update_annotation_text_by_ref(
    document: &mut impl PdfObjectStore,
    target_id: ObjectId,
    text: &str,
    modified_at: &str,
) -> Result<bool> {
    ensure_nonzero_annotation_object_id(target_id, "Note text update target")?;
    let listing = AnnotationListing::new(document);
    update_annotation_text_by_ref_with_intent(
        document,
        &listing,
        target_id,
        text,
        modified_at,
        RichTextIntent::ComparePlain,
    )
}

pub(crate) fn update_annotation_text_by_ref_with_intent(
    document: &mut impl PdfObjectStore,
    listing: &AnnotationListing,
    target_id: ObjectId,
    text: &str,
    modified_at: &str,
    intent: RichTextIntent,
) -> Result<bool> {
    ensure_nonzero_annotation_object_id(target_id, "Note text update target")?;
    let target = match resolve_note_target(document, target_id) {
        Ok(target) => target,
        Err(_) => return Ok(false),
    };
    let subtype = annotation_subtype_name(document, document.dictionary(target.annotation_id)?);
    if !matches!(
        crate::annotation_parse::parsed_annotation_subtype(&subtype),
        "Text" | "FreeText" | "Highlight" | "Underline" | "StrikeOut" | "Squiggly"
    ) {
        return Err(format!(
            "Annotation text target {}R{} has unsupported subtype /{subtype}",
            target.annotation_id.0, target.annotation_id.1
        )
        .into());
    }
    listing.ensure_annotation_editable(document, target.annotation_id)?;
    let mut converted_legacy_marker = false;
    if target.annotation_subtype == "freetext"
        && is_free_text_note_marker_candidate(document, document.dictionary(target.annotation_id)?)
    {
        if let Some(page_id) = find_note_target_page(document, &target) {
            let page_view = resolve_page_view(document, page_id)?;
            let page_rotation = resolve_page_rotation(document, page_id)?;
            let marker = document.dictionary(target.annotation_id)?;
            if is_free_text_note_marker(document, marker, page_view, page_rotation) {
                if let Ok(pdf_rect) =
                    text_note_pdf_rect_from_existing(document, marker, page_view, page_rotation)
                {
                    convert_free_text_marker_to_text(
                        document.dictionary_mut(target.annotation_id)?,
                        pdf_rect,
                        modified_at,
                    );
                    converted_legacy_marker = true;
                }
            }
        }
    }

    if target.target_is_popup {
        set_annotation_object_contents_with_intent(
            document,
            target.annotation_id,
            text,
            modified_at,
            intent,
        )?;
    }
    apply_annotation_root_and_popup_text_with_intent(
        document,
        target_id,
        text,
        modified_at,
        intent,
    )?;
    if converted_legacy_marker {
        attach_pdf_2_0_note_appearance_to_object(document, target.annotation_id)?;
    }
    Ok(true)
}

/// Applies text and rich-text (`/RC`) intent consistently to an annotation
/// dictionary and its direct or indirect `/Popup`.
pub(crate) fn apply_annotation_root_and_popup_text_with_intent(
    document: &mut impl PdfObjectStore,
    root_id: ObjectId,
    text: &str,
    modified_at: &str,
    intent: RichTextIntent,
) -> Result<()> {
    let popup_ref = document
        .dictionary(root_id)
        .ok()
        .and_then(|dict| note_popup_ref(document, dict));
    take_in_contents(document, root_id)?;
    {
        let root_dict = document.dictionary_mut(root_id)?;
        set_annotation_dict_contents_with_intent(root_dict, text, modified_at, intent);
        if let Ok(Object::Dictionary(popup_dict)) = root_dict.get_mut(b"Popup") {
            set_annotation_dict_contents_with_intent(popup_dict, text, modified_at, intent);
        }
    }
    if let Some(popup_id) = popup_ref.filter(|&id| id != root_id) {
        set_annotation_object_contents_with_intent(document, popup_id, text, modified_at, intent)?;
    }
    Ok(())
}

/// Sets the text of the annotation stored as `object_id`, when that object is
/// a dictionary.
pub(crate) fn set_annotation_object_contents_with_intent(
    document: &mut impl PdfObjectStore,
    object_id: ObjectId,
    text: &str,
    modified_at: &str,
    intent: RichTextIntent,
) -> Result<()> {
    if matches!(
        document.stored_object(object_id),
        Some(Object::Dictionary(_))
    ) {
        take_in_contents(document, object_id)?;
        set_annotation_dict_contents_with_intent(
            document.dictionary_mut(object_id)?,
            text,
            modified_at,
            intent,
        );
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn set_annotation_dict_contents(dict: &mut Dictionary, text: &str, modified_at: &str) {
    set_annotation_dict_contents_with_intent(dict, text, modified_at, RichTextIntent::ComparePlain);
}

pub(crate) fn set_annotation_dict_contents_with_intent(
    dict: &mut Dictionary,
    text: &str,
    modified_at: &str,
    intent: RichTextIntent,
) {
    let keep_absent_rich_only = intent == RichTextIntent::Unchanged
        && text.is_empty()
        && dict.has(b"RC")
        && matches!(dict.get(b"Contents"), Err(_) | Ok(Object::Null));
    drop_stale_rich_text_with_intent(dict, text, intent);
    if !keep_absent_rich_only {
        dict.set("Contents", note_contents(text));
    }
    set_annotation_modified_at(dict, modified_at);
}

/// Replaces the reference to a `/Contents` stored as an object of its own by the text there, so that a
/// new text can be compared with it; also in a popup the annotation holds inline. The object itself
/// stays as it is. A reference to a text that cannot be read stays, one to nothing becomes null.
pub(crate) fn take_in_contents(
    document: &mut impl PdfObjectStore,
    object_id: ObjectId,
) -> Result<()> {
    let taken_in = |dict: &Dictionary| {
        dict.get(b"Contents").and_then(Object::as_reference).ok()?;
        let text = resolve_optional(document, dict, b"Contents").ok()?;
        Some(text.cloned().unwrap_or(Object::Null))
    };
    let dict = document.dictionary(object_id)?;
    let own = taken_in(dict);
    let popup = match dict.get(b"Popup") {
        Ok(Object::Dictionary(popup)) => taken_in(popup),
        _ => None,
    };
    if own.is_none() && popup.is_none() {
        return Ok(());
    }
    let dict = document.dictionary_mut(object_id)?;
    if let Some(contents) = own {
        dict.set("Contents", contents);
    }
    if let (Some(contents), Ok(Object::Dictionary(inline))) = (popup, dict.get_mut(b"Popup")) {
        inline.set("Contents", contents);
    }
    Ok(())
}

/// Drops the formatted copy (`/RC`) of an annotation's text when the reader
/// changed or cleared it: a program that prefers `/RC` would go on showing the
/// old text. Geometry- or colour-only edits keep `/RC` intact.
pub(crate) fn drop_stale_rich_text_with_intent(
    dict: &mut Dictionary,
    text: &str,
    intent: RichTextIntent,
) {
    match intent {
        RichTextIntent::Unchanged => return,
        RichTextIntent::ChangedOrCleared => {
            dict.remove(b"RC");
            return;
        }
        RichTextIntent::ComparePlain => {}
    }
    let old = match dict.get(b"Contents") {
        Err(_) | Ok(Object::Null) => Some(String::new()),
        Ok(value) => pdf_string_to_text(value),
    };
    let lines = |text: &str| {
        text.trim_matches('\0')
            .replace("\r\n", "\n")
            .replace('\r', "\n")
    };
    if old.is_none_or(|old| lines(&old) != lines(text)) {
        dict.remove(b"RC");
    }
}

pub(crate) fn parse_hex_digit(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn parse_hex_color_component(high: u8, low: u8) -> Option<f64> {
    let high = parse_hex_digit(high)?;
    let low = parse_hex_digit(low)?;
    Some(f64::from(high * 16 + low) / 255.0)
}

pub(crate) fn parse_rgb_number(value: &str) -> Option<f64> {
    let parsed = value.trim().parse::<f64>().ok()?;
    if !parsed.is_finite() {
        return None;
    }
    Some(parsed.clamp(0.0, 255.0) / 255.0)
}

pub(crate) fn parse_pdf_color(color: Option<&str>) -> Option<[f64; 3]> {
    let trimmed = color?.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("transparent")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return None;
    }

    if let Some(hex) = trimmed.strip_prefix('#') {
        let bytes = hex.as_bytes();
        if bytes.len() == 3 {
            return Some([
                parse_hex_color_component(bytes[0], bytes[0])?,
                parse_hex_color_component(bytes[1], bytes[1])?,
                parse_hex_color_component(bytes[2], bytes[2])?,
            ]);
        }
        if bytes.len() == 6 {
            return Some([
                parse_hex_color_component(bytes[0], bytes[1])?,
                parse_hex_color_component(bytes[2], bytes[3])?,
                parse_hex_color_component(bytes[4], bytes[5])?,
            ]);
        }
    }

    let lower = trimmed.to_ascii_lowercase();
    let args = lower
        .strip_prefix("rgb(")
        .and_then(|value| value.strip_suffix(')'))
        .or_else(|| {
            lower
                .strip_prefix("rgba(")
                .and_then(|value| value.strip_suffix(')'))
        })?;
    let mut parts = args.split(',');
    Some([
        parse_rgb_number(parts.next()?)?,
        parse_rgb_number(parts.next()?)?,
        parse_rgb_number(parts.next()?)?,
    ])
}

pub(crate) fn set_rgb_color(dict: &mut Dictionary, key: &str, color: Option<&str>) {
    if let Some(rgb) = parse_pdf_color(color) {
        dict.set(
            key,
            Object::Array(vec![
                number_object(rgb[0]),
                number_object(rgb[1]),
                number_object(rgb[2]),
            ]),
        );
        return;
    }
    dict.remove(key.as_bytes());
}

pub(crate) fn annotation_numbers(
    document: &impl PdfObjectSource,
    object: &Object,
) -> Option<Vec<f64>> {
    document
        .resolved(object)
        .ok()?
        .as_array()
        .ok()?
        .iter()
        .map(|value| object_to_f64(document.resolved(value).ok()?).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    #[test]
    fn indexes_text_and_named_free_text_without_page_geometry() {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
        });
        let text_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "NM" => Object::string_literal("text-note"),
        });
        let popup_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
        });
        let free_text_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "NM" => Object::string_literal("named-free-text"),
            "Popup" => popup_id,
        });
        document.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            vec![Object::Reference(text_id), Object::Reference(free_text_id)],
        );
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);

        let (index, scanned) = build_page_annotation_index(&document, page_id).unwrap();

        assert_eq!(scanned, 2);
        assert_eq!(index.first_text_note_named("text-note"), Some(text_id));
        assert_eq!(
            index.first_free_text_named("named-free-text"),
            Some(free_text_id)
        );
    }

    #[test]
    fn stable_key_delete_matches_bare_names_after_prefix_removal() {
        let index = PageAnnotationIndex {
            annots: Vec::new(),
            annotation_refs: HashSet::new(),
            first_text_note_by_name: HashMap::new(),
            named_text_notes: vec![((10, 0), "same-key".to_string())],
            first_free_text_by_name: HashMap::new(),
            named_free_text: vec![((20, 0), "same-key".to_string())],
            dirty: false,
        };
        let delete = AnnotationDelete {
            page_index: 0,
            object_number: None,
            generation_number: None,
            stable_key: Some("same-key".to_string()),
            created_at: None,
        };

        assert_eq!(
            index.matching_stable_delete_refs(&delete),
            vec![(10, 0), (20, 0)]
        );
    }

    #[test]
    fn default_appearance_parser_handles_trailing_escape_and_stray_delimiter() {
        let escaped = b"(unterminated\\";
        let parsed = crate::text_box_appearance::parse_default_appearance_bytes(escaped).unwrap();
        assert_eq!(parsed.da.size, None);
        assert_eq!(parsed.da.fill, None);

        let stray = b"> /Helv 16 Tf .8 0 .2 rg";
        let parsed = crate::text_box_appearance::parse_default_appearance_bytes(stray).unwrap();
        assert_eq!(parsed.da.font.as_deref(), Some(b"Helv".as_slice()));
        assert_eq!(parsed.da.size, Some(16.0));
        assert_eq!(parsed.da.fill, Some(vec![0.8, 0.0, 0.2]));
    }

    #[test]
    fn patch_default_appearance_repairs_malformed_size_and_preserves_comments_and_raw_names() {
        let patched = patch_default_appearance(
            Some(b"/Helv 22 Tf 0.2 0.4 0.6 rg /Helv nope Tf"),
            16.0,
            [0.1, 0.2, 0.3],
        );
        let parsed = crate::text_box_appearance::parse_default_appearance_bytes(&patched).unwrap();
        assert!(!parsed.has_malformed_tf);
        assert_eq!(parsed.da.size, Some(16.0));
        assert_eq!(parsed.da.fill, Some(vec![0.1, 0.2, 0.3]));

        let patched = patch_default_appearance(Some(b"/Helv Tf"), 16.0, [0.1, 0.2, 0.3]);
        let parsed = crate::text_box_appearance::parse_default_appearance_bytes(&patched).unwrap();
        assert_eq!(parsed.da.font.as_deref(), Some(b"Helv".as_slice()));
        assert_eq!(parsed.da.size, Some(16.0));
        assert_eq!(parsed.da.fill, Some(vec![0.1, 0.2, 0.3]));

        let commented = b"/Courier#2DBold 16 Tf .8 0 .2 rg % /Missing 40 Tf 0 1 0 rg";
        let patched = patch_default_appearance(Some(commented), 18.0, [0.1, 0.2, 0.3]);
        let text = String::from_utf8_lossy(&patched);
        assert!(text.contains("/Courier#2DBold 18 Tf"), "{text}");
        assert!(
            text.contains("% /Missing 40 Tf 0 1 0 rg\n0.1 0.2 0.3 rg"),
            "{text}"
        );
        let parsed = crate::text_box_appearance::parse_default_appearance_bytes(&patched).unwrap();
        assert_eq!(parsed.da.font.as_deref(), Some(b"Courier-Bold".as_slice()));
        assert_eq!(parsed.da.size, Some(18.0));
        assert_eq!(parsed.da.fill, Some(vec![0.1, 0.2, 0.3]));
    }

    #[test]
    fn patch_default_appearance_keeps_malformed_color_operands_and_sets_effective_fill() {
        let patched = patch_default_appearance(Some(b"/Helv 12 Tf 0 0 rg"), 16.0, [0.1, 0.2, 0.3]);
        assert!(String::from_utf8_lossy(&patched).contains("0 0 rg"));
        let parsed = crate::text_box_appearance::parse_default_appearance_bytes(&patched).unwrap();
        assert_eq!(parsed.da.size, Some(16.0));
        assert_eq!(parsed.da.fill, Some(vec![0.1, 0.2, 0.3]));
    }

    #[test]
    fn pdf_string_to_text_decodes_all_track3_encodings_and_strips_boms_and_language_escapes() {
        let pdf_str = |bytes: Vec<u8>| Object::String(bytes, StringFormat::Hexadecimal);

        // 1. PDFDocEncoding high range (0x80..0x9F) matching PDF.js
        let doc_bytes: Vec<u8> = (0x80..0x9F).collect();
        assert_eq!(
            pdf_string_to_text(&pdf_str(doc_bytes)).as_deref(),
            Some("•†‡…—–ƒ⁄‹›−‰„“”‘’‚™ﬁﬂŁŒŠŸŽıłœšž")
        );

        // 2. UTF-16BE with BMP + CJK + supplementary emoji
        let mut be_bytes = vec![0xFE, 0xFF];
        for unit in "BE 日本 😀".encode_utf16() {
            be_bytes.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(
            pdf_string_to_text(&pdf_str(be_bytes)).as_deref(),
            Some("BE 日本 😀")
        );

        // 3. Odd-length UTF-16BE drops the trailing byte
        assert_eq!(
            pdf_string_to_text(&pdf_str(vec![0xFE, 0xFF, 0x00, b'A', 0x41])).as_deref(),
            Some("A")
        );

        // 4. ISO 32000-1 §7.9.2.2 language escapes (language + country code, language-only, chained)
        let mut escape_bytes = vec![0xFE, 0xFF];
        for unit in "A\u{001B}enUS\u{001B}B".encode_utf16() {
            escape_bytes.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(
            pdf_string_to_text(&pdf_str(escape_bytes)).as_deref(),
            Some("AB")
        );
        let mut multi_escape = vec![0xFE, 0xFF];
        for unit in
            "\u{001B}en\u{001B}Hello \u{001B}jaJP\u{001B}世界\u{001B}fr-CA\u{001B}".encode_utf16()
        {
            multi_escape.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(
            pdf_string_to_text(&pdf_str(multi_escape)).as_deref(),
            Some("Hello 世界")
        );

        // 5. UTF-16LE with BMP + CJK + supplementary emoji, odd trailing byte, and lone surrogate
        let mut le_bytes = vec![0xFF, 0xFE];
        for unit in "LE 日本 😀".encode_utf16() {
            le_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            pdf_string_to_text(&pdf_str(le_bytes)).as_deref(),
            Some("LE 日本 😀")
        );
        assert_eq!(
            pdf_string_to_text(&pdf_str(vec![0xFF, 0xFE, b'A', 0x00, 0x42])).as_deref(),
            Some("A")
        );
        assert_eq!(
            pdf_string_to_text(&pdf_str(vec![0xFF, 0xFE, b'A', 0x00, 0x00, 0xD8])).as_deref(),
            Some("A\u{FFFD}")
        );

        // 6. PDF 2.0 UTF-8 BOM stripped (plus language escape in UTF-8)
        let mut utf8_bytes = vec![0xEF, 0xBB, 0xBF];
        utf8_bytes.extend_from_slice("UTF8 日本 😀".as_bytes());
        assert_eq!(
            pdf_string_to_text(&pdf_str(utf8_bytes)).as_deref(),
            Some("UTF8 日本 😀")
        );
        let mut utf8_escaped = vec![0xEF, 0xBB, 0xBF];
        utf8_escaped.extend_from_slice(b"X\x1benUS\x1bY");
        assert_eq!(
            pdf_string_to_text(&pdf_str(utf8_escaped)).as_deref(),
            Some("XY")
        );

        // 7. PDFDocEncoding control bytes (windows fixture)
        assert_eq!(
            pdf_string_to_text(&pdf_str(b"caf\xe9\x92\x96".to_vec())).as_deref(),
            Some("café™Œ")
        );

        // 8. Lone high surrogate in UTF-16BE replaced with U+FFFD
        assert_eq!(
            pdf_string_to_text(&pdf_str(vec![0xFE, 0xFF, 0x00, b'A', 0xD8, 0x00])).as_deref(),
            Some("A\u{FFFD}")
        );

        // Edge cases: unterminated escape, stray ESC before valid escape, non-string object
        let mut unterminated = vec![0xFE, 0xFF];
        for unit in "foo\u{001B}bar".encode_utf16() {
            unterminated.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(
            pdf_string_to_text(&pdf_str(unterminated)).as_deref(),
            Some("foo\u{001B}bar")
        );
        let mut stray_then_valid = vec![0xFE, 0xFF];
        for unit in "foo\u{001B}\u{001B}enUS\u{001B}bar".encode_utf16() {
            stray_then_valid.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(
            pdf_string_to_text(&pdf_str(stray_then_valid)).as_deref(),
            Some("foo\u{001B}bar")
        );
        assert_eq!(pdf_string_to_text(&Object::Null), None);
    }
}
