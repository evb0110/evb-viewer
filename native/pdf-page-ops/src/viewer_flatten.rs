//! Page-local appearance composition shares the print path's geometry, widget
//! state, markup synthesis, optional content and NoRotate behavior. The slice
//! reader has already selected the annotation list in source-reference space.
use super::*;

pub(crate) fn flatten_viewer_appearances<S: ByteSource + ?Sized>(
    document: &mut Document,
    page_id: ObjectId,
    source_streams: &HashMap<ObjectId, (u64, u64)>,
    print: bool,
    source: &S,
) -> Result<()> {
    if !document.get_dictionary(page_id)?.has(b"Annots") {
        return Ok(());
    }
    let context = PrintOcContext::for_intent(
        document,
        if print {
            OptionalContentMode::Print
        } else {
            OptionalContentMode::Preserve
        },
    )?;
    let mut fonts = PrintFonts::default();
    let mut report = PrintLayoutReport::default();
    let mut omitted = HashSet::new();
    let mut anchors = HashMap::new();
    materialize_print_appearances_for_layout(
        document,
        page_id,
        1,
        &context,
        &mut fonts,
        &mut report,
        &mut omitted,
        &mut anchors,
        WidgetMode::Projected,
        Some(source_streams),
    )?;
    fonts.embed(document)?;
    let page = document.get_dictionary(page_id)?;
    let mut resources = dictionary_entry(document, page, b"Resources")?;
    let mut xobjects = dictionary_entry(document, &resources, b"XObject")?;
    let mut gs = dictionary_entry(document, &resources, b"ExtGState")?;
    let mut content = Vec::new();
    let placement = AppearancePage {
        page_id,
        page_number: 1,
        visible_box: resolve_page_view(document, page_id)?,
        rotation: resolve_page_rotation(document, page_id)?,
        source_streams: Some(source_streams),
    };
    flatten_printable_annotations_on_sheet(
        document,
        &placement,
        PdfMatrix::IDENTITY,
        &context,
        &mut xobjects,
        &mut gs,
        &mut content,
        &mut report,
        &omitted,
        &anchors,
    )?;
    // Inspect graphics-state balance before mutating `/Contents` so burned-in
    // annotations always draw in clean page space even when the page has
    // unmatched `Q` underflows or leftover open `q` frames.
    // Note that in viewer slices, original content streams remain unloaded
    // placeholders backed by `source_streams`; hydrate a tiny temporary view of
    // just `/Contents` to check balance and isolate underflow pages cleanly.
    let page_snapshot = document.get_dictionary(page_id)?.clone();
    let content_view =
        materialize_contents_for_balance(document, &page_snapshot, source_streams, source)?;
    let (underflow, open_depth) =
        scan_page_graphics_state(&content_view, &page_snapshot, None, None).unwrap_or((0, 0));
    let page = document.get_dictionary_mut(page_id)?;
    page.remove(b"Annots");
    if content.is_empty() {
        return Ok(());
    }
    resources.set("XObject", xobjects);
    if !gs.is_empty() {
        resources.set("ExtGState", gs);
    }
    page.set("Resources", resources);
    // Balance the state even when page content left a transform, clip, or
    // unmatched `Q` active.
    let previous = page.remove(b"Contents");
    let mut contents = Vec::new();
    if let Some(object) = previous {
        if underflow > 0 {
            let mut isolated = b"q\n".to_vec();
            append_isolated_page_content_for_print(
                &content_view,
                &page_snapshot,
                1,
                &mut isolated,
            )?;
            isolated.extend_from_slice(b"\nQ\n");
            contents.push(Object::Reference(
                document.add_object(Stream::new(Dictionary::new(), isolated)),
            ));
        } else {
            let original = match document.resolved(&object)? {
                Object::Array(items) => items.clone(),
                Object::Stream(_) => vec![object],
                _ => return Err("Invalid page content in viewer appearance composition".into()),
            };
            contents.push(Object::Reference(
                document.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec())),
            ));
            contents.extend(original);
            let mut restores = Vec::with_capacity(1 + (open_depth + 1) * 2);
            restores.push(b'\n');
            for _ in 0..=open_depth {
                restores.extend_from_slice(b"Q\n");
            }
            contents.push(Object::Reference(
                document.add_object(Stream::new(Dictionary::new(), restores)),
            ));
        }
    }
    contents.push(Object::Reference(
        document.add_object(Stream::new(Dictionary::new(), content)),
    ));
    document
        .get_dictionary_mut(page_id)?
        .set("Contents", contents);
    Ok(())
}

fn dictionary_entry(document: &Document, parent: &Dictionary, key: &[u8]) -> Result<Dictionary> {
    match parent.get(key) {
        Ok(value) => match document.resolved(value)? {
            Object::Null => Ok(Dictionary::new()),
            value => Ok(value.as_dict()?.clone()),
        },
        Err(_) => Ok(Dictionary::new()),
    }
}

/// Builds a lightweight `Document` holding only the page's `/Contents` stream
/// objects hydrated from `source_streams` so `scan_page_graphics_state` and
/// `append_isolated_page_content_for_print` see the real stream bytes.
fn materialize_contents_for_balance<S: ByteSource + ?Sized>(
    document: &Document,
    page: &Dictionary,
    source_streams: &HashMap<ObjectId, (u64, u64)>,
    source: &S,
) -> Result<Document> {
    let mut view = Document::with_version(document.version.clone());
    let Ok(contents_obj) = page.get(b"Contents") else {
        return Ok(view);
    };
    let mut stream_ids = Vec::new();
    let mut queue = vec![contents_obj.clone()];
    let mut seen = HashSet::new();
    while let Some(obj) = queue.pop() {
        match obj {
            Object::Reference(id) => {
                if !seen.insert(id) {
                    continue;
                }
                if let Ok(resolved) = document.get_object(id) {
                    match resolved {
                        Object::Stream(_) => stream_ids.push(id),
                        Object::Array(items) => {
                            view.objects.insert(id, Object::Array(items.clone()));
                            queue.extend(items.iter().cloned());
                        }
                        Object::Reference(next) => {
                            view.objects.insert(id, Object::Reference(*next));
                            queue.push(Object::Reference(*next));
                        }
                        _ => {}
                    }
                }
            }
            Object::Array(items) => queue.extend(items),
            _ => {}
        }
    }
    let mut total_bytes: u64 = 0;
    for id in stream_ids {
        let Ok(Object::Stream(stream)) = document.get_object(id) else {
            continue;
        };
        let mut hydrated = stream.clone();
        if let Some(&(offset, byte_len)) = source_streams.get(&id) {
            total_bytes = total_bytes.saturating_add(byte_len);
            if total_bytes > MAX_DECOMPRESSED_PDF_STREAM_BYTES as u64 {
                return Ok(Document::with_version(document.version.clone()));
            }
            let mut raw = vec![0u8; byte_len as usize];
            source.read_at(offset, &mut raw).map_err(io_domain_error)?;
            hydrated.content = raw;
            hydrated.start_position = None;
        }
        view.objects.insert(id, Object::Stream(hydrated));
    }
    Ok(view)
}
