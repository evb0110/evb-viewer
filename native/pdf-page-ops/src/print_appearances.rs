//! Missing print appearances: what a stock reader draws for a printed
//! annotation without a usable /AP, stored as its normal appearance.

use super::*;
use crate::annotations::{TextAlignment, TextSizePolicy};
use crate::synthesized_appearance::{
    annotation_colour, annotation_inner_rect, border_dash, colour_operands, ellipse_path,
    rectangle_appearance,
};

#[path = "print_free_text.rs"]
mod free_text;
pub(crate) use free_text::PrintFonts;
use free_text::{
    append_laid_out_text_body, missing_free_text_appearance, FreeTextAppearance, PrintTextBody,
    PrintTextFlow,
};

const FIELD_FLAG_MULTILINE: i64 = 1 << 12;
const FIELD_FLAG_PASSWORD: i64 = 1 << 13;
const FIELD_FLAG_RADIO: i64 = 1 << 15;
const FIELD_FLAG_PUSHBUTTON: i64 = 1 << 16;
const FIELD_FLAG_RADIOS_IN_UNISON: i64 = 1 << 25;
const MAX_FIELD_PARENT_DEPTH: usize = 64;

fn is_valid_appearance_stream_with_streams(
    document: &impl PdfObjectSource,
    stream: &Stream,
    backed_nonempty: bool,
) -> bool {
    if stream.content.is_empty() && !backed_nonempty {
        return true;
    }
    if read_appearance_bbox(document, stream).is_none() {
        return false;
    }
    if let Ok(matrix) = stream.dict.get(b"Matrix") {
        let Some(m) = numbers(document, matrix, 6) else {
            return false;
        };
        if !m.iter().all(|v| v.is_finite()) || m[0] * m[3] - m[1] * m[2] == 0.0 {
            return false;
        }
    }
    true
}

fn is_valid_appearance_stream(document: &impl PdfObjectSource, stream: &Stream) -> bool {
    is_valid_appearance_stream_with_streams(document, stream, false)
}

fn is_backed_nonempty_stream(
    id: Option<ObjectId>,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> bool {
    let (Some(id), Some(streams)) = (id, source_streams) else {
        return false;
    };
    streams.get(&id).is_some_and(|&(_, len)| len > 0)
}

/// The stored normal appearance print draws. Structural sources keep stream
/// dictionaries without reading their bytes.
pub(super) fn annotation_normal_appearance<'a>(
    document: &'a impl PdfObjectSource,
    annotation: &'a Dictionary,
) -> Option<&'a Stream> {
    let object = normal_appearance_object(document, annotation)?;
    let stream = document.resolved(object).ok()?.as_stream().ok()?;
    is_valid_appearance_stream(document, stream).then_some(stream)
}

/// Like `annotation_normal_appearance`, while treating unread source-backed
/// streams with `len > 0` as non-empty so sparse loads validate `/BBox` and
/// `/Matrix` identically to eager loads.
pub(super) fn annotation_normal_appearance_with_streams<'a>(
    document: &'a Document,
    annotation: &'a Dictionary,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> Option<&'a Stream> {
    let object = normal_appearance_object(document, annotation)?;
    let (id, resolved) = document.dereference(object).ok()?;
    let stream = resolved.as_stream().ok()?;
    let backed = is_backed_nonempty_stream(id, source_streams);
    is_valid_appearance_stream_with_streams(document, stream, backed).then_some(stream)
}

/// Preserve the indirect reference when a sparse source only has a stream skeleton.
pub(super) fn normal_appearance_object<'a>(
    document: &'a impl PdfObjectSource,
    annotation: &'a Dictionary,
) -> Option<&'a Object> {
    let appearances = document
        .resolved(annotation.get(b"AP").ok()?)
        .ok()?
        .as_dict()
        .ok()?;
    let normal = appearances.get(b"N").ok()?;
    match document.resolved(normal).ok()? {
        Object::Stream(_) => Some(normal),
        Object::Dictionary(states) => {
            let state = document
                .resolved(annotation.get(b"AS").ok()?)
                .ok()?
                .as_name()
                .ok()?;
            states.get(state).ok()
        }
        _ => None,
    }
}

/// The subtypes EVB draws itself: FreeText and those `synthesized_appearance`
/// draws. Auto printing leaves other subtypes, such as form fields, to the
/// printer; composed print additionally synthesizes text markups and basic
/// widgets.
const EVB_DRAWN_SUBTYPES: [&[u8]; 8] = [
    b"FreeText",
    b"Text",
    b"Square",
    b"Circle",
    b"Line",
    b"PolyLine",
    b"Polygon",
    b"Ink",
];

const EVB_SHAPE_SUBTYPES: [&[u8]; 7] = [
    b"Text",
    b"Square",
    b"Circle",
    b"Line",
    b"PolyLine",
    b"Polygon",
    b"Ink",
];

/// The ceiling for one embedded font program FreeText synthesis reads.
const FONT_PROGRAM_BYTES: usize = 16 * 1024 * 1024;
/// The font program bytes one print job reads in all.
const FONT_PROGRAMS_BYTES: usize = 64 * 1024 * 1024;
/// The stream-backed `/RC` bytes one Auto print job hydrates in all.
const RICH_TEXT_STREAMS_BYTES: usize = 16 * 1024 * 1024;

/// The font dictionaries a FreeText's text may use, in order: its own /DR, its
/// page's inherited resources and the AcroForm /DR. A page needs no MediaBox.
fn free_text_fonts(
    document: &Document,
    annotation: &Dictionary,
    page_id: ObjectId,
) -> Result<Vec<Dictionary>> {
    let page_resources = resolve_inherited_object(document, page_id, b"Resources")?;
    let acroform = document
        .catalog()?
        .get(b"AcroForm")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_dict().ok());
    let resources = [
        annotation.get(b"DR").ok(),
        page_resources,
        acroform.and_then(|d| d.get(b"DR").ok()),
    ];
    Ok(resources
        .into_iter()
        .filter_map(|r| {
            let r = document.dereference(r?).ok()?.1.as_dict().ok()?;
            document
                .dereference(r.get(b"Font").ok()?)
                .ok()?
                .1
                .as_dict()
                .ok()
                .cloned()
        })
        .collect())
}

/// A font's embedded TrueType program, through its first descendant font.
fn font_program_id(document: &Document, font: &Object) -> Option<ObjectId> {
    let mut font = document.dereference(font).ok()?.1.as_dict().ok()?;
    if let Ok(descendants) = font.get(b"DescendantFonts") {
        let first = document
            .dereference(descendants)
            .ok()?
            .1
            .as_array()
            .ok()?
            .first()?;
        font = document.dereference(first).ok()?.1.as_dict().ok()?;
    }
    let descriptor = document
        .dereference(font.get(b"FontDescriptor").ok()?)
        .ok()?
        .1;
    descriptor
        .as_dict()
        .ok()?
        .get(b"FontFile2")
        .ok()?
        .as_reference()
        .ok()
}

/// The embedded font programs a missing FreeText appearance on the page may
/// draw with: the only source streams Auto reads from a structural load. A
/// lookup that fails leaves its fonts out, so synthesis uses its fallbacks.
fn free_text_font_programs(document: &Document, page_id: ObjectId) -> Vec<ObjectId> {
    let Ok(page) = document.get_dictionary(page_id) else {
        return Vec::new();
    };
    let Ok(Some((_, annots))) = read_optional_page_annots(document, page) else {
        return Vec::new();
    };
    let mut programs = Vec::new();
    for item in annots {
        let Ok(annotation) = document.dereference(item).and_then(|(_, v)| v.as_dict()) else {
            continue;
        };
        if resolved_subtype(document, annotation) == Some(b"FreeText")
            && is_printed(document, annotation)
            && annotation_normal_appearance(document, annotation).is_none()
        {
            for fonts in free_text_fonts(document, annotation, page_id).unwrap_or_default() {
                programs.extend(
                    fonts
                        .iter()
                        .filter_map(|(_, font)| font_program_id(document, font)),
                );
            }
        }
    }
    programs
}

/// Reads the unread font programs that missing FreeText appearances may draw
/// with, each by its byte range, at most `FONT_PROGRAMS_BYTES` in all; a
/// program the annotations share is read once. A program above its own
/// ceiling or past the budget, or one the source cannot read, stays unread,
/// and synthesis skips it as an unusable program.
fn read_font_programs<S: ByteSource>(
    incremental: &mut IncrementalDocument,
    source: &SourcePdf<S>,
    page_ids: &BTreeMap<u32, ObjectId>,
) {
    read_font_programs_within(incremental, source, page_ids, FONT_PROGRAMS_BYTES);
}

fn read_font_programs_within<S: ByteSource>(
    incremental: &mut IncrementalDocument,
    source: &SourcePdf<S>,
    page_ids: &BTreeMap<u32, ObjectId>,
    budget: usize,
) {
    let programs = page_ids
        .values()
        .flat_map(|page_id| free_text_font_programs(&incremental.previous_document, *page_id))
        .collect::<std::collections::BTreeSet<_>>();
    let mut left = budget;
    for id in programs {
        if !incremental.unavailable_base_streams.contains(&id) {
            continue;
        }
        let ceiling = FONT_PROGRAM_BYTES.min(left);
        if incremental
            .materialize_base_stream(source as StructuralSource, id, ceiling)
            .is_ok()
        {
            let read = incremental
                .previous_document
                .get_object(id)
                .and_then(Object::as_stream)
                .map_or(0, |stream| stream.content.len());
            left = left.saturating_sub(read);
        }
    }
}

/// Hydrates unread indirect `/RC` streams on printable FreeText annotations
/// lacking `/AP` and `/Contents`, each bounded by `MAX_RICH_TEXT_BYTES`.
fn read_free_text_rc_streams<S: ByteSource>(
    incremental: &mut IncrementalDocument,
    source: &SourcePdf<S>,
    page_ids: &BTreeMap<u32, ObjectId>,
) {
    let mut rc_streams = std::collections::BTreeSet::new();
    for &page_id in page_ids.values() {
        let Ok(page) = incremental.previous_document.get_dictionary(page_id) else {
            continue;
        };
        let Ok(Some((_, annots))) = read_optional_page_annots(&incremental.previous_document, page)
        else {
            continue;
        };
        for item in annots {
            let Ok(annotation) = incremental
                .previous_document
                .dereference(item)
                .and_then(|(_, v)| v.as_dict())
            else {
                continue;
            };
            if resolved_subtype(&incremental.previous_document, annotation) == Some(b"FreeText")
                && is_printed(&incremental.previous_document, annotation)
                && annotation_normal_appearance(&incremental.previous_document, annotation)
                    .is_none()
            {
                if let Some(id) = crate::rich_text::free_text_rc_stream_id(
                    &incremental.previous_document,
                    annotation,
                ) {
                    rc_streams.insert(id);
                }
            }
        }
    }
    let mut left = RICH_TEXT_STREAMS_BYTES;
    for id in rc_streams {
        if !incremental.unavailable_base_streams.contains(&id) {
            continue;
        }
        let ceiling = crate::rich_text::MAX_RICH_TEXT_BYTES.min(left);
        if ceiling == 0 {
            break;
        }
        if incremental
            .materialize_base_stream(source as StructuralSource, id, ceiling)
            .is_ok()
        {
            let read = incremental
                .previous_document
                .get_object(id)
                .and_then(Object::as_stream)
                .map_or(0, |stream| stream.content.len());
            left = left.saturating_sub(read);
        }
    }
}

/// Hydrates only the small annotation streams (embedded TrueType font programs,
/// FreeText `/RC` streams, and text-widget `/V` streams) that composed print
/// appearance synthesis needs on `page_ids`, keeping image and content streams
/// unread in `source`.
pub(crate) fn hydrate_composed_print_streams<S: ByteSource>(
    document: &mut Document,
    source: &S,
    source_streams: &HashMap<ObjectId, (u64, u64)>,
    page_ids: &[ObjectId],
) {
    let mut font_programs = std::collections::BTreeSet::new();
    let mut rc_streams = std::collections::BTreeSet::new();
    let mut widget_v_streams = std::collections::BTreeSet::new();

    for &page_id in page_ids {
        let Ok(page) = document.get_dictionary(page_id) else {
            continue;
        };
        let Ok(Some((_, annots))) = read_optional_page_annots(document, page) else {
            continue;
        };
        for item in annots {
            let (widget_id, annotation) = match item {
                Object::Reference(id) => match document.get_dictionary(*id) {
                    Ok(dict) => (Some(*id), dict),
                    Err(_) => continue,
                },
                Object::Dictionary(dict) => (None, dict),
                _ => continue,
            };
            if !is_printed(document, annotation)
                || annotation_normal_appearance_with_streams(
                    document,
                    annotation,
                    Some(source_streams),
                )
                .is_some()
            {
                continue;
            }
            match resolved_subtype(document, annotation) {
                Some(b"FreeText") => {
                    for fonts in free_text_fonts(document, annotation, page_id).unwrap_or_default()
                    {
                        font_programs.extend(
                            fonts
                                .iter()
                                .filter_map(|(_, font)| font_program_id(document, font)),
                        );
                    }
                    if let Some(id) = crate::rich_text::free_text_rc_stream_id(document, annotation)
                    {
                        rc_streams.insert(id);
                    }
                }
                Some(b"Widget") => {
                    let field =
                        collect_inherited_widget_field(document, annotation, widget_id, page_id);
                    if field.ft.as_deref() == Some(b"Tx") {
                        for fonts in &field.dr_dicts {
                            font_programs.extend(
                                fonts
                                    .iter()
                                    .filter_map(|(_, font)| font_program_id(document, font)),
                            );
                        }
                        if let Some(id) = widget_value_stream_id(document, annotation, widget_id) {
                            widget_v_streams.insert(id);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let hydrate_one = |doc: &mut Document, id: ObjectId, ceiling: usize| -> Option<usize> {
        let &(offset, byte_len) = source_streams.get(&id)?;
        let byte_len = usize::try_from(byte_len).ok()?;
        if byte_len == 0 || byte_len > ceiling {
            return None;
        }
        let stream = doc.objects.get_mut(&id)?.as_stream_mut().ok()?;
        if !stream.content.is_empty() {
            return None;
        }
        let mut raw = Vec::new();
        raw.try_reserve_exact(byte_len).ok()?;
        raw.resize(byte_len, 0);
        source.read_at(offset, &mut raw).ok()?;
        stream.content = raw;
        stream.start_position = None;
        Some(byte_len)
    };

    let mut left_fonts = FONT_PROGRAMS_BYTES;
    for id in font_programs {
        let ceiling = FONT_PROGRAM_BYTES.min(left_fonts);
        if ceiling == 0 {
            break;
        }
        if let Some(read) = hydrate_one(document, id, ceiling) {
            left_fonts = left_fonts.saturating_sub(read);
        }
    }

    let mut left_text = RICH_TEXT_STREAMS_BYTES;
    for id in rc_streams {
        let ceiling = crate::rich_text::MAX_RICH_TEXT_BYTES.min(left_text);
        if ceiling == 0 {
            break;
        }
        if let Some(read) = hydrate_one(document, id, ceiling) {
            left_text = left_text.saturating_sub(read);
        }
    }

    let mut left_widget_v = RICH_TEXT_STREAMS_BYTES;
    for id in widget_v_streams {
        let ceiling = MAX_STAMP_APPEARANCE_STREAM_BYTES.min(left_widget_v);
        if ceiling == 0 {
            break;
        }
        if let Some(read) = hydrate_one(document, id, ceiling) {
            left_widget_v = left_widget_v.saturating_sub(read);
        }
    }
}

fn widget_value_stream_id(
    document: &Document,
    widget: &Dictionary,
    widget_id: Option<ObjectId>,
) -> Option<ObjectId> {
    let mut visited = HashSet::new();
    if let Some(id) = widget_id {
        visited.insert(id);
    }
    let mut current: Option<&Dictionary> = Some(widget);
    for _ in 0..=MAX_FIELD_PARENT_DEPTH {
        let dict = current?;
        if let Ok(value) = dict.get(b"V") {
            if let Ok((Some(id), Object::Stream(_))) = document.dereference(value) {
                return Some(id);
            }
            if document.dereference(value).is_ok_and(|(_, v)| !v.is_null()) {
                return None;
            }
        }
        current = dict
            .get(b"Parent")
            .ok()
            .and_then(|parent| parent.as_reference().ok())
            .filter(|id| visited.insert(*id))
            .and_then(|id| document.get_dictionary(id).ok());
    }
    None
}

struct InheritedWidgetField {
    ft: Option<Vec<u8>>,
    ff: i64,
    v: Option<Object>,
    da: Option<Vec<u8>>,
    q: Option<i64>,
    opt: Option<Vec<String>>,
    kid_index: Option<usize>,
    sibling_ids: Vec<ObjectId>,
    dr_dicts: Vec<Dictionary>,
}

fn read_opt_strings(document: &Document, object: &Object) -> Option<Vec<String>> {
    let items = document.dereference(object).ok()?.1.as_array().ok()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let resolved = document.dereference(item).ok()?.1;
        let text = match resolved {
            Object::String(_, _) => pdf_string_to_text(resolved)?,
            Object::Array(pair) => {
                // Choice/button /Opt can store [export, display] pairs; export is index 0.
                let first = pair.first()?;
                let resolved_first = document.dereference(first).ok()?.1;
                pdf_string_to_text(resolved_first)?
            }
            Object::Name(name) => String::from_utf8_lossy(name).into_owned(),
            _ => return None,
        };
        out.push(text);
    }
    Some(out)
}

fn read_font_dict_from_resources(document: &Document, resources: &Object) -> Option<Dictionary> {
    let dict = document.dereference(resources).ok()?.1.as_dict().ok()?;
    document
        .dereference(dict.get(b"Font").ok()?)
        .ok()?
        .1
        .as_dict()
        .ok()
        .cloned()
}

fn collect_inherited_widget_field(
    document: &Document,
    widget: &Dictionary,
    widget_id: Option<ObjectId>,
    page_id: ObjectId,
) -> InheritedWidgetField {
    let mut ft = None;
    let mut ff = None;
    let mut v = None;
    let mut da = None;
    let mut q = None;
    let mut opt = None;
    let mut kid_index = None;
    let mut sibling_ids = Vec::new();
    let mut dr_dicts = Vec::new();

    let mut visited = HashSet::new();
    if let Some(id) = widget_id {
        visited.insert(id);
    }

    // Collect fields starting at the widget dictionary, then walk `/Parent`.
    let mut current: Option<&Dictionary> = Some(widget);
    for _ in 0..=MAX_FIELD_PARENT_DEPTH {
        let Some(dict) = current else {
            break;
        };
        if ft.is_none() {
            if let Ok(value) = dict.get(b"FT") {
                if let Ok((_, Object::Name(name))) = document.dereference(value) {
                    ft = Some(name.clone());
                }
            }
        }
        if ff.is_none() {
            if let Ok(value) = dict.get(b"Ff") {
                if let Ok((_, Object::Integer(flags))) = document.dereference(value) {
                    ff = Some(*flags);
                }
            }
        }
        if v.is_none() {
            if let Ok(value) = dict.get(b"V") {
                if let Ok((_, resolved)) = document.dereference(value) {
                    if !resolved.is_null() {
                        v = Some(resolved.clone());
                    }
                }
            }
        }
        if da.is_none() {
            if let Ok(value) = dict.get(b"DA") {
                if let Ok((_, Object::String(bytes, _))) = document.dereference(value) {
                    da = Some(bytes.clone());
                }
            }
        }
        if q.is_none() {
            if let Ok(value) = dict.get(b"Q") {
                if let Ok((_, Object::Integer(quadding))) = document.dereference(value) {
                    q = Some(*quadding);
                }
            }
        }
        if opt.is_none() {
            if let Ok(value) = dict.get(b"Opt") {
                opt = read_opt_strings(document, value);
            }
        }
        if sibling_ids.is_empty() {
            if let Some(target_id) = widget_id {
                if let Ok(kids_obj) = dict.get(b"Kids") {
                    if let Ok((_, Object::Array(kids))) = document.dereference(kids_obj) {
                        let refs: Vec<ObjectId> = kids
                            .iter()
                            .filter_map(|kid| kid.as_reference().ok())
                            .collect();
                        if let Some(pos) = refs.iter().position(|&id| id == target_id) {
                            kid_index = Some(pos);
                            sibling_ids = refs;
                        }
                    }
                }
            }
        }
        if let Ok(dr) = dict.get(b"DR") {
            if let Some(fonts) = read_font_dict_from_resources(document, dr) {
                dr_dicts.push(fonts);
            }
        }
        current = dict
            .get(b"Parent")
            .ok()
            .and_then(|parent| parent.as_reference().ok())
            .filter(|id| visited.insert(*id))
            .and_then(|id| document.get_dictionary(id).ok());
    }

    if let Ok(Some(page_res)) = resolve_inherited_object(document, page_id, b"Resources") {
        if let Some(fonts) = read_font_dict_from_resources(document, page_res) {
            dr_dicts.push(fonts);
        }
    }
    if let Ok(catalog) = document.catalog() {
        if let Some(acroform) = catalog
            .get(b"AcroForm")
            .ok()
            .and_then(|v| document.dereference(v).ok()?.1.as_dict().ok())
        {
            if da.is_none() {
                if let Ok(value) = acroform.get(b"DA") {
                    if let Ok((_, Object::String(bytes, _))) = document.dereference(value) {
                        da = Some(bytes.clone());
                    }
                }
            }
            if q.is_none() {
                if let Ok(value) = acroform.get(b"Q") {
                    if let Ok((_, Object::Integer(quadding))) = document.dereference(value) {
                        q = Some(*quadding);
                    }
                }
            }
            if let Ok(dr) = acroform.get(b"DR") {
                if let Some(fonts) = read_font_dict_from_resources(document, dr) {
                    dr_dicts.push(fonts);
                }
            }
        }
    }

    InheritedWidgetField {
        ft,
        ff: ff.unwrap_or(0),
        v,
        da,
        q,
        opt,
        kid_index,
        sibling_ids,
        dr_dicts,
    }
}

fn value_as_state_name(value: &Object) -> Option<Vec<u8>> {
    match value {
        Object::Name(name) => Some(name.clone()),
        Object::String(_, _) => pdf_string_to_text(value).map(|text| text.into_bytes()),
        _ => None,
    }
}

fn value_as_opt_text(value: &Object) -> Option<String> {
    match value {
        Object::String(_, _) => pdf_string_to_text(value),
        Object::Name(name) => Some(String::from_utf8_lossy(name).into_owned()),
        _ => None,
    }
}

fn sibling_has_usable_normal_state(
    document: &Document,
    sibling_id: ObjectId,
    state: &[u8],
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> bool {
    let Ok(dict) = document.get_dictionary(sibling_id) else {
        return false;
    };
    let Some(ap) = dict
        .get(b"AP")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_dict().ok())
    else {
        return false;
    };
    let Some(normal) = ap
        .get(b"N")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_dict().ok())
    else {
        return false;
    };
    normal
        .get(state)
        .ok()
        .and_then(|v| {
            let (id, obj) = document.dereference(v).ok()?;
            Some((id, obj.as_stream().ok()?))
        })
        .is_some_and(|(id, stream)| {
            is_valid_appearance_stream_with_streams(
                document,
                stream,
                is_backed_nonempty_stream(id, source_streams),
            )
        })
}

/// For a widget whose `AP/N` is a state dictionary and whose `/AS` is missing
/// or unusable, attempts to select a local normal state stream from inherited
/// `/V` (respecting `/Opt` + `/Kids` object identity and radio disambiguation),
/// falling back to `/Off`.
fn resolve_widget_state_from_ap_dict(
    document: &Document,
    annotation: &Dictionary,
    field: &InheritedWidgetField,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> std::result::Result<Option<Vec<u8>>, PrintAnnotationOmissionReason> {
    let Some(ap) = annotation
        .get(b"AP")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_dict().ok())
    else {
        return Ok(None);
    };
    let Some(normal) = ap
        .get(b"N")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_dict().ok())
    else {
        return Ok(None);
    };
    if field.ft.as_deref() != Some(b"Btn") || (field.ff & FIELD_FLAG_PUSHBUTTON) != 0 {
        return Ok(None);
    }

    let usable_state = |state: &[u8]| -> bool {
        normal
            .get(state)
            .ok()
            .and_then(|v| {
                let (id, obj) = document.dereference(v).ok()?;
                Some((id, obj.as_stream().ok()?))
            })
            .is_some_and(|(id, stream)| {
                is_valid_appearance_stream_with_streams(
                    document,
                    stream,
                    is_backed_nonempty_stream(id, source_streams),
                )
            })
    };

    let is_radio = (field.ff & FIELD_FLAG_RADIO) != 0;
    let in_unison = (field.ff & FIELD_FLAG_RADIOS_IN_UNISON) != 0;
    let has_multiple_kids = field.sibling_ids.len() > 1;
    let has_opt_binding = field
        .opt
        .as_ref()
        .zip(field.kid_index)
        .is_some_and(|(opt, idx)| idx < opt.len());

    // 1. Give an unambiguous direct `/V` state name priority across the radio
    //    group so direct matching on one kid and `/Opt` fallback on another
    //    cannot select two widgets at once.
    if let Some(v_name) = field.v.as_ref().and_then(value_as_state_name) {
        if v_name != b"Off" {
            if is_radio && has_multiple_kids {
                let direct_matches = field
                    .sibling_ids
                    .iter()
                    .filter(|&&sid| {
                        sibling_has_usable_normal_state(document, sid, &v_name, source_streams)
                    })
                    .count();
                if direct_matches == 1 || (direct_matches > 1 && in_unison) {
                    if usable_state(&v_name) {
                        return Ok(Some(v_name));
                    }
                    return Ok(usable_state(b"Off").then(|| b"Off".to_vec()));
                }
                if direct_matches > 1 && !has_opt_binding {
                    return Err(PrintAnnotationOmissionReason::AmbiguousWidgetState);
                }
            } else if usable_state(&v_name) {
                return Ok(Some(v_name));
            }
        }
    }

    // 2. Fall back to `/Opt` + `/Kids` identity for export-value and index recovery.
    if let (Some(opt), Some(kid_index)) = (&field.opt, field.kid_index) {
        if let Some(export_value) = opt.get(kid_index) {
            let matches = field
                .v
                .as_ref()
                .and_then(value_as_opt_text)
                .is_some_and(|v_text| v_text == *export_value && v_text != "Off");
            if matches {
                if is_radio
                    && has_multiple_kids
                    && !in_unison
                    && opt.iter().filter(|entry| *entry == export_value).count() > 1
                {
                    return Err(PrintAnnotationOmissionReason::AmbiguousWidgetState);
                }
                if let Some(v_name) = field.v.as_ref().and_then(value_as_state_name) {
                    if usable_state(&v_name) {
                        return Ok(Some(v_name));
                    }
                }
                let index_name = kid_index.to_string().into_bytes();
                if usable_state(&index_name) {
                    return Ok(Some(index_name));
                }
                let non_off: Vec<Vec<u8>> = normal
                    .iter()
                    .filter(|(k, _)| k.as_slice() != b"Off" && usable_state(k))
                    .map(|(k, _)| k.clone())
                    .collect();
                if non_off.len() == 1 {
                    return Ok(Some(non_off[0].clone()));
                }
                return Ok(None);
            }
            return Ok(usable_state(b"Off").then(|| b"Off".to_vec()));
        }
    }

    // 3. Fall back to `/Off` if present and valid.
    if usable_state(b"Off") {
        return Ok(Some(b"Off".to_vec()));
    }
    Ok(None)
}

fn resolve_button_checked_state(
    document: &Document,
    annotation: &Dictionary,
    field: &InheritedWidgetField,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> std::result::Result<bool, PrintAnnotationOmissionReason> {
    if let Ok(as_obj) = annotation.get(b"AS") {
        if let Ok((_, Object::Name(state))) = document.dereference(as_obj) {
            return Ok(state != b"Off");
        }
    }
    let Some(v) = &field.v else {
        return Ok(false);
    };
    let Some(v_text) = value_as_opt_text(v) else {
        return Ok(false);
    };
    if v_text.is_empty() || v_text == "Off" {
        return Ok(false);
    }
    let is_radio = (field.ff & FIELD_FLAG_RADIO) != 0;
    let in_unison = (field.ff & FIELD_FLAG_RADIOS_IN_UNISON) != 0;
    let has_multiple_kids = field.sibling_ids.len() > 1;
    if is_radio && has_multiple_kids {
        if let Some(v_name) = value_as_state_name(v) {
            if v_name != b"Off" {
                let direct_matches = field
                    .sibling_ids
                    .iter()
                    .filter(|&&sid| {
                        sibling_has_usable_normal_state(document, sid, &v_name, source_streams)
                    })
                    .count();
                if direct_matches == 1 || (direct_matches > 1 && in_unison) {
                    return Ok(false);
                }
            }
        }
    }
    if let (Some(opt), Some(kid_index)) = (&field.opt, field.kid_index) {
        if let Some(export_value) = opt.get(kid_index) {
            return Ok(v_text == *export_value);
        }
    }
    if is_radio && has_multiple_kids {
        return Err(PrintAnnotationOmissionReason::AmbiguousWidgetState);
    }
    Ok(true)
}

fn widget_mk_colors(
    document: &Document,
    annotation: &Dictionary,
    default_border: bool,
) -> (Option<Vec<f64>>, Option<Vec<f64>>) {
    let mk = annotation
        .get(b"MK")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_dict().ok());
    let bg = mk.and_then(|mk| annotation_colour(document, mk, b"BG").flatten());
    let bc = match mk {
        Some(mk) if mk.has(b"BC") => annotation_colour(document, mk, b"BC").flatten(),
        _ if default_border => Some(vec![0.0]),
        _ => None,
    };
    (bg, bc)
}

fn synthesize_widget_frame(
    document: &Document,
    annotation: &Dictionary,
    rect: PdfRect,
    is_circle: bool,
    default_border: bool,
) -> (String, f64) {
    let (bg, bc) = widget_mk_colors(document, annotation, default_border);
    let raw_width = shape_stroke_width(document, annotation)
        .filter(|w| w.is_finite() && *w >= 0.0)
        .unwrap_or(1.0);
    let stroke = if raw_width == 0.0 { None } else { bc };
    let border_width = if stroke.is_some() { raw_width } else { 0.0 };
    if bg.is_none() && stroke.is_none() {
        return (String::new(), 0.0);
    }
    let dash = border_dash(document, annotation);
    let mut temp = annotation.clone();
    temp.set("Rect", rect_object(rect));
    let mut content = String::from("q\n");
    if let Some(stroke_color) = &stroke {
        content.push_str(&format!(
            "{} {} w\n",
            colour_operands(stroke_color, false),
            format_operands(&[raw_width]),
        ));
        if let Some(dash) = &dash {
            content.push_str(&format!("[{}] 0 d\n", format_operands(dash)));
        }
    }
    if let Some(fill_color) = &bg {
        content.push_str(&format!("{}\n", colour_operands(fill_color, true)));
    }
    let subtype = if is_circle {
        b"Circle".as_slice()
    } else {
        b"Square".as_slice()
    };
    if let Some(shape) = rectangle_appearance(
        document,
        &temp,
        subtype,
        border_width,
        stroke.is_some(),
        bg.is_some(),
    ) {
        content.push_str(&shape);
    }
    content.push_str("Q\n");
    (content, border_width)
}

/// Only the viewer slice has already resolved choice labels, indices, and
/// inherited values. The print composer sees the original field graph.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WidgetMode {
    Source,
    Projected,
}

fn projected_choice_text(
    annotation: &Dictionary,
    field: &InheritedWidgetField,
) -> std::result::Result<(String, PrintTextFlow), PrintAnnotationOmissionReason> {
    if let Some(labels) = &field.opt {
        let index = |value: &Object| usize::try_from(value.as_i64().ok()?).ok();
        let selected = annotation
            .get(b"I")
            .and_then(Object::as_array)
            .map_err(|_| PrintAnnotationOmissionReason::InvalidAppearance)?
            .iter()
            .filter_map(index)
            .collect();
        let top = annotation.get(b"TI").ok().and_then(index);
        Ok((labels.join("\n"), PrintTextFlow::List { top, selected }))
    } else {
        let label = field
            .v
            .as_ref()
            .and_then(pdf_string_to_text)
            .ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?;
        Ok((label, PrintTextFlow::Combo))
    }
}

fn text_field_body(
    field: &InheritedWidgetField,
) -> std::result::Result<(String, PrintTextFlow), PrintAnnotationOmissionReason> {
    let raw_text = match &field.v {
        None => String::new(),
        Some(value @ Object::String(..)) => {
            pdf_string_to_text(value).ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?
        }
        Some(Object::Stream(stream)) => {
            let bytes =
                crate::decompressed_stream_with_limit(stream, MAX_STAMP_APPEARANCE_STREAM_BYTES)
                    .map_err(|_| PrintAnnotationOmissionReason::InvalidAppearance)?;
            let temp = Object::string_literal(bytes);
            pdf_string_to_text(&temp).ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?
        }
        _ => return Err(PrintAnnotationOmissionReason::InvalidAppearance),
    };
    let multiline = (field.ff & FIELD_FLAG_MULTILINE) != 0;
    let password = (field.ff & FIELD_FLAG_PASSWORD) != 0;
    let mut text = if multiline {
        raw_text
    } else {
        raw_text.replace("\r\n", " ").replace(['\r', '\n'], " ")
    };
    if password {
        text = text
            .chars()
            .map(|ch| if ch == '\n' || ch == '\r' { ch } else { '*' })
            .collect();
    }
    Ok((
        text,
        if multiline {
            PrintTextFlow::Wrap
        } else {
            PrintTextFlow::Single
        },
    ))
}

fn synthesize_widget_appearance(
    document: &mut Document,
    annotation: &Dictionary,
    field: &InheritedWidgetField,
    widgets: WidgetMode,
    fonts: &mut PrintFonts,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> std::result::Result<ObjectId, PrintAnnotationOmissionReason> {
    let Some(rect) = read_annotation_rect(document, annotation) else {
        return Err(PrintAnnotationOmissionReason::InvalidGeometry);
    };
    let da = field
        .da
        .as_deref()
        .and_then(crate::text_box_appearance::parse_default_appearance_bytes)
        .map(|parsed| parsed.da)
        .unwrap_or_default();
    let fg_color = da.fill.clone().unwrap_or_else(|| vec![0.0]);

    match field.ft.as_deref() {
        Some(b"Btn") => {
            if (field.ff & FIELD_FLAG_PUSHBUTTON) != 0 {
                return Err(PrintAnnotationOmissionReason::UnsupportedWidget);
            }
            let is_radio = (field.ff & FIELD_FLAG_RADIO) != 0;
            let checked =
                resolve_button_checked_state(document, annotation, field, source_streams)?;
            // An unchecked button without a picture shows nothing of its own:
            // official forms print the box as part of the page.
            let (mut content, border_width) =
                synthesize_widget_frame(document, annotation, rect, is_radio, checked);
            if checked {
                let mut temp = annotation.clone();
                temp.set("Rect", rect_object(rect));
                let inner = annotation_inner_rect(document, &temp).unwrap_or(rect);
                let inset = border_width
                    .min(inner.width() * 0.25)
                    .min(inner.height() * 0.25);
                let x1 = inner.x1 + inset;
                let y1 = inner.y1 + inset;
                let w = (inner.width() - 2.0 * inset).max(0.0);
                let h = (inner.height() - 2.0 * inset).max(0.0);
                if w > 0.0 && h > 0.0 {
                    if is_radio {
                        let center = (x1 + w / 2.0, y1 + h / 2.0);
                        let radii = (w * 0.28, h * 0.28);
                        content.push_str(&format!(
                            "q\n{}\n{}f\nQ\n",
                            colour_operands(&fg_color, true),
                            ellipse_path(center, radii),
                        ));
                    } else {
                        let stroke_w = (w.min(h) * 0.14).clamp(0.8, 3.0);
                        content.push_str(&format!(
                            "q\n{} {} w 1 J 1 j\n{} {} m\n{} {} l\n{} {} l\nS\nQ\n",
                            colour_operands(&fg_color, false),
                            format_operands(&[stroke_w]),
                            format_operands(&[x1 + w * 0.20]),
                            format_operands(&[y1 + h * 0.50]),
                            format_operands(&[x1 + w * 0.42]),
                            format_operands(&[y1 + h * 0.24]),
                            format_operands(&[x1 + w * 0.80]),
                            format_operands(&[y1 + h * 0.76]),
                        ));
                    }
                }
            }
            let form = lopdf::dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect_object(rect),
                "Resources" => Dictionary::new(),
            };
            Ok(document.add_object(Stream::new(form, content.into_bytes())))
        }
        Some(b"Tx" | b"Ch") => {
            let choice = field.ft.as_deref() == Some(b"Ch");
            let (text, flow) = if choice {
                if widgets != WidgetMode::Projected {
                    return Err(PrintAnnotationOmissionReason::UnsupportedWidget);
                }
                projected_choice_text(annotation, field)?
            } else {
                text_field_body(field)?
            };
            let (mut content, border_width) =
                synthesize_widget_frame(document, annotation, rect, false, false);
            let mut resources = Dictionary::new();
            if !text.is_empty() || matches!(flow, PrintTextFlow::List { .. }) {
                let mut temp = annotation.clone();
                temp.set("Rect", rect_object(rect));
                let inner = annotation_inner_rect(document, &temp).unwrap_or(rect);
                let pad = border_width
                    .min(inner.width() * 0.2)
                    .min(inner.height() * 0.2);
                let text_rect = PdfRect {
                    x1: inner.x1 + pad,
                    y1: inner.y1 + pad,
                    x2: inner.x2 - pad,
                    y2: inner.y2 - pad,
                };
                if text_rect.width() > 0.0 && text_rect.height() > 0.0 {
                    let rotation = if choice {
                        use crate::free_text_frame::entry;
                        entry(document, annotation, b"MK")
                            .and_then(|v| v.as_dict().ok())
                            .and_then(|mk| entry(document, mk, b"R"))
                            .and_then(|v| v.as_i64().ok())
                            .filter(|r| r % 90 == 0)
                            .map_or(0, |r| r.rem_euclid(360))
                    } else {
                        0
                    };
                    let geometry = crate::text_box_font::geometry(text_rect, 0, rotation)
                        .map_err(|_| PrintAnnotationOmissionReason::InvalidGeometry)?;
                    let size_policy = if da.is_autosize() || (choice && da.font_size().is_none()) {
                        TextSizePolicy::Auto
                    } else {
                        TextSizePolicy::Fixed(da.font_size().unwrap_or(12.0))
                    };
                    let alignment = TextAlignment::from_pdf_quadding(field.q);
                    let font_name = da.font.unwrap_or_else(|| b"Helv".to_vec());
                    append_laid_out_text_body(
                        document,
                        PrintTextBody {
                            text: &text,
                            font_name: &font_name,
                            color: &fg_color,
                            size_policy,
                            alignment,
                            geometry,
                            font_resources: &field.dr_dicts,
                            flow,
                        },
                        fonts,
                        &mut resources,
                        &mut content,
                    );
                }
            }
            let form = lopdf::dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect_object(rect),
                "Resources" => resources,
            };
            Ok(document.add_object(Stream::new(form, content.into_bytes())))
        }
        _ => Err(PrintAnnotationOmissionReason::UnsupportedWidget),
    }
}

fn synthesize_markup_appearance(
    document: &mut Document,
    annotation: &Dictionary,
    subtype: &[u8],
) -> std::result::Result<ObjectId, PrintAnnotationOmissionReason> {
    let subtype_str = match subtype {
        b"Highlight" => "Highlight",
        b"Underline" => "Underline",
        b"StrikeOut" => "StrikeOut",
        b"Squiggly" => "Squiggly",
        _ => return Err(PrintAnnotationOmissionReason::UnsupportedAnnotation),
    };
    let Some(rect) = read_annotation_rect(document, annotation) else {
        return Err(PrintAnnotationOmissionReason::InvalidGeometry);
    };
    let Some(quads) = read_markup_quad_points(document, annotation) else {
        return Err(PrintAnnotationOmissionReason::InvalidGeometry);
    };
    let color: Option<Vec<f64>> = if annotation.has(b"C") {
        annotation_colour(document, annotation, b"C")
            .ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?
    } else if subtype == b"Highlight" {
        Some(vec![1.0, 1.0, 0.0])
    } else {
        Some(vec![0.0])
    };
    let opacity = annotation
        .get(b"CA")
        .ok()
        .and_then(|v| object_to_f64(document.dereference(v).ok()?.1).ok())
        .filter(|v| (0.0..=1.0).contains(v))
        .unwrap_or(1.0);
    let blend_mode = annotation
        .get(b"BM")
        .ok()
        .and_then(|bm| valid_blend_mode(document, bm));
    let stream = build_text_markup_appearance_stream_with_color(
        subtype_str,
        &quads,
        rect,
        color.as_deref(),
        opacity,
        blend_mode.as_ref(),
    )
    .ok_or(PrintAnnotationOmissionReason::InvalidGeometry)?;
    Ok(document.add_object(stream))
}

fn is_borderless_link(
    document: &Document,
    annotation: &Dictionary,
    subtype: Option<&[u8]>,
) -> bool {
    if subtype != Some(b"Link") {
        return false;
    }
    shape_stroke_width(document, annotation).is_some_and(|w| w == 0.0)
}

fn wrap_synthesized_graphics_state(
    document: &mut Document,
    annotation: &Dictionary,
    appearance: ObjectId,
) -> Result<()> {
    if let Some(state) = annotation_graphics_state(document, annotation) {
        let stream = document.get_object_mut(appearance)?.as_stream_mut()?;
        if let Ok(Object::Dictionary(resources)) = stream.dict.get_mut(b"Resources") {
            resources.set(
                "ExtGState",
                Dictionary::from_iter([("PrintAnnot", Object::Dictionary(state))]),
            );
        } else {
            stream.dict.set(
                "Resources",
                Dictionary::from_iter([(
                    "ExtGState",
                    Object::Dictionary(Dictionary::from_iter([(
                        "PrintAnnot",
                        Object::Dictionary(state),
                    )])),
                )]),
            );
        }
        let content = [b"/PrintAnnot gs\n".as_slice(), &stream.content].concat();
        stream.set_content(content);
    }
    Ok(())
}

/// Composed-print pass: resolves missing widget states, synthesizes missing
/// normal appearances (FreeText, text markups, basic Tx/Btn widgets, and EVB
/// shapes), skips OC-gated/non-printed annotations, and records typed omission
/// warnings for printable annotations that still cannot be synthesized.
#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_print_appearances_for_layout(
    document: &mut Document,
    page_id: ObjectId,
    page_number: u32,
    oc_context: &PrintOcContext,
    fonts: &mut PrintFonts,
    report: &mut PrintLayoutReport,
    omitted_in_pass1: &mut HashSet<(u32, u32)>,
    no_rotate_anchor_rects: &mut HashMap<(u32, u32), PdfRect>,
    widgets: WidgetMode,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> Result<Vec<ObjectId>> {
    let (array_id, mut items) = {
        let page = document.get_dictionary(page_id)?;
        match read_optional_page_annots(document, page)? {
            Some((array_id, items)) => (array_id, items.to_vec()),
            None => return Ok(Vec::new()),
        }
    };
    let mut changed = Vec::new();
    let mut direct_changed = false;
    for (idx, item) in items.iter_mut().enumerate() {
        let annotation_index = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let (widget_id, mut annotation) = match &*item {
            Object::Reference(id) => match document.get_dictionary(*id) {
                Ok(dict) => (Some(*id), dict.clone()),
                Err(_) => continue,
            },
            Object::Dictionary(annotation) => (None, annotation.clone()),
            _ => continue,
        };
        if !is_printed(document, &annotation)
            || !oc_context.is_annotation_visible(document, &annotation)?
        {
            continue;
        }
        let subtype = resolved_subtype(document, &annotation).map(<[u8]>::to_vec);
        let needs_flag =
            !annotation.has(b"F") && read_managed_shape_stable_key(&annotation).is_some();
        let has_usable_ap =
            annotation_normal_appearance_with_streams(document, &annotation, source_streams)
                .is_some();
        if !needs_flag && has_usable_ap {
            continue;
        }
        if needs_flag {
            set_print_flag(&mut annotation, ANNOTATION_FLAG_PRINT);
        }
        let mut modified = needs_flag;
        if !has_usable_ap {
            let subtype_slice = subtype.as_deref();
            if subtype_slice == Some(b"Widget") {
                let field =
                    collect_inherited_widget_field(document, &annotation, widget_id, page_id);
                match resolve_widget_state_from_ap_dict(
                    document,
                    &annotation,
                    &field,
                    source_streams,
                ) {
                    Ok(Some(state_name)) => {
                        annotation.set("AS", Object::Name(state_name));
                        modified = true;
                    }
                    Err(reason) => {
                        omitted_in_pass1.insert((page_number, annotation_index));
                        report.record_omission(page_number, annotation_index, reason);
                    }
                    Ok(None) => {
                        match synthesize_widget_appearance(
                            document,
                            &annotation,
                            &field,
                            widgets,
                            fonts,
                            source_streams,
                        ) {
                            Ok(appearance) => {
                                wrap_synthesized_graphics_state(document, &annotation, appearance)?;
                                annotation.remove(b"CA");
                                annotation.remove(b"BM");
                                annotation.set(
                                    "AP",
                                    Dictionary::from_iter([("N", Object::Reference(appearance))]),
                                );
                                modified = true;
                            }
                            Err(reason) => {
                                omitted_in_pass1.insert((page_number, annotation_index));
                                report.record_omission(page_number, annotation_index, reason);
                            }
                        }
                    }
                }
            } else if subtype_slice.is_some_and(|s| {
                matches!(s, b"Highlight" | b"Underline" | b"StrikeOut" | b"Squiggly")
            }) {
                match synthesize_markup_appearance(document, &annotation, subtype_slice.unwrap()) {
                    Ok(appearance) => {
                        // Markup Form already encodes /CA and /BM once inside /GS0.
                        annotation.remove(b"CA");
                        annotation.remove(b"BM");
                        annotation.set(
                            "AP",
                            Dictionary::from_iter([("N", Object::Reference(appearance))]),
                        );
                        modified = true;
                    }
                    Err(reason) => {
                        omitted_in_pass1.insert((page_number, annotation_index));
                        report.record_omission(page_number, annotation_index, reason);
                    }
                }
            } else if subtype_slice == Some(b"FreeText") {
                let original_rect = read_annotation_rect(document, &annotation);
                match missing_free_text_appearance(document, &annotation, page_id, fonts, true) {
                    Ok(FreeTextAppearance::Synthesized {
                        appearance,
                        print_rect,
                    }) => {
                        if let Some(print_rect) = print_rect {
                            if let Some(anchor_rect) = original_rect {
                                no_rotate_anchor_rects
                                    .insert((page_number, annotation_index), anchor_rect);
                            }
                            annotation.set("Rect", rect_object(print_rect));
                        }
                        wrap_synthesized_graphics_state(document, &annotation, appearance)?;
                        annotation.remove(b"CA");
                        annotation.remove(b"BM");
                        annotation.set(
                            "AP",
                            Dictionary::from_iter([("N", Object::Reference(appearance))]),
                        );
                        modified = true;
                    }
                    Ok(FreeTextAppearance::NoDraw) => {
                        omitted_in_pass1.insert((page_number, annotation_index));
                    }
                    Err(_) => {
                        let reason = if read_annotation_rect(document, &annotation).is_none() {
                            PrintAnnotationOmissionReason::InvalidGeometry
                        } else {
                            PrintAnnotationOmissionReason::InvalidAppearance
                        };
                        omitted_in_pass1.insert((page_number, annotation_index));
                        report.record_omission(page_number, annotation_index, reason);
                    }
                }
            } else if subtype_slice.is_some_and(|s| EVB_SHAPE_SUBTYPES.contains(&s)) {
                if let Some(appearance) = synthesized_appearance(document, &mut annotation) {
                    wrap_synthesized_graphics_state(document, &annotation, appearance)?;
                    annotation.remove(b"CA");
                    annotation.remove(b"BM");
                    annotation.set(
                        "AP",
                        Dictionary::from_iter([("N", Object::Reference(appearance))]),
                    );
                    modified = true;
                } else {
                    omitted_in_pass1.insert((page_number, annotation_index));
                    report.record_omission(
                        page_number,
                        annotation_index,
                        PrintAnnotationOmissionReason::InvalidGeometry,
                    );
                }
            } else if !is_borderless_link(document, &annotation, subtype_slice) {
                omitted_in_pass1.insert((page_number, annotation_index));
                report.record_omission(
                    page_number,
                    annotation_index,
                    PrintAnnotationOmissionReason::UnsupportedAnnotation,
                );
            }
        }
        if !modified {
            continue;
        }
        if let Object::Reference(id) = item {
            changed.push(*id);
            document.objects.insert(*id, Object::Dictionary(annotation));
        } else {
            *item = Object::Dictionary(annotation);
            direct_changed = true;
        }
    }
    if direct_changed {
        changed.push(array_id.unwrap_or(page_id));
        if let Some(array_id) = array_id {
            document.objects.insert(array_id, Object::Array(items));
        } else {
            document.get_dictionary_mut(page_id)?.set("Annots", items);
        }
    }
    Ok(changed)
}

/// Auto-print pass: gives each printed EVB-drawn annotation on the page that
/// lacks a usable normal appearance the one a stock reader would draw, with
/// opacity and blend mode inside it. Other subtypes stay untouched for the
/// system printer.
pub(crate) fn materialize_print_appearances(
    document: &mut Document,
    page_id: ObjectId,
    fonts: &mut PrintFonts,
) -> Result<Vec<ObjectId>> {
    let (array_id, mut items) = {
        let page = document.get_dictionary(page_id)?;
        match read_optional_page_annots(document, page)? {
            Some((array_id, items)) => (array_id, items.to_vec()),
            None => return Ok(Vec::new()),
        }
    };
    let mut changed = Vec::new();
    let mut direct_changed = false;
    for item in &mut items {
        let Some(mut annotation) = (match &*item {
            Object::Reference(id) => document.get_dictionary(*id).ok().cloned(),
            Object::Dictionary(annotation) => Some(annotation.clone()),
            _ => None,
        }) else {
            continue;
        };
        if !is_printed(document, &annotation) {
            continue;
        }
        let subtype = resolved_subtype(document, &annotation).map(<[u8]>::to_vec);
        let needs_flag =
            !annotation.has(b"F") && read_managed_shape_stable_key(&annotation).is_some();
        let needs_appearance = subtype
            .as_deref()
            .is_some_and(|s| EVB_DRAWN_SUBTYPES.contains(&s))
            && annotation_normal_appearance(document, &annotation).is_none();
        if !needs_flag && !needs_appearance {
            continue;
        }
        if needs_flag {
            set_print_flag(&mut annotation, ANNOTATION_FLAG_PRINT);
        }
        if needs_appearance {
            let synthesized = if subtype.as_deref() == Some(b"FreeText") {
                match missing_free_text_appearance(document, &annotation, page_id, fonts, false) {
                    Ok(FreeTextAppearance::Synthesized {
                        appearance,
                        print_rect,
                    }) => {
                        if let Some(print_rect) = print_rect {
                            annotation.set("Rect", rect_object(print_rect));
                        }
                        Some(appearance)
                    }
                    Ok(FreeTextAppearance::NoDraw) | Err(_) => None,
                }
            } else {
                synthesized_appearance(document, &mut annotation)
            };
            if let Some(appearance) = synthesized {
                wrap_synthesized_graphics_state(document, &annotation, appearance)?;
                annotation.remove(b"CA");
                annotation.remove(b"BM");
                annotation.set(
                    "AP",
                    Dictionary::from_iter([("N", Object::Reference(appearance))]),
                );
            } else if !needs_flag {
                continue;
            }
        }
        if let Object::Reference(id) = item {
            changed.push(*id);
            document.objects.insert(*id, Object::Dictionary(annotation));
        } else {
            *item = Object::Dictionary(annotation);
            direct_changed = true;
        }
    }
    if direct_changed {
        changed.push(array_id.unwrap_or(page_id));
        if let Some(array_id) = array_id {
            document.objects.insert(array_id, Object::Array(items));
        } else {
            document.get_dictionary_mut(page_id)?.set("Annots", items);
        }
    }
    Ok(changed)
}

/// Auto printing keeps every page, box, rotation and content stream: one
/// incremental revision adds only the missing appearances and the objects that
/// name them, so memory follows those annotations rather than the document.
/// Nothing is written when no printed annotation needs an appearance or flag; the
/// caller then prints the source itself.
#[cfg(test)]
pub(crate) fn write_print_appearances_path(input_path: &Path, output_path: &Path) -> Result<()> {
    let (source, mut incremental) = SourcePdf::open_append_base_path(input_path)?;
    let base_max_id = incremental.previous_document.max_id;
    let mut changed = Vec::new();
    let page_ids = incremental.previous_document.get_pages();
    read_font_programs(&mut incremental, &source, &page_ids);
    read_free_text_rc_streams(&mut incremental, &source, &page_ids);
    let mut fonts = PrintFonts::default();
    for page_id in page_ids.into_values() {
        changed.extend(materialize_print_appearances(
            &mut incremental.previous_document,
            page_id,
            &mut fonts,
        )?);
    }
    fonts.embed(&mut incremental.previous_document)?;
    if changed.is_empty() {
        return Ok(());
    }
    // The synthesized objects move into the revision with the rewritten ones.
    let document = &mut incremental.previous_document;
    let added = document.objects.split_off(&(base_max_id + 1, 0));
    let revision = &mut incremental.new_document;
    revision.objects.extend(added);
    for id in changed {
        revision
            .objects
            .insert(id, document.get_object(id)?.clone());
    }
    revision.max_id = document.max_id;
    revision.version = document.version.clone();
    let revision_bytes = build_incremental_revision(&mut incremental)?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);
    with_staged_incremental_output(input_path, output_path, |staged_output_path| {
        write_incremental_revision(
            staged_output_path,
            &incremental,
            &revision_bytes,
            &expected_object_ids,
        )
    })
}

/// Host-file variant of `write_print_appearances_path`: opens `source` by
/// range, synthesizes missing printed annotation appearances, and calls `write`
/// with the incremental revision bytes only when at least one annotation
/// changed. Returns `(page_count, changed)`.
pub(crate) fn write_print_appearances_to_source<S: ByteSource>(
    source: S,
    len: u64,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, bool)> {
    let mut pdf = SourcePdf::open_append_base(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let mut incremental = pdf
        .take_append_base()
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let base_max_id = incremental.previous_document.max_id;
    let mut changed = Vec::new();
    let page_ids = incremental.previous_document.get_pages();
    let pages = u32::try_from(page_ids.len())?;
    read_font_programs(&mut incremental, &pdf, &page_ids);
    read_free_text_rc_streams(&mut incremental, &pdf, &page_ids);
    let mut fonts = PrintFonts::default();
    for page_id in page_ids.into_values() {
        changed.extend(materialize_print_appearances(
            &mut incremental.previous_document,
            page_id,
            &mut fonts,
        )?);
    }
    fonts.embed(&mut incremental.previous_document)?;
    if changed.is_empty() {
        return Ok((pages, false));
    }
    let document = &mut incremental.previous_document;
    let added = document.objects.split_off(&(base_max_id + 1, 0));
    let revision = &mut incremental.new_document;
    revision.objects.extend(added);
    for id in changed {
        revision
            .objects
            .insert(id, document.get_object(id)?.clone());
    }
    revision.max_id = document.max_id;
    revision.version = document.version.clone();
    let revision_bytes = build_incremental_revision(&mut incremental)?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);
    validate_incremental_append_bytes(
        &revision_bytes,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;
    validate_incremental_append_bytes(
        &write(&revision_bytes)?,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;
    Ok((pages, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_programs_a_print_job_reads_stay_within_its_budget() {
        const PROGRAM: usize = 4_096;
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let font = |document: &mut Document, name: &str| {
            let program = document.add_object(Stream::new(Dictionary::new(), vec![7; PROGRAM]));
            let descriptor = document.add_object(dictionary! {
                "Type" => "FontDescriptor", "FontName" => name, "FontFile2" => program,
            });
            let font = document.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "TrueType", "BaseFont" => name,
                "FontDescriptor" => descriptor,
            });
            (font, program)
        };
        let (first, first_program) = font(&mut document, "First");
        let (second, second_program) = font(&mut document, "Second");
        let label = |document: &mut Document, name: &str| {
            document.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
                "Rect" => vec![10.into(), 10.into(), 90.into(), 30.into()],
                "Contents" => Object::string_literal("label"),
                "DA" => Object::string_literal(format!("/{name} 12 Tf 0 g")),
            })
        };
        let annots = vec![
            label(&mut document, "F1").into(),
            label(&mut document, "F2").into(),
            label(&mut document, "F1").into(),
        ];
        let page = document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => first, "F2" => second } },
            "Annots" => annots,
        });
        document.set_object(
            pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();

        let read = |budget| {
            let mut source = SourcePdf::open_append_base(&bytes[..], bytes.len() as u64).unwrap();
            let mut incremental = source.take_append_base().unwrap();
            let page_ids = incremental.previous_document.get_pages();
            read_font_programs_within(&mut incremental, &source, &page_ids, budget);
            [first_program, second_program].map(|id| {
                let unread = incremental.unavailable_base_streams.contains(&id);
                (!unread).then(|| {
                    incremental
                        .previous_document
                        .get_object(id)
                        .unwrap()
                        .as_stream()
                        .unwrap()
                        .content
                        .len()
                })
            })
        };
        // Both fit, and the program two labels share is read once.
        assert_eq!(read(2 * PROGRAM), [Some(PROGRAM), Some(PROGRAM)]);
        // One and a half programs' budget reads one; the other stays unread.
        let partial = read(PROGRAM + PROGRAM / 2);
        assert_eq!(
            partial.iter().flatten().sum::<usize>(),
            PROGRAM,
            "{partial:?}"
        );
    }

    #[test]
    fn radio_button_with_opt_prefers_unambiguous_local_v_state_and_keeps_opt_fallback() {
        let make_stream = |document: &mut Document, marker: &[u8]| {
            document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 12.into(), 12.into()],
                },
                marker.to_vec(),
            ))
        };

        let resolve_group_with_opt =
            |v_obj: Object, kid0_on: &str, kid1_on: &str, opt: Option<(&str, &str)>| {
                let mut document = Document::with_version("1.7");
                let pages = document.new_object_id();
                let parent_id = document.new_object_id();
                let k0_on = make_stream(&mut document, b"0 0 1 rg 0 0 12 12 re f");
                let k0_off = make_stream(&mut document, b"0.5 g 0 0 12 12 re S");
                let k1_on = make_stream(&mut document, b"1 0 0 rg 0 0 12 12 re f");
                let k1_off = make_stream(&mut document, b"0.5 g 0 0 12 12 re S");
                let kid0_id = document.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Widget",
                    "F" => 4,
                    "Parent" => parent_id,
                    "Rect" => vec![10.into(), 10.into(), 22.into(), 22.into()],
                    "AP" => dictionary! { "N" => dictionary! { kid0_on => k0_on, "Off" => k0_off } },
                });
                let kid1_id = document.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Widget",
                    "F" => 4,
                    "Parent" => parent_id,
                    "Rect" => vec![30.into(), 10.into(), 42.into(), 22.into()],
                    "AP" => dictionary! { "N" => dictionary! { kid1_on => k1_on, "Off" => k1_off } },
                });
                let mut parent = dictionary! {
                    "FT" => "Btn",
                    "Ff" => FIELD_FLAG_RADIO,
                    "V" => v_obj,
                    "Kids" => vec![kid0_id.into(), kid1_id.into()],
                };
                if let Some((o0, o1)) = opt {
                    parent.set(
                        "Opt",
                        vec![Object::string_literal(o0), Object::string_literal(o1)],
                    );
                }
                document.set_object(parent_id, parent);
                let page_id = document.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages,
                    "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Annots" => vec![kid0_id.into(), kid1_id.into()],
                });
                document.set_object(
                    pages,
                    dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
                );
                let catalog =
                    document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
                document.trailer.set("Root", catalog);

                let res0 = {
                    let ann = document.get_dictionary(kid0_id).unwrap();
                    let field =
                        collect_inherited_widget_field(&document, ann, Some(kid0_id), page_id);
                    resolve_widget_state_from_ap_dict(&document, ann, &field, None)
                };
                let res1 = {
                    let ann = document.get_dictionary(kid1_id).unwrap();
                    let field =
                        collect_inherited_widget_field(&document, ann, Some(kid1_id), page_id);
                    resolve_widget_state_from_ap_dict(&document, ann, &field, None)
                };
                (res0, res1)
            };
        let resolve_group = |v_obj: Object, kid0_on: &str, kid1_on: &str, with_opt: bool| {
            resolve_group_with_opt(
                v_obj,
                kid0_on,
                kid1_on,
                with_opt.then_some(("Retail", "Wholesale")),
            )
        };

        // B4: `/V /1` with `/Opt [(Retail) (Wholesale)]` selects `/1` on kid 1 and `/Off` on kid 0.
        let (k0, k1) = resolve_group(Object::Name(b"1".to_vec()), "0", "1", true);
        assert_eq!(k0.unwrap(), Some(b"Off".to_vec()));
        assert_eq!(k1.unwrap(), Some(b"1".to_vec()));

        // B4 round-2: `/V /Retail` with `/Opt [(Wholesale) (Retail)]`, kid 0 having `/Retail`
        // and kid 1 having `/1` (no `/AS` on either) must select ONLY ONE widget, never both.
        let (k0, k1) = resolve_group_with_opt(
            Object::Name(b"Retail".to_vec()),
            "Retail",
            "1",
            Some(("Wholesale", "Retail")),
        );
        assert_eq!(k0.unwrap(), Some(b"Retail".to_vec()));
        assert_eq!(k1.unwrap(), Some(b"Off".to_vec()));

        // Export-value `/Opt` matching continues to work when `/V` is the export string.
        let (k0, k1) = resolve_group(Object::string_literal("Wholesale"), "0", "1", true);
        assert_eq!(k0.unwrap(), Some(b"Off".to_vec()));
        assert_eq!(k1.unwrap(), Some(b"1".to_vec()));

        // Duplicate on-state keys disambiguated by `/Opt` still resolve via `/Opt`.
        let (k0, k1) = resolve_group(Object::string_literal("Wholesale"), "Yes", "Yes", true);
        assert_eq!(k0.unwrap(), Some(b"Off".to_vec()));
        assert_eq!(k1.unwrap(), Some(b"Yes".to_vec()));

        // Duplicate on-state keys without `/Opt` stay ambiguous.
        let (k0, k1) = resolve_group(Object::Name(b"Yes".to_vec()), "Yes", "Yes", false);
        assert_eq!(k0, Err(PrintAnnotationOmissionReason::AmbiguousWidgetState));
        assert_eq!(k1, Err(PrintAnnotationOmissionReason::AmbiguousWidgetState));
    }

    #[test]
    fn auto_print_hydrates_uncompressed_and_flate_stream_backed_rc() {
        #[derive(Clone, Copy, Debug)]
        enum RcFilterMode {
            Plain,
            DirectFlate,
            IndirectFlateName,
            ArrayWithIndirectFlate,
        }
        for mode in [
            RcFilterMode::Plain,
            RcFilterMode::DirectFlate,
            RcFilterMode::IndirectFlateName,
            RcFilterMode::ArrayWithIndirectFlate,
        ] {
            let mut document = Document::with_version("1.7");
            let pages = document.new_object_id();
            let text = match mode {
                RcFilterMode::Plain => "Plain RC note",
                RcFilterMode::DirectFlate => "Compressed RC note",
                RcFilterMode::IndirectFlateName => "Indirect Filter RC note",
                RcFilterMode::ArrayWithIndirectFlate => "Indirect Filter Array RC note",
            };
            let xml = format!(
                "<body><p>{text}</p><!-- padding padding padding padding padding padding padding --></body>"
            )
            .into_bytes();
            let mut rc_stream = Stream::new(Dictionary::new(), xml);
            match mode {
                RcFilterMode::Plain => {}
                RcFilterMode::DirectFlate => {
                    rc_stream.compress().unwrap();
                    assert!(rc_stream.dict.has(b"Filter"), "stream must be compressed");
                }
                RcFilterMode::IndirectFlateName => {
                    rc_stream.compress().unwrap();
                    assert!(rc_stream.dict.has(b"Filter"), "stream must be compressed");
                    let flate_id = document.add_object(Object::Name(b"FlateDecode".to_vec()));
                    rc_stream.dict.set("Filter", Object::Reference(flate_id));
                }
                RcFilterMode::ArrayWithIndirectFlate => {
                    rc_stream.compress().unwrap();
                    assert!(rc_stream.dict.has(b"Filter"), "stream must be compressed");
                    let flate_id = document.add_object(Object::Name(b"FlateDecode".to_vec()));
                    rc_stream
                        .dict
                        .set("Filter", vec![Object::Reference(flate_id)]);
                }
            }
            let rc_id = document.add_object(rc_stream);
            let annot_id = document.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "F" => 4,
                "Rect" => vec![10.into(), 10.into(), 180.into(), 40.into()],
                "RC" => rc_id,
                "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            });
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                "Annots" => vec![annot_id.into()],
            });
            document.set_object(
                pages,
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            );
            let catalog =
                document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
            document.trailer.set("Root", catalog);

            let dir = std::env::temp_dir().join(format!(
                "evb-print-s2-{mode:?}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let in_path = dir.join("in.pdf");
            let out_path = dir.join("out.pdf");
            document.save(&in_path).unwrap();

            write_print_appearances_path(&in_path, &out_path).unwrap();
            assert!(
                out_path.exists(),
                "Auto print must write an incremental revision for stream-backed /RC ({mode:?})"
            );

            let saved = Document::load(&out_path).unwrap();
            let saved_annot = saved.get_dictionary(annot_id).unwrap();
            let ap_stream = annotation_normal_appearance(&saved, saved_annot)
                .expect("synthesized /AP /N must be present for stream-backed /RC");
            let ap_content = String::from_utf8(
                crate::decompressed_stream_with_limit(ap_stream, 64 * 1024).unwrap(),
            )
            .unwrap();
            let expected_hex: String = text
                .encode_utf16()
                .map(|unit| format!("{unit:04X}"))
                .collect();
            assert!(
                ap_content.contains(&format!("/ActualText <FEFF{expected_hex}>"))
                    || ap_content.contains(&format!("({text})")),
                "synthesized appearance missing extracted rich text ({mode:?}): {ap_content}"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
