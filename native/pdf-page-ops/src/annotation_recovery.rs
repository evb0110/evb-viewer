use super::*;

pub(crate) const MAX_RECOVERY_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_RECOVERY_OBJECTS: usize = 1024;

/// A bounded, native-owned snapshot lives in annotation undo history. No
/// deleted content is added to the output PDF until the user restores it.
/// Each reply keeps its page, as an offset from the note's page.
pub(crate) fn capture_note_recovery(
    source: &impl PdfObjectSource,
    (root, page): (ObjectId, u64),
    replies: &BTreeMap<ObjectId, u64>,
    limit: usize,
) -> Result<String> {
    let replies: Vec<_> = replies
        .iter()
        .map(|(&id, &at)| (id, at as i64 - page as i64))
        .collect();
    capture_annotation_recovery(source, root, &replies, false, limit)
}

pub(crate) fn capture_markup_thread(
    source: &impl PdfObjectSource,
    (root, page): (ObjectId, u64),
    replies: &BTreeMap<ObjectId, u64>,
    shared: &HashSet<ObjectId>,
    remaining: &mut usize,
) -> Result<String> {
    if *remaining == 0 {
        return Err("Markup recovery budget exhausted".into());
    }
    for id in std::iter::once(root).chain(replies.keys().copied()) {
        if let Some(popup) = annotation_related_ref(source.dictionary(id)?, b"Popup") {
            let target = canonical_indirect_id(source, popup).ok_or("Missing popup")?;
            let dict = source.dictionary(target)?;
            if shared.contains(&target)
                || target != popup
                || !annotation_subtype_name(source, dict).eq_ignore_ascii_case("Popup")
                || (dict.has(b"Parent") && annotation_related_ref(dict, b"Parent") != Some(id))
            {
                return Err("Ambiguous popup ownership".into());
            }
        }
    }
    let data = capture_note_recovery(
        source,
        (root, page),
        replies,
        (*remaining).min(MAX_RECOVERY_BYTES),
    )?;
    decode_recovery(&data, true)?;
    *remaining -= data.len() / 2;
    Ok(data)
}

pub(crate) fn capture_text_box_recovery(
    source: &impl PdfObjectSource,
    root: ObjectId,
    remaining_bytes: &mut usize,
) -> Result<String> {
    if *remaining_bytes == 0 {
        return Err("Text box inline recovery budget is exhausted".into());
    }
    let data = capture_annotation_recovery(
        source,
        root,
        &[],
        true,
        (*remaining_bytes).min(MAX_RECOVERY_BYTES),
    )?;
    *remaining_bytes -= data.len() / 2;
    Ok(data)
}

fn capture_annotation_recovery(
    source: &impl PdfObjectSource,
    root: ObjectId,
    related_notes: &[(ObjectId, i64)],
    appearance_only: bool,
    max_bytes: usize,
) -> Result<String> {
    let (mut graph, _) = capture_annotation_graph(
        source,
        root,
        related_notes,
        appearance_only.then_some(&[][..]),
        max_bytes,
        MAX_RECOVERY_OBJECTS,
        false,
    )?;
    graph.renumber_objects();
    let mut bytes = Vec::new();
    graph.save_to(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err("Note recovery graph exceeds the byte ceiling".into());
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

// None captures a note thread. A text box omits thread metadata and, when
// bound to a live target, its document-owned fields as well.
fn capture_annotation_graph(
    source: &impl PdfObjectSource,
    root: ObjectId,
    related_notes: &[(ObjectId, i64)],
    live_fields: Option<&[&[u8]]>,
    max_bytes: usize,
    max_objects: usize,
    allow_unavailable: bool,
) -> Result<(Document, usize)> {
    // The parser already owns the document's reply index. Visit only this
    // note's descendants instead of rescanning every annotation per note. A
    // popup sits on its annotation's page.
    let mut annotation_refs = Vec::new();
    let mut annotation_seen = HashSet::new();
    let mut parents = HashMap::new();
    for (id, page) in std::iter::once((root, 0)).chain(related_notes.iter().copied()) {
        let popup = live_fields
            .is_none()
            .then(|| annotation_related_ref(source.dictionary(id).ok()?, b"Popup"))
            .flatten();
        if let Some(popup) = popup {
            parents.insert(popup, id);
        }
        for id in std::iter::once(id).chain(popup) {
            if annotation_seen.insert(id) {
                annotation_refs.push((id, page));
            }
        }
    }
    let mut pending: Vec<_> = annotation_refs.iter().map(|(id, _)| *id).collect();
    let mut graph = Document::with_version("1.7");
    let mut budget = 0usize;
    while let Some(reference) = pending.pop() {
        if graph.objects.contains_key(&reference) {
            continue;
        }
        if graph.objects.len() >= max_objects {
            return Err("Note recovery graph exceeds the object ceiling".into());
        }
        let source_object = source.object(reference)?;
        if !allow_unavailable
            && source_object
                .as_stream()
                .is_ok_and(|stream| is_unread_base_stream(source, stream))
        {
            return Err("Note recovery requires unavailable source stream bytes".into());
        }
        if source_object
            .as_stream()
            .is_ok_and(|stream| stream.content.len() > max_bytes)
        {
            return Err("Note recovery stream exceeds the byte ceiling".into());
        }
        let mut object = source_object.clone();
        if let Object::Dictionary(dict) = &mut object {
            let kind = dict.get(b"Type").and_then(Object::as_name);
            if matches!(kind, Ok(b"Page" | b"Pages" | b"Catalog")) {
                return Err("Note recovery graph crosses into the page tree".into());
            }
            if annotation_seen.contains(&reference) {
                dict.remove(b"P");
                if live_fields.is_none() {
                    if let Ok(Object::Reference(_)) = dict.get(b"Subtype") {
                        let name = annotation_subtype_name(source, dict);
                        dict.set("Subtype", Object::Name(name.into_bytes()));
                    }
                    if let Some(&owner) = parents.get(&reference) {
                        dict.set("Parent", owner);
                    }
                }
                if let Ok(Object::Dictionary(popup)) = dict.get_mut(b"Popup") {
                    popup.remove(b"P");
                    popup.set("Parent", reference);
                }
                // Markup always receives fresh paint for its current quads and colour.
                if reference == root && canonical_markup_subtype(dict).is_some() {
                    dict.remove(b"AP");
                }
            }
            if let Some(extra) = live_fields.filter(|_| reference == root) {
                for key in TEXT_BOX_METADATA_FIELDS.iter().chain(extra) {
                    dict.remove(key);
                }
            }
        }
        inspect_recovery_object_with_limit(&object, 0, &mut budget, max_bytes, &mut |id| {
            pending.push(id)
        })?;
        graph.set_object(reference, object);
    }
    let (annots, pages): (Vec<_>, Vec<_>) = annotation_refs
        .into_iter()
        .map(|(id, page)| (Object::Reference(id), Object::Integer(page)))
        .unzip();
    graph.trailer.set("Root", Object::Reference(root));
    graph.trailer.set("EVBAnnots", annots);
    graph.trailer.set("EVBPages", pages);
    Ok((graph, budget))
}

/// Each recovered annotation and its page's offset from the root's page.
fn recovery_members(graph: &Document) -> Result<Vec<(ObjectId, i64)>> {
    let annots = graph.trailer.get(b"EVBAnnots")?.as_array()?;
    // Older graphs have no offsets: all sat on the root's page.
    let zeros = vec![Object::Integer(0); annots.len()];
    let pages = graph
        .trailer
        .get(b"EVBPages")
        .map_or(Ok(&zeros), Object::as_array)?;
    if annots.len() != pages.len() {
        return Err("Note recovery pages do not match its annotations".into());
    }
    let member =
        |(id, page): (&Object, &Object)| -> Result<_> { Ok((id.as_reference()?, page.as_i64()?)) };
    annots.iter().zip(pages).map(member).collect()
}

/// Save and preview extract original paint from the parent's immutable lease.
/// Its graph admission matches the existing retained native document budgets;
/// ordinary inline undo snapshots keep their smaller 1 MiB/1024-object limits.
pub(crate) fn hydrate_text_box_original_appearances_from_source<'a, S: ByteSource>(
    editors: impl IntoIterator<Item = &'a mut TextBoxMutation>,
    mut source: SourcePdf<S>,
) -> Result<()> {
    let mut base = source.take_append_base()?;
    let mut remaining = MAX_SIDECAR_BYTES;
    let mut stream_budget = MAX_SIDECAR_BYTES;
    for editor in editors {
        let Some(original) = &mut editor.original_appearance else {
            continue;
        };
        let Some(id) = original.source_annotation_id.as_deref() else {
            continue;
        };
        let root =
            parse_pdf_object_ref(id).ok_or("Invalid original appearance source annotation id")?;
        if !annotation_subtype_name(&base, base.dictionary(root)?).eq_ignore_ascii_case("FreeText")
        {
            return Err("Original appearance source is not FreeText".into());
        }
        let extra = editor
            .annotation_id
            .as_ref()
            .map_or(&[][..], |_| TEXT_BOX_LIVE_FIELDS);
        let capture = |base: &IncrementalDocument, indexed| {
            capture_annotation_graph(
                base,
                root,
                &[],
                Some(extra),
                remaining,
                MAX_COLLECTION_ITEMS,
                indexed,
            )
        };
        for &id in capture(&base, true)?.0.objects.keys() {
            if base.unavailable_base_streams.contains(&id) {
                base.materialize_base_stream(
                    &source,
                    id,
                    stream_budget.min(MAX_DECOMPRESSED_PDF_STREAM_BYTES),
                )?;
                let stream = base.get_prev_documents().get_object(id)?.as_stream()?;
                stream_budget = stream_budget
                    .checked_sub(stream.content.len())
                    .ok_or("Original appearance source streams exceed their byte ceiling")?;
            }
        }
        let (graph, bytes) = capture(&base, false)?;
        remaining -= bytes;
        original.source_graph = Some(graph);
    }
    Ok(())
}

// Kept in undo snapshots for recreation, replaced only on a live annotation.
const TEXT_BOX_LIVE_FIELDS: &[&[u8]] = &[b"A", b"AA", b"AF", b"OC"];

// Appearance restoration owns the original painting/geometry wrapper and text
// encoding. The live annotation owns its layer, structure, identity and thread links.
pub(crate) const TEXT_BOX_METADATA_FIELDS: &[&[u8]] = &[
    b"StructParent",
    b"NM",
    b"T",
    b"CreationDate",
    b"M",
    b"Subj",
    b"Popup",
    b"IRT",
    b"RT",
    b"State",
    b"StateModel",
    b"ExData",
];

pub(crate) fn restore_text_box_recovery(
    document: &mut impl PdfObjectStore,
    original: &TextBoxOriginalAppearance,
    root: ObjectId,
    (page, page_rotation, bounds): (ObjectId, i64, PdfRect),
    current: Option<&Dictionary>,
    editor: &TextBoxMutation,
    modified_at: &str,
) -> Result<()> {
    // The text box snapshot strips /Popup, so the restore writes no popup and
    // reserves no number for one.
    let mut snapshot;
    let graph = if let Some(graph) = &original.source_graph {
        graph
    } else {
        let data = original
            .recovery_data
            .as_deref()
            .ok_or("Original appearance requires its retained immutable source")?;
        snapshot = decode_note_recovery(data)?;
        if current.is_some() {
            let id = snapshot.trailer.get(b"Root")?.as_reference()?;
            let dict = snapshot.get_dictionary_mut(id)?;
            for key in TEXT_BOX_METADATA_FIELDS.iter().chain(TEXT_BOX_LIVE_FIELDS) {
                dict.remove(key);
            }
            snapshot.prune_objects();
        }
        &snapshot
    };
    restore_recovery_graph(document, graph, root, None, |_, _| Ok(page))?;
    let contents = document
        .dictionary(root)?
        .get(b"Contents")
        .ok()
        .and_then(|value| document.resolved(value).ok())
        .filter(|value| pdf_string_to_text(value).as_deref() == Some(editor.text.as_str()))
        .cloned()
        .unwrap_or_else(|| text_object(&editor.text));
    let dict = document.dictionary_mut(root)?;
    let extra = current.map_or(&[][..], |_| TEXT_BOX_LIVE_FIELDS);
    for key in TEXT_BOX_METADATA_FIELDS.iter().chain(extra) {
        dict.remove(key);
        if let Some(value) = current.and_then(|dict| dict.get(key).ok()) {
            dict.set(key.to_vec(), value.clone());
        }
    }
    dict.set("Contents", contents);
    place_text_box(document, root, page_rotation, bounds, editor, modified_at)
}

pub(crate) fn place_text_box(
    document: &mut impl PdfObjectStore,
    root: ObjectId,
    page_rotation: i64,
    bounds: PdfRect,
    editor: &TextBoxMutation,
    modified_at: &str,
) -> Result<()> {
    let dict = document.dictionary(root)?;
    if !annotation_subtype_name(document, dict).eq_ignore_ascii_case("FreeText") {
        return Err("Original appearance root is not FreeText".into());
    }
    let previous = crate::annotation_parse::read_annotation_rect(document, dict)?;
    let dict = document.dictionary_mut(root)?;
    // The form, its matrix and its resources are local to the annotation.
    // Only its placement moves. Use the same validated visible bounds as a
    // fresh appearance, keeping any private layout rectangle in step.
    if !near(previous, bounds, 1e-3) {
        if (previous.width() - bounds.width()).abs() > 0.01
            || (previous.height() - bounds.height()).abs() > 0.01
        {
            return Err("Original FreeText appearance cannot be resized".into());
        }
        if crate::text_box_font::editor_geometry(dict).is_some() {
            crate::text_box_font::write_editor_geometry(
                dict,
                editor.rect,
                i64::from(editor.rotation),
                page_rotation,
                bounds,
            );
        } else {
            dict.set("Rect", rect_object(bounds));
        }
    }
    set_text_box_metadata(dict, editor, modified_at, false);
    Ok(())
}

pub(crate) fn inspect_recovery_object(
    object: &Object,
    depth: usize,
    budget: &mut usize,
    on_ref: &mut impl FnMut(ObjectId),
) -> Result<()> {
    inspect_recovery_object_with_limit(object, depth, budget, MAX_RECOVERY_BYTES, on_ref)
}

fn inspect_recovery_object_with_limit(
    object: &Object,
    depth: usize,
    budget: &mut usize,
    max_bytes: usize,
    on_ref: &mut impl FnMut(ObjectId),
) -> Result<()> {
    if depth > 64 {
        return Err("Note recovery graph nesting exceeds the ceiling".into());
    }
    *budget = budget.saturating_add(16);
    match object {
        Object::Reference(id) => on_ref(*id),
        Object::Array(values) => {
            for value in values {
                inspect_recovery_object_with_limit(value, depth + 1, budget, max_bytes, on_ref)?;
            }
        }
        Object::Dictionary(dict) => {
            for (key, value) in dict.iter() {
                *budget = budget.saturating_add(key.len());
                inspect_recovery_object_with_limit(value, depth + 1, budget, max_bytes, on_ref)?;
            }
        }
        Object::Stream(stream) => {
            *budget = budget.saturating_add(stream.content.len());
            inspect_recovery_object_with_limit(
                &Object::Dictionary(stream.dict.clone()),
                depth + 1,
                budget,
                max_bytes,
                on_ref,
            )?;
        }
        Object::String(bytes, _) | Object::Name(bytes) => {
            *budget = budget.saturating_add(bytes.len())
        }
        _ => {}
    }
    if *budget > max_bytes {
        return Err("Note recovery graph exceeds the byte ceiling".into());
    }
    Ok(())
}

pub(crate) fn decode_note_recovery(data: &str) -> Result<Document> {
    decode_recovery(data, false)
}

fn decode_recovery(data: &str, markup: bool) -> Result<Document> {
    if data.is_empty() || data.len() > MAX_RECOVERY_BYTES * 2 || !data.len().is_multiple_of(2) {
        return Err("Invalid note recovery graph size".into());
    }
    let bytes = data
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digit = |byte: u8| match byte {
                b'0'..=b'9' => Ok(byte - b'0'),
                b'a'..=b'f' => Ok(byte - b'a' + 10),
                _ => Err("Invalid note recovery graph encoding"),
            };
            Ok((digit(pair[0])? << 4) | digit(pair[1])?)
        })
        .collect::<std::result::Result<Vec<u8>, &str>>()?;
    preflight_pdf_object_graph(&bytes, MAX_RECOVERY_BYTES, MAX_RECOVERY_OBJECTS)?;
    let graph = Document::load_mem_with_options(
        &bytes,
        lopdf::LoadOptions::with_max_decompressed_size(MAX_RECOVERY_BYTES),
    )?;
    if graph.objects.len() > MAX_RECOVERY_OBJECTS {
        return Err("Note recovery graph exceeds the object ceiling".into());
    }
    let root = graph.trailer.get(b"Root")?.as_reference()?;
    let dict = graph.get_dictionary(root)?;
    if markup {
        if canonical_markup_subtype(dict).is_none() {
            return Err("Markup recovery root is not text markup".into());
        }
    } else if !matches!(annotation_subtype(dict).as_str(), "text" | "freetext") {
        return Err("Note recovery root is not a note".into());
    }
    let members = recovery_members(&graph)?;
    let annotation_refs: HashSet<_> = members.iter().map(|(id, _)| *id).collect();
    let mut budget = 0;
    for (id, object) in &graph.objects {
        let mut missing = false;
        inspect_recovery_object(object, 0, &mut budget, &mut |id| {
            missing |= !graph.objects.contains_key(&id);
        })?;
        if missing {
            return Err("Note recovery graph has an external reference".into());
        }
        if let Object::Dictionary(dict) = object {
            let kind = dict.get(b"Type").and_then(Object::as_name);
            if (annotation_refs.contains(id) && dict.has(b"P"))
                || matches!(kind, Ok(b"Page" | b"Pages" | b"Catalog"))
            {
                return Err("Note recovery graph contains page ownership".into());
            }
        }
    }
    for (id, _) in members {
        if annotation_subtype(graph.get_dictionary(id)?).is_empty() {
            return Err("Note recovery annotation is missing its subtype".into());
        }
    }
    Ok(graph)
}

fn remap_recovery_object(object: &mut Object, refs: &HashMap<ObjectId, ObjectId>) {
    match object {
        // Only objects the revision writes are renumbered; a reference to any
        // other object is null, as it would be in the saved file.
        Object::Reference(id) => *object = refs.get(id).map_or(Object::Null, |id| (*id).into()),
        Object::Array(values) => {
            for value in values {
                remap_recovery_object(value, refs);
            }
        }
        Object::Dictionary(dict) | Object::Stream(Stream { dict, .. }) => {
            for (_, value) in dict.iter_mut() {
                remap_recovery_object(value, refs);
            }
        }
        _ => {}
    }
}

/// Clone every object to fresh references, including reply /IRT and popup
/// /Parent links. Retired PDF references are never resurrected as identities.
/// Each annotation returns to its own page, as far from the note's page as it
/// was, found through `pages` in the document being written.
pub(crate) fn restore_thread<S: PdfObjectStore>(
    document: &mut S,
    data: &str,
    (root, popup): (ObjectId, Option<ObjectId>),
    page_number: u32,
    pages: &PageLookup<'_>,
) -> Result<Vec<(ObjectId, ObjectId)>> {
    let graph = decode_recovery(data, popup.is_none())?;
    restore_recovery_graph(document, &graph, root, popup, |document: &S, offset| {
        let number = u32::try_from(i64::from(page_number) + offset).unwrap_or(0);
        pages.page_id(document, number)
    })
}

fn restore_recovery_graph<S: PdfObjectStore>(
    document: &mut S,
    graph: &Document,
    root: ObjectId,
    popup: Option<ObjectId>,
    mut page_of: impl FnMut(&S, i64) -> Result<ObjectId>,
) -> Result<Vec<(ObjectId, ObjectId)>> {
    let old_root = graph.trailer.get(b"Root")?.as_reference()?;
    let old_popup = annotation_related_ref(graph.get_dictionary(old_root)?, b"Popup");
    let mut refs = HashMap::from([(old_root, root)]);
    refs.extend(old_popup.zip(popup));
    for (id, object) in &graph.objects {
        if should_write_incremental_object(object) {
            refs.entry(*id).or_insert_with(|| document.new_object_id());
        }
    }
    let mut members = Vec::new();
    for (id, offset) in recovery_members(graph)? {
        let target = refs
            .get(&id)
            .ok_or("Note recovery annotation is not writable")?;
        members.push((*target, page_of(document, offset)?));
    }
    for (id, source_object) in &graph.objects {
        let Some(&target) = refs.get(id) else {
            continue;
        };
        let mut object = source_object.clone();
        remap_recovery_object(&mut object, &refs);
        if let Some((_, page)) = members.iter().find(|(member, _)| *member == target) {
            object.as_dict_mut()?.set("P", Object::Reference(*page));
        }
        document.put_object(target, object);
    }
    Ok(members)
}
