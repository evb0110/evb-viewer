use super::*;

/// The indexed reader leaves stream bytes in the file. Annotation parsing
/// still needs each stamp's appearance form and image, and each note thread's
/// recovery snapshot, so read only those reachable streams from `source`
/// before parsing the annotation graph, under one aggregate budget.
pub(crate) fn materialize_annotation_appearance_streams(
    incremental: &mut IncrementalDocument,
    source: StructuralSource<'_>,
) -> Result<()> {
    let (stamp_refs, streams) = {
        let document = &*incremental;
        (
            stamp_stream_refs(document)?,
            note_appearance_streams(document)?,
        )
    };

    let mut remaining = MAX_PLACED_IMAGE_AGGREGATE_BYTES as usize;
    for (object_id, stream_limit) in stamp_refs {
        if remaining == 0 {
            break;
        }
        // Keep an unsupported or oversized image foreign without withholding
        // otherwise readable annotations from the same document.
        let limit = remaining.min(stream_limit);
        if incremental
            .materialize_base_stream(source, object_id, limit)
            .is_ok()
        {
            let document = incremental.get_prev_documents();
            if let Ok(stream) = document.get_object(object_id).and_then(Object::as_stream) {
                remaining = remaining.saturating_sub(stream.content.len());
            }
        }
    }

    // A stream that cannot be read stays unread, and only its note stays foreign.
    for (object_id, _) in streams {
        if remaining == 0 {
            break;
        }
        // A stamp's graph may have read it already.
        if !incremental.unavailable_base_streams.contains(&object_id) {
            continue;
        }
        let Ok(bytes) =
            source.raw_stream(object_id, remaining.min(MAX_STAMP_APPEARANCE_STREAM_BYTES))
        else {
            continue;
        };
        let size = bytes.len();
        if incremental.set_base_stream_bytes(object_id, bytes).is_ok() {
            remaining -= size;
        }
    }
    Ok(())
}

/// The appearance graph of every stamp, managed or foreign: the parse reads
/// a stamp whose graph ends in a JPEG image as a stamp, and its rotation from
/// the form that draws it. Managed stamps come first, so foreign ones take
/// only the budget they leave.
fn stamp_stream_refs(document: &impl PdfObjectSource) -> Result<Vec<(ObjectId, usize)>> {
    let mut stream_refs = Vec::new();
    let mut seen_streams = HashSet::new();
    let pages = document.page_ids();
    for (managed, page_id) in [true, false]
        .into_iter()
        .flat_map(|managed| pages.values().map(move |page| (managed, *page)))
    {
        let Ok(annots) = document
            .dictionary(page_id)
            .and_then(|page| page_annotation_array(document, page))
        else {
            continue;
        };
        if annots.len() > crate::annotation_parse::MAX_PAGE_ANNOTATIONS {
            continue;
        }
        for annotation in annots {
            let Ok(annotation) = document.resolved(annotation) else {
                continue;
            };
            let Ok(dictionary) = annotation.as_dict() else {
                continue;
            };
            if !annotation_subtype_name(document, dictionary).eq_ignore_ascii_case("stamp")
                || is_managed_placed_image_stamp(dictionary) != managed
            {
                continue;
            }
            if let Ok(graph) = discover_stamp_image_graph(document, dictionary) {
                for form in &graph.forms {
                    if seen_streams.insert(form.id) {
                        stream_refs.push((form.id, MAX_STAMP_APPEARANCE_STREAM_BYTES));
                    }
                }
                if seen_streams.insert(graph.image_id) {
                    stream_refs.push((graph.image_id, MAX_PLACED_IMAGE_BYTES as usize));
                }
                // The raster identity binds its alpha samples as well as its
                // colors. Materialize the soft mask for supported direct
                // managed images before recognizing them.
                if graph.forms.len() == 1 && managed {
                    if let Some(mask) = graph
                        .image_stream
                        .dict
                        .get(b"SMask")
                        .ok()
                        .and_then(|value| value.as_reference().ok())
                    {
                        if document
                            .object(mask)
                            .is_ok_and(|object| matches!(object, Object::Stream(_)))
                            && seen_streams.insert(mask)
                        {
                            stream_refs.push((mask, MAX_PLACED_IMAGE_BYTES as usize));
                        }
                    }
                }
            }
        }
    }
    Ok(stream_refs)
}

/// The unread streams the notes' normal appearances draw on, each once, in
/// first-seen order, with its cost in a qpdf run. Each note-thread appearance
/// walks its complete dependencies along the `/IRT` and `/Popup` links that
/// parsing follows. An appearance whose streams exceed the recovery budget adds
/// none, while a stream it shares still serves the others.
fn note_appearance_streams(document: &impl PdfObjectSource) -> Result<Vec<(ObjectId, usize)>> {
    let mut page_annotations = Vec::new();
    for page_id in document.page_ids().into_values() {
        let Ok(annots) = document
            .dictionary(page_id)
            .and_then(|page| page_annotation_array(document, page))
        else {
            continue;
        };
        if annots.len() > crate::annotation_parse::MAX_PAGE_ANNOTATIONS {
            continue;
        }
        for annotation in annots {
            if let Ok(object_id) = annotation.as_reference() {
                if object_id.0 > 0 {
                    page_annotations.push(object_id);
                }
            }
        }
    }

    let mut replies: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let mut group_primaries: HashSet<ObjectId> = HashSet::new();
    let mut has_relationship: HashSet<ObjectId> = HashSet::new();
    for &object_id in &page_annotations {
        let Ok(dict) = document.dictionary(object_id) else {
            continue;
        };
        if annotation_subtype_name(document, dict).eq_ignore_ascii_case("Popup") {
            continue;
        }
        let Ok(Some(relationship)) =
            crate::annotation_parse::classify_annotation_relationship(document, dict)
        else {
            continue;
        };
        let canonical_id = crate::annotation_parse::canonical_indirect_id(document, object_id)
            .unwrap_or(object_id);
        has_relationship.insert(canonical_id);
        match relationship {
            crate::annotation_parse::AnnotationRelationship::Reply(parent) => {
                replies.entry(parent).or_default().push(object_id);
            }
            crate::annotation_parse::AnnotationRelationship::Group(primary) => {
                group_primaries.insert(primary);
            }
            crate::annotation_parse::AnnotationRelationship::Unsupported { .. } => {}
        }
    }

    let mut streams = Vec::new();
    for note_id in &page_annotations {
        let Ok(note) = document.dictionary(*note_id) else {
            continue;
        };
        let canonical_id =
            crate::annotation_parse::canonical_indirect_id(document, *note_id).unwrap_or(*note_id);
        // Parsing lists a reply under its parent, never as a note of its own,
        // and keeps annotation groups foreign without recovery. Text markups
        // only capture recovery when they have replies, and regenerate their
        // own root appearance stream on restore.
        let subtype = annotation_subtype_name(document, note).to_ascii_lowercase();
        let is_markup = matches!(
            subtype.as_str(),
            "highlight" | "underline" | "strikeout" | "squiggly"
        );
        let needs_recovery_streams = match subtype.as_str() {
            "text" | "freetext" => true,
            _ if is_markup => replies.contains_key(&canonical_id),
            _ => false,
        };
        if !needs_recovery_streams
            || has_relationship.contains(&canonical_id)
            || group_primaries.contains(&canonical_id)
        {
            continue;
        }
        let mut thread = vec![*note_id];
        let mut thread_seen = HashSet::new();
        while let Some(member_id) = thread.pop() {
            let member_canonical =
                crate::annotation_parse::canonical_indirect_id(document, member_id)
                    .unwrap_or(member_id);
            if member_id != *note_id && group_primaries.contains(&member_canonical) {
                continue;
            }
            if !thread_seen.insert(member_canonical) || thread_seen.len() > MAX_RECOVERY_OBJECTS {
                continue;
            }
            let Ok(member) = document.dictionary(member_id) else {
                continue;
            };
            if !(is_markup && member_id == *note_id) {
                for appearance_id in note_appearance_stream_refs(document, member) {
                    let group = unread_appearance_streams(document, appearance_id);
                    let bytes = group
                        .iter()
                        .map(|(_, cost)| *cost)
                        .fold(0, usize::saturating_add);
                    if bytes <= MAX_STAMP_APPEARANCE_STREAM_BYTES {
                        streams.extend(group);
                    }
                }
            }
            if let Some(popup) = annotation_related_ref(member, b"Popup") {
                thread.push(popup);
            }
            thread.extend(
                replies
                    .get(&member_canonical)
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        }
    }
    let mut listed = HashSet::new();
    streams.retain(|(object_id, _)| listed.insert(*object_id));
    Ok(streams)
}

/// The unread streams an appearance reaches through its dictionaries, which
/// includes resources: form XObjects, their images, and font file streams.
/// Recovery snapshots every object it reaches, so each of these must be read
/// for the note to stay editable. The page tree and a `/P` link are not
/// followed, which recovery would reject anyway.
fn unread_appearance_streams(
    document: &impl PdfObjectSource,
    root: ObjectId,
) -> Vec<(ObjectId, usize)> {
    let mut streams = Vec::new();
    let mut visited = HashSet::new();
    let mut pending = vec![root];
    while let Some(object_id) = pending.pop() {
        if visited.len() >= MAX_RECOVERY_OBJECTS {
            break;
        }
        if !visited.insert(object_id) {
            continue;
        }
        let Ok(object) = document.object(object_id) else {
            continue;
        };
        let dict = match object {
            Object::Stream(stream) => {
                if is_unread_base_stream(document, stream) {
                    streams.push((object_id, stream_run_bytes(document, stream)));
                }
                &stream.dict
            }
            Object::Dictionary(dict) => dict,
            _ => continue,
        };
        if is_page_tree_dictionary(dict) {
            continue;
        }
        push_dictionary_targets(dict, &mut pending, 0);
    }
    streams
}

/// The bytes a stream costs in a qpdf run: its declared length, plus the
/// dictionary qpdf serializes beside it, which note recovery budgets too. A
/// length that is missing or unusable counts as the largest appearance stream,
/// and a dictionary over the recovery budget costs more than any run can hold.
fn stream_run_bytes(document: &impl PdfObjectSource, stream: &Stream) -> usize {
    let length = stream
        .dict
        .get(b"Length")
        .ok()
        .and_then(|length| document.resolved(length).ok())
        .and_then(|length| length.as_i64().ok())
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(MAX_STAMP_APPEARANCE_STREAM_BYTES);
    let mut dictionary_bytes = 0;
    match inspect_recovery_object(
        &Object::Dictionary(stream.dict.clone()),
        0,
        &mut dictionary_bytes,
        &mut |_| {},
    ) {
        Ok(()) => length.saturating_add(dictionary_bytes),
        Err(_) => usize::MAX,
    }
}

fn is_page_tree_dictionary(dict: &Dictionary) -> bool {
    matches!(
        dict.get(b"Type")
            .ok()
            .and_then(|value| value.as_name().ok()),
        Some(b"Page" | b"Pages" | b"Catalog")
    )
}

fn push_dictionary_targets(dict: &Dictionary, targets: &mut Vec<ObjectId>, depth: usize) {
    for (key, value) in dict.iter() {
        if key.as_slice() != b"P" {
            push_object_targets(value, targets, depth);
        }
    }
}

fn push_object_targets(object: &Object, targets: &mut Vec<ObjectId>, depth: usize) {
    if depth > 64 {
        return;
    }
    match object {
        Object::Reference(id) => targets.push(*id),
        Object::Array(values) => {
            for value in values {
                push_object_targets(value, targets, depth + 1);
            }
        }
        Object::Dictionary(dict) => push_dictionary_targets(dict, targets, depth + 1),
        _ => {}
    }
}

/// The appearance streams of a note, normal, rollover and down, each direct or
/// one state level down: recovery snapshots the whole `/AP`. A reference that
/// is not a stream is left out: the materializer reads streams only, and a
/// non-stream would otherwise fail the whole parse.
fn note_appearance_stream_refs(
    document: &impl PdfObjectSource,
    dictionary: &Dictionary,
) -> Vec<ObjectId> {
    let Some(appearance) = dictionary
        .get(b"AP")
        .ok()
        .and_then(|object| document.resolved(object).ok())
        .and_then(|object| object.as_dict().ok())
    else {
        return Vec::new();
    };
    let mut references = Vec::new();
    for (_, entry) in appearance.iter() {
        match document.resolved(entry) {
            Ok(Object::Dictionary(states)) => references.extend(
                states
                    .iter()
                    .filter_map(|(_, state)| state.as_reference().ok()),
            ),
            _ => references.extend(entry.as_reference().ok()),
        }
    }
    references
        .into_iter()
        .filter(|object_id| matches!(document.object(*object_id), Ok(Object::Stream(_))))
        .collect()
}

impl IncrementalDocument {
    /// Stores the bytes read for an unavailable base stream. The stream's
    /// bytes are set without decoding, so the saved bytes stay the original's.
    pub(crate) fn set_base_stream_bytes(
        &mut self,
        object_id: ObjectId,
        bytes: Vec<u8>,
    ) -> Result<()> {
        self.previous_document
            .get_object_mut(object_id)?
            .as_stream_mut()?
            .set_content(bytes);
        self.unavailable_base_streams.remove(&object_id);
        Ok(())
    }
}
