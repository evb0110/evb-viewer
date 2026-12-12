//! Page-local appearance composition shares the print path's geometry, widget
//! state, markup synthesis, optional content and NoRotate behavior. The slice
//! reader has already selected the annotation list in source-reference space.
use super::*;

pub(crate) fn flatten_viewer_appearances(
    document: &mut Document,
    page_id: ObjectId,
    source_streams: &HashMap<ObjectId, (u64, u64)>,
    print: bool,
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
    // Balance the state even when page content left a transform or clip active.
    let previous = page.remove(b"Contents");
    let mut contents = Vec::new();
    if let Some(object) = previous {
        let original = match document.resolved(&object)? {
            Object::Array(items) => items.clone(),
            Object::Stream(_) => vec![object],
            _ => return Err("Invalid page content in viewer appearance composition".into()),
        };
        contents.push(Object::Reference(
            document.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec())),
        ));
        contents.extend(original);
        contents.push(Object::Reference(
            document.add_object(Stream::new(Dictionary::new(), b"\nQ\n".to_vec())),
        ));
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
