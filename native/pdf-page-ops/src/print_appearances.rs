//! Missing print appearances: what a stock reader draws for a printed
//! annotation without a usable /AP, stored as its normal appearance.

use super::*;
use crate::annotations::{TextAlignment, TextSizePolicy};
use crate::synthesized_appearance::{
    annotation_colour, annotation_inner_rect, border_dash, border_is_underlined, colour_operands,
    ellipse_path, rectangle_appearance,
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
const FIELD_FLAG_COMBO: i64 = 1 << 17;
const FIELD_FLAG_MULTISELECT: i64 = 1 << 21;
const FIELD_FLAG_RADIOS_IN_UNISON: i64 = 1 << 25;
// Bound the chain of ancestors kept while resolving inherited widget properties.
const MAX_FIELD_PARENT_DEPTH: usize = 32;
// Bound option and sibling indexes built for one choice or button group.
const MAX_CHOICE_OPTIONS: usize = 1024;
// Bound the input copied for one label or export value.
const MAX_CHOICE_STRING_BYTES: usize = 64 * 1024;
// Limit the combined strings allocated for one field's option table.
const MAX_CHOICE_TOTAL_BYTES: usize = 1024 * 1024;
// Share a memory budget for regenerated widget values across all printed sheets.
const MAX_WIDGET_BYTES: usize = 16 * 1024 * 1024;
// Bound the number of appearances generated and kept in the print copy.
const MAX_PRINT_WIDGETS: usize = 16_384;

fn is_valid_appearance_stream_with_streams(
    document: &impl PdfObjectSource,
    stream: &Stream,
    backed_nonempty: bool,
) -> bool {
    if stream.content.is_empty() && !backed_nonempty && !is_unread_base_stream(document, stream) {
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
    if stream.content.is_empty() && resolved_subtype(document, annotation) != Some(b"Widget") {
        return Some(stream);
    }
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

/// The non-widget subtypes EVB draws itself: FreeText and those
/// `synthesized_appearance` draws. Auto printing also synthesizes printable
/// form widgets that lack a usable appearance or require regeneration under
/// `/AcroForm /NeedAppearances true`; composed print additionally synthesizes
/// text markups.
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

/// The ceiling for one embedded font program print synthesis reads.
const FONT_PROGRAM_BYTES: usize = 16 * 1024 * 1024;
/// The font program bytes one print job reads in all.
const FONT_PROGRAMS_BYTES: usize = 64 * 1024 * 1024;
/// The stream-backed `/RC` bytes one Auto print job hydrates in all.
const RICH_TEXT_STREAMS_BYTES: usize = 16 * 1024 * 1024;
/// The stream-backed text-widget `/V` bytes one Auto print job hydrates in all.
const WIDGET_VALUE_STREAMS_BYTES: usize = 16 * 1024 * 1024;

// Decisions and work limits belong to the whole print job, across sheets.
#[derive(Default)]
struct WidgetJob {
    protected: Option<bool>,
    groups: HashMap<ObjectId, Option<ButtonGroup>>,
    count: usize,
    bytes: usize,
    unresolved: bool,
}

impl WidgetJob {
    fn protected(&mut self, document: &Document) -> bool {
        *self.protected.get_or_insert_with(|| stored_only(document))
    }
}

fn stored_only(document: &Document) -> bool {
    if let Ok(catalog) = document.catalog() {
        if catalog.has(b"Perms") {
            return true;
        }
        if let Ok(form) = catalog
            .get_deref(b"AcroForm", document)
            .and_then(Object::as_dict)
        {
            if form.has(b"XFA")
                || form
                    .get_deref(b"SigFlags", document)
                    .and_then(Object::as_i64)
                    .is_ok_and(|flags| flags & 1 != 0)
            {
                return true;
            }
        }
    }
    document
        .objects
        .values()
        .filter_map(|obj| obj.as_dict().ok())
        .any(|dict| {
            crate::conformance::dictionary_is_signature(document, dict)
                || (matches!(
                    dict.get_deref(b"FT", document).and_then(Object::as_name),
                    Ok(b"Sig")
                ) && dict.get(b"V").is_ok_and(|v| !v.is_null()))
        })
}

fn acroform_need_appearances(document: &Document) -> bool {
    document
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"AcroForm").ok())
        .and_then(|value| document.dereference(value).ok()?.1.as_dict().ok())
        .and_then(|acroform| acroform.get(b"NeedAppearances").ok())
        .and_then(|value| document.dereference(value).ok()?.1.as_bool().ok())
        .unwrap_or(false)
}

fn clear_need_appearances(document: &mut Document) -> Option<ObjectId> {
    let catalog_id = document.trailer.get(b"Root").ok()?.as_reference().ok()?;
    let mut current = document
        .get_dictionary(catalog_id)
        .ok()?
        .get(b"AcroForm")
        .ok()?
        .clone();
    let mut target_id = None;
    let mut seen = HashSet::new();
    for _ in 0..=PDF_REFERENCE_LIMIT {
        match current {
            Object::Reference(id) => {
                if !seen.insert(id) {
                    return None;
                }
                target_id = Some(id);
                current = document.get_object(id).ok()?.clone();
            }
            Object::Dictionary(mut acroform) => {
                acroform.set("NeedAppearances", Object::Boolean(false));
                return if let Some(acroform_id) = target_id {
                    document
                        .objects
                        .insert(acroform_id, Object::Dictionary(acroform));
                    Some(acroform_id)
                } else {
                    document
                        .get_dictionary_mut(catalog_id)
                        .ok()?
                        .set("AcroForm", Object::Dictionary(acroform));
                    Some(catalog_id)
                };
            }
            _ => return None,
        }
    }
    None
}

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

/// The embedded font programs missing FreeText or form-widget appearances on
/// the page may draw with. A lookup that fails leaves its fonts out, so
/// synthesis uses its fallbacks.
#[derive(Default)]
struct PrintStreams {
    rich_text: std::collections::BTreeSet<ObjectId>,
    fonts: std::collections::BTreeSet<ObjectId>,
    values: std::collections::BTreeSet<ObjectId>,
    widgets: usize,
}

impl PrintStreams {
    fn hydrate(
        self,
        font_budget: usize,
        mut read_stream: impl FnMut(ObjectId, usize) -> Option<usize>,
    ) {
        for (ids, per_stream, mut left) in [
            (self.fonts, FONT_PROGRAM_BYTES, font_budget),
            (
                self.rich_text,
                crate::rich_text::MAX_RICH_TEXT_BYTES,
                RICH_TEXT_STREAMS_BYTES,
            ),
            (
                self.values,
                MAX_STAMP_APPEARANCE_STREAM_BYTES,
                WIDGET_VALUE_STREAMS_BYTES,
            ),
        ] {
            for id in ids {
                if left == 0 {
                    break;
                }
                if let Some(read) = read_stream(id, per_stream.min(left)) {
                    left = left.saturating_sub(read);
                }
            }
        }
    }

    fn collect(
        &mut self,
        document: &Document,
        page_id: ObjectId,
        protected: bool,
        regenerate: bool,
        source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
    ) {
        let Ok(page) = document.get_dictionary(page_id) else {
            return;
        };
        let Ok(Some((_, annots))) = read_optional_page_annots(document, page) else {
            return;
        };
        for item in annots {
            let Ok((id, Object::Dictionary(annotation))) = document.dereference(item) else {
                continue;
            };
            if !is_printed(document, annotation) {
                continue;
            }
            let stored = if source_streams.is_some() {
                annotation_normal_appearance_with_streams(document, annotation, source_streams)
                    .is_some()
            } else {
                annotation_normal_appearance(document, annotation).is_some()
            };
            let resources = match resolved_subtype(document, annotation) {
                Some(b"FreeText") if !stored => {
                    self.rich_text
                        .extend(crate::rich_text::free_text_rc_stream_id(
                            document, annotation,
                        ));
                    free_text_fonts(document, annotation, page_id).unwrap_or_default()
                }
                Some(b"Widget") if !protected && self.widgets < MAX_PRINT_WIDGETS => {
                    let field = collect_inherited_widget_field(
                        document,
                        annotation,
                        id,
                        page_id,
                        None,
                        WidgetMode::Source,
                        stored && !regenerate,
                        source_streams,
                    );
                    if stored && !regenerate && field.ff & FIELD_FLAG_PASSWORD == 0 {
                        continue;
                    }
                    self.widgets += 1;
                    if field.invalid || !matches!(field.ft.as_deref(), Some(b"Tx" | b"Ch")) {
                        continue;
                    }
                    if field.ft.as_deref() == Some(b"Tx") {
                        self.values.extend(field.v_stream_id);
                    }
                    field.dr_dicts
                }
                _ => continue,
            };
            for fonts in resources {
                self.fonts.extend(
                    fonts
                        .iter()
                        .filter_map(|(_, font)| font_program_id(document, font)),
                );
            }
        }
    }
}

/// Reads the unread font programs that synthesized print appearances may draw
/// with, each by its byte range, at most `FONT_PROGRAMS_BYTES` in all; a
/// program the annotations share is read once. A program above its own
/// ceiling or past the budget, or one the source cannot read, stays unread,
/// and synthesis skips it as an unusable program.
fn read_font_programs_within<S: ByteSource>(
    incremental: &mut IncrementalDocument,
    source: &SourcePdf<S>,
    page_ids: &BTreeMap<u32, ObjectId>,
    budget: usize,
) -> bool {
    let document = &incremental.previous_document;
    let regenerate = acroform_need_appearances(document);
    let protected = stored_only(document);
    let mut streams = PrintStreams::default();
    for &page in page_ids.values() {
        streams.collect(document, page, protected, regenerate, None);
    }
    streams.hydrate(budget, |id, ceiling| {
        if !incremental.unavailable_base_streams.contains(&id) {
            return None;
        }
        incremental
            .materialize_base_stream(source as StructuralSource, id, ceiling)
            .ok()?;
        Some(
            incremental
                .previous_document
                .get_object(id)
                .ok()?
                .as_stream()
                .ok()?
                .content
                .len(),
        )
    });
    protected
}

fn all_printed_widgets_have_normal_appearance(
    document: &Document,
    page_ids: &BTreeMap<u32, ObjectId>,
) -> bool {
    for &page_id in page_ids.values() {
        let Ok(page) = document.get_dictionary(page_id) else {
            continue;
        };
        let Ok(Some((_, annots))) = read_optional_page_annots(document, page) else {
            continue;
        };
        for item in annots {
            let Ok(annotation) = document.dereference(item).and_then(|(_, v)| v.as_dict()) else {
                continue;
            };
            if resolved_subtype(document, annotation) == Some(b"Widget")
                && is_printed(document, annotation)
                && annotation_normal_appearance(document, annotation).is_none()
            {
                return false;
            }
        }
    }
    true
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
    let mut streams = PrintStreams::default();
    let protected = stored_only(document);
    let regenerate = acroform_need_appearances(document);
    for &page_id in page_ids {
        streams.collect(
            document,
            page_id,
            protected,
            regenerate,
            Some(source_streams),
        );
    }

    streams.hydrate(FONT_PROGRAMS_BYTES, |id, ceiling| {
        let &(offset, byte_len) = source_streams.get(&id)?;
        let byte_len = usize::try_from(byte_len).ok()?;
        if byte_len == 0 || byte_len > ceiling {
            return None;
        }
        let stream = document.objects.get_mut(&id)?.as_stream_mut().ok()?;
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
    });
}

#[derive(Default)]
struct InheritedWidgetField {
    ft: Option<Vec<u8>>,
    ff: i64,
    v: Option<Object>,
    v_stream_id: Option<ObjectId>,
    choice: Option<std::result::Result<(String, PrintTextFlow), PrintAnnotationOmissionReason>>,
    da: Option<Vec<u8>>,
    q: Option<i64>,
    kid_index: Option<usize>,
    multiple: bool,
    direct_matches: usize,
    duplicate: bool,
    export: Option<String>,
    invalid: bool,
    dr_dicts: Vec<Dictionary>,
}

struct ChoiceOption {
    export_value: String,
    display_value: String,
}

fn read_choice_string(
    object: &Object,
    remaining_bytes: &mut usize,
) -> std::result::Result<String, PrintAnnotationOmissionReason> {
    let Object::String(raw, _) = object else {
        return Err(PrintAnnotationOmissionReason::InvalidAppearance);
    };
    if raw.len() > MAX_CHOICE_STRING_BYTES || raw.len() > *remaining_bytes {
        return Err(PrintAnnotationOmissionReason::InvalidAppearance);
    }
    *remaining_bytes -= raw.len();
    pdf_string_to_text(object).ok_or(PrintAnnotationOmissionReason::InvalidAppearance)
}

fn read_choice_options(
    document: &Document,
    object: &Object,
    remaining_bytes: &mut usize,
) -> std::result::Result<Vec<ChoiceOption>, PrintAnnotationOmissionReason> {
    let items = document
        .dereference(object)
        .ok()
        .and_then(|(_, value)| value.as_array().ok())
        .ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?;
    if items.len() > MAX_CHOICE_OPTIONS {
        return Err(PrintAnnotationOmissionReason::InvalidAppearance);
    }
    let mut options = Vec::with_capacity(items.len());
    for item in items {
        let resolved = document
            .dereference(item)
            .map_err(|_| PrintAnnotationOmissionReason::InvalidAppearance)?
            .1;
        let (export_value, display_value) = match resolved {
            Object::Array(pair) => {
                if pair.len() != 2 {
                    return Err(PrintAnnotationOmissionReason::InvalidAppearance);
                }
                let export_obj = document
                    .dereference(&pair[0])
                    .map_err(|_| PrintAnnotationOmissionReason::InvalidAppearance)?
                    .1;
                let display_obj = document
                    .dereference(&pair[1])
                    .map_err(|_| PrintAnnotationOmissionReason::InvalidAppearance)?
                    .1;
                (
                    read_choice_string(export_obj, remaining_bytes)?,
                    read_choice_string(display_obj, remaining_bytes)?,
                )
            }
            Object::String(_, _) => {
                let text = read_choice_string(resolved, remaining_bytes)?;
                (text.clone(), text)
            }
            _ => return Err(PrintAnnotationOmissionReason::InvalidAppearance),
        };
        options.push(ChoiceOption {
            export_value,
            display_value,
        });
    }
    Ok(options)
}

fn read_choice_values(
    document: &Document,
    object: &Object,
    remaining_bytes: &mut usize,
) -> std::result::Result<Vec<String>, PrintAnnotationOmissionReason> {
    let resolved = document
        .dereference(object)
        .map_err(|_| PrintAnnotationOmissionReason::InvalidAppearance)?
        .1;
    match resolved {
        Object::String(_, _) => Ok(vec![read_choice_string(resolved, remaining_bytes)?]),
        Object::Array(items) => {
            if items.len() > MAX_CHOICE_OPTIONS {
                return Err(PrintAnnotationOmissionReason::InvalidAppearance);
            }
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let resolved_item = document
                    .dereference(item)
                    .map_err(|_| PrintAnnotationOmissionReason::InvalidAppearance)?
                    .1;
                values.push(read_choice_string(resolved_item, remaining_bytes)?);
            }
            Ok(values)
        }
        _ => Err(PrintAnnotationOmissionReason::InvalidAppearance),
    }
}

#[derive(Default)]
struct ButtonGroup {
    indices: HashMap<ObjectId, usize>,
    exports: Vec<String>,
    duplicates: HashSet<String>,
    direct_matches: usize,
}

impl ButtonGroup {
    fn read(
        document: &Document,
        kids: &[Object],
        value: Option<&Object>,
        options: Option<&Object>,
        bytes: &mut usize,
        source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
    ) -> Option<Self> {
        if kids.len() > MAX_CHOICE_OPTIONS {
            return None;
        }
        let mut group = Self::default();
        if value.is_some_and(
            |v| matches!(v,Object::Name(n)|Object::String(n,_) if n.len()>MAX_CHOICE_STRING_BYTES),
        ) {
            return None;
        }
        let name = value.and_then(value_as_state_name);
        for (index, kid) in kids.iter().enumerate() {
            let id = kid.as_reference().ok()?;
            if group.indices.insert(id, index).is_some() {
                return None;
            }
            if name
                .as_ref()
                .is_some_and(|n| sibling_has_usable_normal_state(document, id, n, source_streams))
            {
                group.direct_matches += 1;
            }
        }
        if let Some(raw) = options {
            let mut left = MAX_CHOICE_TOTAL_BYTES.min(MAX_WIDGET_BYTES.saturating_sub(*bytes));
            let start = left;
            let mut seen = HashSet::new();
            let options = read_choice_options(document, raw, &mut left);
            *bytes += start - left;
            for option in options.ok()? {
                let export = option.export_value;
                if !seen.insert(export.clone()) {
                    group.duplicates.insert(export.clone());
                }
                group.exports.push(export);
            }
        }
        Some(group)
    }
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

#[allow(clippy::too_many_arguments)]
fn collect_inherited_widget_field(
    document: &Document,
    widget: &Dictionary,
    widget_id: Option<ObjectId>,
    page_id: ObjectId,
    mut job: Option<&mut WidgetJob>,
    mode: WidgetMode,
    keep_stored: bool,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> InheritedWidgetField {
    let mut chain = vec![(widget_id, widget)];
    let mut invalid = false;
    let mut current = widget;
    while let Ok(parent) = current.get(b"Parent") {
        if parent.is_null() {
            break;
        }
        let Ok((Some(id), Object::Dictionary(dict))) = document.dereference(parent) else {
            invalid = true;
            break;
        };
        if chain.len() > MAX_FIELD_PARENT_DEPTH || chain.iter().any(|(seen, _)| *seen == Some(id)) {
            invalid = true;
            break;
        }
        chain.push((Some(id), dict));
        current = dict;
    }
    let inherited = |key: &[u8]| {
        chain.iter().find_map(|(_, dict)| {
            let raw = dict.get(key).ok()?;
            match document.dereference(raw) {
                Ok((_, Object::Null)) => None,
                Ok((_, value)) => Some(value),
                Err(_) => Some(raw),
            }
        })
    };
    let ft = inherited(b"FT")
        .and_then(|v| v.as_name().ok())
        .map(<[u8]>::to_vec);
    let ff = inherited(b"Ff").and_then(|v| v.as_i64().ok()).unwrap_or(0);
    if invalid
        && inherited(b"Ff").is_none()
        && ft.as_deref() == Some(b"Tx")
        && chain.len() > MAX_FIELD_PARENT_DEPTH
    {
        // No trusted flags beyond the depth limit.
        return InheritedWidgetField {
            invalid: true,
            ft,
            ff: FIELD_FLAG_PASSWORD,
            ..Default::default()
        };
    }
    if invalid || (keep_stored && (ft.as_deref() != Some(b"Tx") || ff & FIELD_FLAG_PASSWORD == 0)) {
        return InheritedWidgetField {
            invalid,
            ft,
            ff,
            ..Default::default()
        };
    }
    let form = document
        .catalog()
        .ok()
        .and_then(|c| c.get_deref(b"AcroForm", document).ok()?.as_dict().ok());
    let default = |key: &[u8]| inherited(key).or_else(|| form?.get_deref(key, document).ok());
    let da = default(b"DA")
        .and_then(|v| v.as_str().ok())
        .filter(|v| v.len() <= MAX_CHOICE_STRING_BYTES)
        .map(<[u8]>::to_vec);
    let q = default(b"Q").and_then(|v| v.as_i64().ok());
    let mut dr_dicts = Vec::new();
    if matches!(ft.as_deref(), Some(b"Tx" | b"Ch")) {
        for dr in chain
            .iter()
            .filter_map(|(_, dict)| dict.get(b"DR").ok())
            .chain(
                resolve_inherited_object(document, page_id, b"Resources")
                    .ok()
                    .flatten(),
            )
            .chain(form.and_then(|f| f.get(b"DR").ok()))
        {
            if let Some(fonts) = read_font_dict_from_resources(document, dr) {
                dr_dicts.push(fonts);
            }
        }
    }
    let value = inherited(b"V");
    let v_stream_id = chain
        .iter()
        .find_map(|(_, dict)| {
            let (id, obj) = document.dereference(dict.get(b"V").ok()?).ok()?;
            (!obj.is_null()).then_some((id, obj))
        })
        .and_then(|(id, obj)| matches!(obj, Object::Stream(_)).then_some(id).flatten());
    if job.is_some()
        && is_backed_nonempty_stream(v_stream_id, source_streams)
        && matches!(value, Some(Object::Stream(stream)) if stream.content.is_empty())
    {
        invalid = true;
    }
    let choice = ft.as_deref() == Some(b"Ch");
    let mut kid_index = None;
    let mut multiple = false;
    let mut direct_matches = 0;
    let mut duplicate = false;
    let mut export = None;
    if let (Some(b"Btn"), Some(target), Some(cache)) = (ft.as_deref(), widget_id, job.as_mut()) {
        if let Some((Some(parent), dict)) = chain.iter().find(|(_, dict)| dict.has(b"Kids")) {
            let group = cache.groups.entry(*parent).or_insert_with(|| {
                let kids = dict.get_deref(b"Kids", document).ok()?.as_array().ok()?;
                ButtonGroup::read(
                    document,
                    kids,
                    value,
                    inherited(b"Opt"),
                    &mut cache.bytes,
                    source_streams,
                )
            });
            if let Some(group) = group {
                kid_index = group.indices.get(&target).copied();
                multiple = group.indices.len() > 1;
                direct_matches = group.direct_matches;
                export = kid_index.and_then(|idx| group.exports.get(idx)).cloned();
                duplicate = export
                    .as_ref()
                    .is_some_and(|v| group.duplicates.contains(v));
                invalid |= kid_index.is_none();
            } else {
                invalid = true;
            }
        }
    }
    let remaining = MAX_WIDGET_BYTES.saturating_sub(job.as_ref().map_or(0, |cache| cache.bytes));
    let v = value.filter(|_| job.is_some() && !choice).and_then(|obj| {
        let allowed = match obj {
            Object::String(bytes, _) | Object::Name(bytes) => {
                bytes.len() <= MAX_CHOICE_STRING_BYTES.min(remaining)
            }
            Object::Stream(stream) => {
                stream.content.len() <= MAX_STAMP_APPEARANCE_STREAM_BYTES.min(remaining)
            }
            _ => false,
        };
        invalid |= !allowed;
        allowed.then(|| obj.clone())
    });
    invalid |= ft.as_deref() == Some(b"Tx")
        && ((ff & (1 << 24)) != 0 || (value.is_none() && inherited(b"RV").is_some()));
    let choice = job.filter(|_| choice && !invalid).map(|cache| match mode {
        WidgetMode::Source => source_choice_text(document, ff, inherited, &mut cache.bytes),
        WidgetMode::Projected => projected_choice_text(widget),
    });
    InheritedWidgetField {
        ft,
        ff,
        v,
        v_stream_id,
        choice,
        da,
        q,
        kid_index,
        multiple,
        direct_matches,
        duplicate,
        export,
        invalid,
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
    let has_multiple_kids = field.multiple;
    let has_opt_binding = field.export.is_some();
    // 1. Give an unambiguous direct `/V` state name priority across the radio
    //    group so direct matching on one kid and `/Opt` fallback on another
    //    cannot select two widgets at once.
    if let Some(v_name) = field.v.as_ref().and_then(value_as_state_name) {
        if v_name != b"Off" {
            if is_radio && has_multiple_kids {
                let direct_matches = field.direct_matches;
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
    if let (Some(export_value), Some(kid_index)) = (&field.export, field.kid_index) {
        let matches = field
            .v
            .as_ref()
            .and_then(value_as_opt_text)
            .is_some_and(|v_text| v_text == *export_value && v_text != "Off");
        if matches {
            if is_radio && has_multiple_kids && !in_unison && field.duplicate {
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
    let has_multiple_kids = field.multiple;
    if is_radio && has_multiple_kids {
        if let Some(v_name) = value_as_state_name(v) {
            if v_name != b"Off" {
                let direct_matches = field.direct_matches;
                if direct_matches == 1 || (direct_matches > 1 && in_unison) {
                    return Ok(false);
                }
            }
        }
    }
    if let Some(export) = &field.export {
        if is_radio && !in_unison && field.duplicate && v_text == *export {
            return Err(PrintAnnotationOmissionReason::AmbiguousWidgetState);
        }
        return Ok(v_text == *export);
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

fn widget_mk_rotation(document: &Document, annotation: &Dictionary) -> i64 {
    use crate::free_text_frame::entry;
    entry(document, annotation, b"MK")
        .and_then(|v| v.as_dict().ok())
        .and_then(|mk| entry(document, mk, b"R"))
        .and_then(|v| v.as_i64().ok())
        .filter(|r| r % 90 == 0)
        .map_or(0, |r| r.rem_euclid(360))
}

fn synthesize_widget_frame(
    document: &Document,
    annotation: &Dictionary,
    rect: PdfRect,
    is_circle: bool,
    default_border: bool,
    rotation: i64,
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
    if rotation != 0 && !is_circle && border_is_underlined(document, &temp) {
        if let Some(inner) = annotation_inner_rect(document, &temp) {
            if let Ok(geometry) = crate::text_box_font::geometry(inner, 0, rotation) {
                let inset = border_width / 2.0;
                let (gw, gh) = (geometry.width, geometry.height);
                content.push_str(&format!("{} cm\n", format_operands(&geometry.matrix)));
                if bg.is_some() {
                    let fill_w = (gw - border_width).max(0.0);
                    let fill_h = (gh - border_width).max(0.0);
                    content.push_str(&format!(
                        "{} {} {} {} re f\n",
                        format_operands(&[inset]),
                        format_operands(&[inset]),
                        format_operands(&[fill_w]),
                        format_operands(&[fill_h]),
                    ));
                }
                if stroke.is_some() {
                    content.push_str(&format!(
                        "{} {} m {} {} l S\n",
                        format_operands(&[inset]),
                        format_operands(&[inset]),
                        format_operands(&[(gw - inset).max(inset)]),
                        format_operands(&[inset]),
                    ));
                }
            }
        }
    } else if let Some(shape) = rectangle_appearance(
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
/// inherited values. The print paths see the original field graph.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WidgetMode {
    Source,
    Projected,
}

fn sanitize_choice_label(value: &str) -> String {
    value
        .replace("\r\n", " ")
        .replace(['\r', '\n', '\u{2028}', '\u{2029}'], " ")
}

fn source_choice_text<'a>(
    document: &Document,
    flags: i64,
    inherited: impl Fn(&[u8]) -> Option<&'a Object>,
    used: &mut usize,
) -> std::result::Result<(String, PrintTextFlow), PrintAnnotationOmissionReason> {
    let combo = (flags & FIELD_FLAG_COMBO) != 0;
    let single = combo || (flags & FIELD_FLAG_MULTISELECT) == 0;
    let mut remaining_bytes = MAX_CHOICE_TOTAL_BYTES.min(MAX_WIDGET_BYTES.saturating_sub(*used));
    let allowance = remaining_bytes;
    let options = match inherited(b"Opt") {
        Some(raw) => read_choice_options(document, raw, &mut remaining_bytes),
        None => Ok(Vec::new()),
    };
    *used += allowance - remaining_bytes;
    let mut options = options?;
    let mut selected = std::collections::BTreeSet::new();
    if let Some(raw_i) = inherited(b"I") {
        let indices = document
            .dereference(raw_i)
            .ok()
            .and_then(|(_, v)| v.as_array().ok())
            .ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?;
        if indices.len() > MAX_CHOICE_OPTIONS {
            return Err(PrintAnnotationOmissionReason::InvalidAppearance);
        }
        for item in indices {
            let index = document
                .dereference(item)
                .ok()
                .and_then(|(_, v)| v.as_i64().ok())
                .and_then(|v| usize::try_from(v).ok())
                .ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?;
            if index >= options.len() {
                return Err(PrintAnnotationOmissionReason::InvalidAppearance);
            }
            selected.insert(index);
        }
    }

    // `/I` disambiguates duplicate export values and overrides a stale `/V`.
    let mut custom = None;
    if selected.is_empty() {
        let raw_value = inherited(b"V").or_else(|| inherited(b"DV"));
        let before = remaining_bytes;
        let values = match raw_value {
            Some(raw) => read_choice_values(document, raw, &mut remaining_bytes),
            None => Ok(Vec::new()),
        };
        *used += before - remaining_bytes;
        let values = values?;
        if single && values.len() > 1 {
            return Err(PrintAnnotationOmissionReason::InvalidAppearance);
        }
        if !combo && options.is_empty() {
            for value in values {
                selected.insert(options.len());
                options.push(ChoiceOption {
                    export_value: String::new(),
                    display_value: value,
                });
            }
        } else {
            let mut by_export: HashMap<&str, Option<usize>> = HashMap::with_capacity(options.len());
            for (index, option) in options.iter().enumerate() {
                by_export
                    .entry(option.export_value.as_str())
                    .and_modify(|idx| *idx = None)
                    .or_insert(Some(index));
            }
            for value in values {
                match by_export.get(value.as_str()) {
                    Some(Some(index)) => {
                        selected.insert(*index);
                    }
                    Some(None) => {
                        return Err(PrintAnnotationOmissionReason::AmbiguousWidgetState);
                    }
                    None if combo => custom = Some(value),
                    None => {}
                }
            }
        }
    }
    if single && selected.len() > 1 {
        return Err(PrintAnnotationOmissionReason::InvalidAppearance);
    }

    if combo {
        let value = selected
            .first()
            .map(|&i| options[i].display_value.as_str())
            .or(custom.as_deref());
        Ok((
            sanitize_choice_label(value.ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?),
            PrintTextFlow::Combo,
        ))
    } else {
        if options.is_empty() {
            return Err(PrintAnnotationOmissionReason::InvalidAppearance);
        }
        let top = inherited(b"TI")
            .and_then(|v| v.as_i64().ok())
            .and_then(|ti| usize::try_from(ti).ok())
            .filter(|&ti| ti < options.len());
        let labels: Vec<String> = options
            .iter()
            .map(|option| sanitize_choice_label(&option.display_value))
            .collect();
        Ok((
            labels.join("\n"),
            PrintTextFlow::List {
                top,
                selected: selected.into_iter().collect(),
            },
        ))
    }
}

fn projected_choice_text(
    annotation: &Dictionary,
) -> std::result::Result<(String, PrintTextFlow), PrintAnnotationOmissionReason> {
    if let Ok(Object::Array(options)) = annotation.get(b"Opt") {
        let mut left = MAX_CHOICE_TOTAL_BYTES;
        let labels = options
            .iter()
            .map(|obj| read_choice_string(obj, &mut left))
            .collect::<std::result::Result<Vec<_>, _>>()?;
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
        let label = annotation
            .get(b"V")
            .ok()
            .and_then(pdf_string_to_text)
            .ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?;
        Ok((label, PrintTextFlow::Combo))
    }
}

fn text_field_body(
    document: &Document,
    field: &InheritedWidgetField,
    remaining: usize,
) -> std::result::Result<(String, PrintTextFlow), PrintAnnotationOmissionReason> {
    let raw_text = match &field.v {
        None => return Err(PrintAnnotationOmissionReason::InvalidAppearance),
        Some(value @ Object::String(..)) => {
            pdf_string_to_text(value).ok_or(PrintAnnotationOmissionReason::InvalidAppearance)?
        }
        Some(Object::Stream(stream)) => {
            if is_unread_base_stream(document, stream) {
                return Err(PrintAnnotationOmissionReason::InvalidAppearance);
            }
            let bytes = crate::decompressed_stream_with_limit(
                stream,
                MAX_STAMP_APPEARANCE_STREAM_BYTES.min(remaining),
            )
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
    mut field: InheritedWidgetField,
    widgets: WidgetMode,
    fonts: &mut PrintFonts,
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
    let rotation = widget_mk_rotation(document, annotation);

    match field.ft.as_deref() {
        Some(b"Btn") => {
            if (field.ff & FIELD_FLAG_PUSHBUTTON) != 0 {
                return Err(PrintAnnotationOmissionReason::UnsupportedWidget);
            }
            let is_radio = (field.ff & FIELD_FLAG_RADIO) != 0;
            let checked = resolve_button_checked_state(document, annotation, &field)?;
            // An unchecked button without a picture shows nothing of its own:
            // official forms print the box as part of the page.
            let (mut content, border_width) =
                synthesize_widget_frame(document, annotation, rect, is_radio, checked, rotation);
            if checked {
                let mut temp = annotation.clone();
                temp.set("Rect", rect_object(rect));
                let inner = annotation_inner_rect(document, &temp).unwrap_or(rect);
                let inset = border_width
                    .min(inner.width() * 0.25)
                    .min(inner.height() * 0.25);
                let mark_rect = PdfRect {
                    x1: inner.x1 + inset,
                    y1: inner.y1 + inset,
                    x2: inner.x2 - inset,
                    y2: inner.y2 - inset,
                };
                if mark_rect.width() > 0.0 && mark_rect.height() > 0.0 {
                    let geometry = crate::text_box_font::geometry(mark_rect, 0, rotation)
                        .map_err(|_| PrintAnnotationOmissionReason::InvalidGeometry)?;
                    let (w, h) = (geometry.width, geometry.height);
                    if is_radio {
                        let center = (w / 2.0, h / 2.0);
                        let radii = (w * 0.28, h * 0.28);
                        content.push_str(&format!(
                            "q\n{} cm\n{}\n{}f\nQ\n",
                            format_operands(&geometry.matrix),
                            colour_operands(&fg_color, true),
                            ellipse_path(center, radii),
                        ));
                    } else {
                        let stroke_w = (w.min(h) * 0.14).clamp(0.8, 3.0);
                        content.push_str(&format!(
                            "q\n{} cm\n{} {} w 1 J 1 j\n{} {} m\n{} {} l\n{} {} l\nS\nQ\n",
                            format_operands(&geometry.matrix),
                            colour_operands(&fg_color, false),
                            format_operands(&[stroke_w]),
                            format_operands(&[w * 0.20]),
                            format_operands(&[h * 0.50]),
                            format_operands(&[w * 0.42]),
                            format_operands(&[h * 0.24]),
                            format_operands(&[w * 0.80]),
                            format_operands(&[h * 0.76]),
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
                field
                    .choice
                    .take()
                    .ok_or(PrintAnnotationOmissionReason::InvalidAppearance)??
            } else {
                text_field_body(
                    document,
                    &field,
                    MAX_WIDGET_BYTES.saturating_sub(fonts.widgets.bytes),
                )?
            };
            if !choice {
                fonts.widgets.bytes = fonts.widgets.bytes.saturating_add(text.len());
            }
            if fonts.widgets.bytes > MAX_WIDGET_BYTES {
                return Err(PrintAnnotationOmissionReason::InvalidAppearance);
            }
            let (mut content, border_width) =
                synthesize_widget_frame(document, annotation, rect, false, false, rotation);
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
                    let geometry = crate::text_box_font::geometry(text_rect, 0, rotation)
                        .map_err(|_| PrintAnnotationOmissionReason::InvalidGeometry)?;
                    let size_policy = if da.is_autosize() || (choice && da.font_size().is_none()) {
                        TextSizePolicy::Auto
                    } else {
                        TextSizePolicy::Fixed(da.font_size().unwrap_or(12.0))
                    };
                    let alignment = TextAlignment::from_pdf_quadding(field.q);
                    let font_name = da.font.unwrap_or_else(|| b"Helv".to_vec());
                    let covered = append_laid_out_text_body(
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
                    if !covered && widgets == WidgetMode::Source {
                        return Err(PrintAnnotationOmissionReason::InvalidAppearance);
                    }
                } else {
                    return Err(PrintAnnotationOmissionReason::InvalidGeometry);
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

enum WidgetMaterializeResult {
    Unchanged,
    Modified,
    Suppressed(PrintAnnotationOmissionReason),
    Omitted(PrintAnnotationOmissionReason),
}

#[allow(clippy::too_many_arguments)]
fn materialize_widget_annotation(
    document: &mut Document,
    annotation: &mut Dictionary,
    widget_id: Option<ObjectId>,
    page_id: ObjectId,
    has_usable_ap: bool,
    need_appearances: bool,
    widgets: WidgetMode,
    fonts: &mut PrintFonts,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> Result<WidgetMaterializeResult> {
    let source = widgets == WidgetMode::Source;
    let protected = source && fonts.widgets.protected(document);
    let regenerate = source && need_appearances && !protected;
    let paint = !protected
        && fonts.widgets.count < MAX_PRINT_WIDGETS
        && fonts.widgets.bytes < MAX_WIDGET_BYTES;
    let field = collect_inherited_widget_field(
        document,
        annotation,
        widget_id,
        page_id,
        paint.then_some(&mut fonts.widgets),
        widgets,
        has_usable_ap && !regenerate,
        source_streams,
    );
    let password = field.ff & FIELD_FLAG_PASSWORD != 0 && field.ft.as_deref() == Some(b"Tx");
    if !password
        && has_usable_ap
        && (!regenerate || !matches!(field.ft.as_deref(), Some(b"Tx" | b"Ch")))
    {
        return Ok(WidgetMaterializeResult::Unchanged);
    }
    fonts.widgets.count += 1;
    let result = if !paint || field.invalid {
        Err(PrintAnnotationOmissionReason::InvalidAppearance)
    } else {
        resolve_widget_state_from_ap_dict(document, annotation, &field, source_streams).and_then(
            |state| {
                if let Some(name) = state {
                    annotation.set("AS", Object::Name(name));
                } else {
                    let appearance =
                        synthesize_widget_appearance(document, annotation, field, widgets, fonts)?;
                    return Ok(Some(appearance));
                }
                Ok(None)
            },
        )
    };
    match result {
        Ok(appearance) => {
            if let Some(id) = appearance {
                wrap_synthesized_graphics_state(document, annotation, id)?;
                annotation.set("AP", Dictionary::from_iter([("N", Object::Reference(id))]));
                annotation.remove(b"CA");
                annotation.remove(b"BM");
            }
            Ok(WidgetMaterializeResult::Modified)
        }
        Err(reason) => {
            fonts.widgets.unresolved = true;
            if password {
                // A stored picture can contain clear text. Suppress it even when
                // the document forbids generating replacement artwork.
                annotation.set("F", ANNOTATION_FLAG_HIDDEN);
                return Ok(WidgetMaterializeResult::Suppressed(reason));
            }
            if has_usable_ap {
                Ok(WidgetMaterializeResult::Unchanged)
            } else {
                Ok(WidgetMaterializeResult::Omitted(reason))
            }
        }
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
    let need_appearances = widgets == WidgetMode::Source && acroform_need_appearances(document);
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
        let subtype_slice = subtype.as_deref();
        let is_widget = subtype_slice == Some(b"Widget");
        let needs_flag =
            !annotation.has(b"F") && read_managed_shape_stable_key(&annotation).is_some();
        let has_usable_ap =
            annotation_normal_appearance_with_streams(document, &annotation, source_streams)
                .is_some();
        if !needs_flag && has_usable_ap && !is_widget {
            continue;
        }
        if needs_flag {
            set_print_flag(&mut annotation, ANNOTATION_FLAG_PRINT);
        }
        let mut modified = needs_flag;
        if is_widget {
            match materialize_widget_annotation(
                document,
                &mut annotation,
                widget_id,
                page_id,
                has_usable_ap,
                need_appearances,
                widgets,
                fonts,
                source_streams,
            )? {
                WidgetMaterializeResult::Unchanged => {}
                WidgetMaterializeResult::Modified => modified = true,
                WidgetMaterializeResult::Suppressed(reason)
                | WidgetMaterializeResult::Omitted(reason) => {
                    omitted_in_pass1.insert((page_number, annotation_index));
                    report.record_omission(page_number, annotation_index, reason);
                }
            }
        } else if !has_usable_ap {
            if subtype_slice.is_some_and(|s| {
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

/// Auto-print pass: gives each printed EVB-drawn annotation or form widget on
/// the page that lacks a usable normal appearance (or requires regeneration
/// under `/AcroForm /NeedAppearances true`) the appearance a stock reader would
/// draw, with opacity and blend mode inside it. Other subtypes stay untouched
/// for the system printer.
pub(crate) fn materialize_print_appearances(
    document: &mut Document,
    page_id: ObjectId,
    fonts: &mut PrintFonts,
    page_number: u32,
    report: &mut PrintLayoutReport,
) -> Result<Vec<ObjectId>> {
    let (array_id, mut items) = {
        let page = document.get_dictionary(page_id)?;
        match read_optional_page_annots(document, page)? {
            Some((array_id, items)) => (array_id, items.to_vec()),
            None => return Ok(Vec::new()),
        }
    };
    let need_appearances = acroform_need_appearances(document);
    let mut changed = Vec::new();
    let mut direct_changed = false;
    for (idx, item) in items.iter_mut().enumerate() {
        let (widget_id, mut annotation) = match &*item {
            Object::Reference(id) => match document.get_dictionary(*id) {
                Ok(dict) => (Some(*id), dict.clone()),
                Err(_) => continue,
            },
            Object::Dictionary(annotation) => (None, annotation.clone()),
            _ => continue,
        };
        if !is_printed(document, &annotation) {
            continue;
        }
        let subtype = resolved_subtype(document, &annotation).map(<[u8]>::to_vec);
        let subtype_slice = subtype.as_deref();
        let has_usable_ap = annotation_normal_appearance(document, &annotation).is_some();
        let needs_flag =
            !annotation.has(b"F") && read_managed_shape_stable_key(&annotation).is_some();
        if subtype_slice == Some(b"Widget") {
            let mut modified = needs_flag;
            if needs_flag {
                set_print_flag(&mut annotation, ANNOTATION_FLAG_PRINT);
            }
            let result = materialize_widget_annotation(
                document,
                &mut annotation,
                widget_id,
                page_id,
                has_usable_ap,
                need_appearances,
                WidgetMode::Source,
                fonts,
                None,
            )?;
            if let WidgetMaterializeResult::Suppressed(reason)
            | WidgetMaterializeResult::Omitted(reason) = &result
            {
                report.record_omission(page_number, (idx + 1) as u32, *reason);
            }
            modified |= matches!(
                result,
                WidgetMaterializeResult::Modified | WidgetMaterializeResult::Suppressed(_)
            );
            if !modified {
                continue;
            }
        } else {
            let needs_appearance =
                subtype_slice.is_some_and(|s| EVB_DRAWN_SUBTYPES.contains(&s)) && !has_usable_ap;
            if !needs_flag && !needs_appearance {
                continue;
            }
            if needs_flag {
                set_print_flag(&mut annotation, ANNOTATION_FLAG_PRINT);
            }
            if needs_appearance {
                let synthesized = if subtype_slice == Some(b"FreeText") {
                    match missing_free_text_appearance(document, &annotation, page_id, fonts, false)
                    {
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

fn materialize_auto_print_revision<S: ByteSource>(
    incremental: &mut IncrementalDocument,
    source: &SourcePdf<S>,
    page_ids: &BTreeMap<u32, ObjectId>,
    report: &mut PrintLayoutReport,
) -> Result<bool> {
    let base_max_id = incremental.previous_document.max_id;
    let need_appearances = acroform_need_appearances(&incremental.previous_document);
    let protected = read_font_programs_within(incremental, source, page_ids, FONT_PROGRAMS_BYTES);

    let mut changed = Vec::new();
    let mut fonts = PrintFonts::default();
    fonts.widgets.protected = Some(protected);
    for (&page_number, &page_id) in page_ids {
        changed.extend(materialize_print_appearances(
            &mut incremental.previous_document,
            page_id,
            &mut fonts,
            page_number,
            report,
        )?);
    }
    let resolved = !fonts.widgets.unresolved && !protected && fonts.widgets.count > 0;
    fonts.embed(&mut incremental.previous_document)?;
    if changed.is_empty() {
        return Ok(false);
    }
    if need_appearances
        && resolved
        && all_printed_widgets_have_normal_appearance(&incremental.previous_document, page_ids)
    {
        if let Some(id) = clear_need_appearances(&mut incremental.previous_document) {
            changed.push(id);
        }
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
    Ok(true)
}

/// Auto printing keeps every page, box, rotation and content stream: one
/// incremental revision adds only the missing appearances and the objects that
/// name them, so memory follows those annotations rather than the document.
/// Nothing is written when no printed annotation needs an appearance or flag; the
/// caller then prints the source itself.
#[cfg(test)]
pub(crate) fn write_print_appearances_path(input_path: &Path, output_path: &Path) -> Result<()> {
    let (source, mut incremental) = SourcePdf::open_append_base_path(input_path)?;
    let page_ids = incremental.previous_document.get_pages();
    if !materialize_auto_print_revision(
        &mut incremental,
        &source,
        &page_ids,
        &mut PrintLayoutReport::default(),
    )? {
        return Ok(());
    }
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
/// changed. Returns `(page_count, changed, report)`.
pub(crate) fn write_print_appearances_to_source<S: ByteSource>(
    source: S,
    len: u64,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, bool, PrintLayoutReport)> {
    let mut pdf = SourcePdf::open_append_base(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let mut incremental = pdf
        .take_append_base()
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let page_ids = incremental.previous_document.get_pages();
    let pages = u32::try_from(page_ids.len())?;
    let mut report = PrintLayoutReport::default();
    if !materialize_auto_print_revision(&mut incremental, &pdf, &page_ids, &mut report)? {
        return Ok((pages, false, report));
    }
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
    Ok((pages, true, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form_fixture() -> (Document, ObjectId, ObjectId, ObjectId) {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let artwork = doc.add_object(Stream::new(
            dictionary! {
                "Subtype"=>"Form","BBox"=>vec![0.into(),0.into(),80.into(),20.into()]
            },
            b"1 0 0 rg 0 0 80 20 re f".to_vec(),
        ));
        let widget = doc.add_object(dictionary! {
            "Subtype"=>"Widget","FT"=>"Tx","F"=>4,"V"=>Object::string_literal("Edit"),
            "Rect"=>vec![10.into(),10.into(),90.into(),30.into()],"AP"=>dictionary!{"N"=>artwork}
        });
        let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),100.into(),100.into()],"Annots"=>vec![widget.into()]});
        doc.set_object(
            pages,
            dictionary! {"Type"=>"Pages","Count"=>1,"Kids"=>vec![page.into()]},
        );
        let form =
            doc.add_object(dictionary! {"Fields"=>vec![widget.into()],"NeedAppearances"=>true});
        let root = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages,"AcroForm"=>form});
        doc.trailer.set("Root", root);
        (doc, widget, page, form)
    }

    fn auto_copy(doc: &mut Document) -> (Option<Document>, PrintLayoutReport) {
        let mut data = Vec::new();
        doc.save_to(&mut data).unwrap();
        let mut output = data.clone();
        let (_, changed, report) =
            write_print_appearances_to_source(&data[..], data.len() as u64, |revision| {
                output.extend_from_slice(revision);
                Ok(revision.to_vec())
            })
            .unwrap();
        assert_eq!(changed, output != data);
        (
            changed.then(|| Document::load_mem(&output).unwrap()),
            report,
        )
    }

    #[test]
    fn natural_and_legacy_print_report_omissions_without_a_revision() {
        let (mut doc, widget, _, form) = form_fixture();
        doc.get_dictionary_mut(form)
            .unwrap()
            .set("XFA", Object::string_literal("packet"));
        doc.get_dictionary_mut(widget).unwrap().remove(b"AP");
        let mut data = Vec::new();
        doc.save_to(&mut data).unwrap();
        for options in [
            b"single auto".as_slice(),
            br#"{"viewMode":"single","orientation":"portrait","target":{"kind":"natural"}}"#,
        ] {
            let (_, changed, report) = print_layout_to_source(
                data.as_slice(),
                data.len() as u64,
                &[],
                options,
                |_| panic!("protected form must not be rewritten"),
                std::io::sink(),
            )
            .unwrap();
            assert!(!changed);
            let report: PrintLayoutReport = serde_json::from_slice(&report).unwrap();
            assert_eq!(report.omitted_annotation_count, 1);
        }
    }

    #[test]
    fn sparse_print_replaces_stored_art_with_the_current_stream_value() {
        let (mut doc, widget, _, _) = form_fixture();
        let value = doc.add_object(Stream::new(Dictionary::new(), b"Edit".to_vec()));
        doc.get_dictionary_mut(widget).unwrap().set("V", value);
        let mut data = Vec::new();
        doc.save_to(&mut data).unwrap();
        let mut sink = Vec::new();
        let (_, _, report) = print_layout_to_source(
            data.as_slice(),
            data.len() as u64,
            &[],
            b"facing auto",
            |_| panic!("composed pages must be written to the sink"),
            &mut sink,
        )
        .unwrap();
        let report: PrintLayoutReport = serde_json::from_slice(&report).unwrap();
        assert_eq!(report.omitted_annotation_count, 0);
        let doc = Document::load_mem(&sink).unwrap();
        assert!(doc
            .objects
            .values()
            .filter_map(|v| v.as_stream().ok())
            .any(|stream| {
                let bytes = stream
                    .decompressed_content()
                    .unwrap_or_else(|_| stream.content.clone());
                String::from_utf8_lossy(&bytes).contains("0045006400690074")
            }));
    }

    #[test]
    fn protected_forms_keep_stored_art_and_do_not_fill_missing_widgets() {
        for guard in ["signature", "XFA", "Perms"] {
            let (mut doc, widget, page, form) = form_fixture();
            match guard {
                "signature" => {
                    let sig=doc.add_object(dictionary!{"FT"=>"Sig","V"=>dictionary!{"Type"=>"Sig","Contents"=>Object::string_literal("signed")}});
                    doc.get_dictionary_mut(form)
                        .unwrap()
                        .set("Fields", vec![widget.into(), sig.into()]);
                }
                "XFA" => doc
                    .get_dictionary_mut(form)
                    .unwrap()
                    .set("XFA", Object::string_literal("packet")),
                _ => doc.catalog_mut().unwrap().set("Perms", dictionary! {}),
            }
            assert!(auto_copy(&mut doc).0.is_none(), "{guard}");
            doc.get_dictionary_mut(widget).unwrap().remove(b"AP");
            let (copy, report) = auto_copy(&mut doc);
            assert!(copy.is_none(), "{guard}");
            assert_eq!(report.omitted_annotation_count, 1);
            let report = build_print_layout(
                &mut doc,
                Some(&[1]),
                PrintViewMode::Single,
                PrintOrientation::Portrait,
            )
            .unwrap();
            assert_eq!(report.omitted_annotation_count, 1, "{guard} {page:?}");
        }
    }

    #[test]
    fn failed_reconstruction_retains_art_and_never_clears_the_form_flag() {
        for case in [
            "rich",
            "comb",
            "dangling",
            "cycle",
            "deep",
            "glyph",
            "oversized",
        ] {
            let (mut doc, id, page, _) = form_fixture();
            let mut widget = doc.get_dictionary(id).unwrap().clone();
            let mut other = widget.clone();
            other.remove(b"AP");
            let good = doc.add_object(other);
            doc.get_dictionary_mut(page)
                .unwrap()
                .set("Annots", vec![id.into(), good.into()]);
            match case {
                "rich" => {
                    widget.remove(b"V");
                    widget.set("RV", Object::string_literal("formatted"));
                }
                "comb" => {
                    widget.set("Ff", 1 << 24);
                    widget.set("MaxLen", 6);
                }
                "dangling" => widget.set("V", Object::Reference((9999, 0))),
                "cycle" => widget.set("Parent", id),
                "deep" => {
                    let mut parent = doc.add_object(dictionary! {"Ff"=>0});
                    for _ in 0..32 {
                        parent = doc.add_object(dictionary! {"Parent"=>parent});
                    }
                    widget.set("Parent", parent);
                    widget.set("Ff", 0);
                }
                "glyph" => widget.set(
                    "V",
                    Object::string_literal(vec![0xfe, 0xff, 0xdb, 0xff, 0xdf, 0xff]),
                ),
                _ => {
                    let value = doc.add_object(Object::string_literal(vec![b'a'; 65536]));
                    widget.set("FT", "Ch");
                    widget.set("Opt", vec![Object::Reference(value); 17]);
                }
            }
            let stored = widget
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap()
                .as_reference()
                .unwrap();
            doc.set_object(id, widget);
            let output = auto_copy(&mut doc).0.unwrap();
            assert_eq!(
                normal_appearance_object(&output, output.get_dictionary(id).unwrap())
                    .unwrap()
                    .as_reference()
                    .unwrap(),
                stored,
                "{case}"
            );
            assert!(acroform_need_appearances(&output), "{case}");
            assert!(output.get_dictionary(good).unwrap().has(b"AP"));
        }
    }

    #[test]
    fn passwords_never_reuse_stored_art_and_explicit_empty_values_clear_it() {
        for case in ["password", "broken", "protected", "empty"] {
            let (mut doc, id, _, form) = form_fixture();
            if case == "empty" {
                doc.get_dictionary_mut(id)
                    .unwrap()
                    .set("V", Object::string_literal(""));
            } else {
                doc.get_dictionary_mut(form)
                    .unwrap()
                    .set("NeedAppearances", false);
                doc.get_dictionary_mut(id)
                    .unwrap()
                    .set("Ff", FIELD_FLAG_PASSWORD);
                if case == "broken" {
                    doc.get_dictionary_mut(id).unwrap().set("V", 42);
                }
                if case == "protected" {
                    doc.catalog_mut().unwrap().set("Perms", dictionary! {});
                }
            }
            let (copy, report) = auto_copy(&mut doc);
            let copy = copy.unwrap();
            let widget = copy.get_dictionary(id).unwrap();
            if matches!(case, "broken" | "protected") {
                assert!(!is_printed(&copy, widget));
                assert_eq!(report.omitted_annotation_count, 1);
            } else {
                let stream = annotation_normal_appearance(&copy, widget).unwrap();
                let bytes = crate::decompressed_stream_with_limit(stream, 65536).unwrap();
                let content = String::from_utf8(bytes).unwrap();
                assert!(!content.contains("1 0 0 rg"));
                assert_eq!(content.contains("002A002A002A002A"), case == "password");
            }
        }
    }

    #[test]
    fn ordinary_pages_and_damaged_non_widget_art_pass_through_auto_unchanged() {
        let (mut doc, id, page, _) = form_fixture();
        doc.catalog_mut().unwrap().remove(b"AcroForm");
        let art = normal_appearance_object(&doc, doc.get_dictionary(id).unwrap())
            .unwrap()
            .as_reference()
            .unwrap();
        doc.get_object_mut(art)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .remove(b"BBox");
        for subtype in ["Square", "FreeText"] {
            let annotation = doc.get_dictionary_mut(id).unwrap();
            annotation.set("Subtype", subtype);
            annotation.set("Contents", Object::string_literal("keep"));
            assert!(auto_copy(&mut doc).0.is_none(), "{subtype}");
        }
        doc.get_dictionary_mut(page).unwrap().remove(b"Annots");
        assert!(auto_copy(&mut doc).0.is_none());
    }

    #[test]
    fn radio_exports_require_unique_identity_unless_in_unison() {
        for unison in [false, true] {
            let (mut doc, id, page, _) = form_fixture();
            let parent = doc.new_object_id();
            let kid = dictionary! {"Subtype"=>"Widget","Parent"=>parent,"F"=>4,"Rect"=>vec![10.into(),10.into(),90.into(),30.into()]};
            doc.set_object(id, kid.clone());
            let other = doc.add_object(kid);
            let flags = FIELD_FLAG_RADIO
                | if unison {
                    FIELD_FLAG_RADIOS_IN_UNISON
                } else {
                    0
                };
            doc.set_object(parent,dictionary!{"Kids"=>vec![id.into(),other.into()],"FT"=>"Btn","Ff"=>flags,"V"=>"Blue","Opt"=>vec![Object::string_literal("Blue");2]});
            doc.get_dictionary_mut(page)
                .unwrap()
                .set("Annots", vec![id.into(), other.into()]);
            let (output, report) = auto_copy(&mut doc);
            assert_eq!(output.is_some(), unison);
            assert_eq!(report.omitted_annotation_count, if unison { 0 } else { 2 });
        }
    }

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
                    let field = collect_inherited_widget_field(
                        &document,
                        ann,
                        Some(kid0_id),
                        page_id,
                        Some(&mut WidgetJob::default()),
                        WidgetMode::Source,
                        false,
                        None,
                    );
                    resolve_widget_state_from_ap_dict(&document, ann, &field, None)
                };
                let res1 = {
                    let ann = document.get_dictionary(kid1_id).unwrap();
                    let field = collect_inherited_widget_field(
                        &document,
                        ann,
                        Some(kid1_id),
                        page_id,
                        Some(&mut WidgetJob::default()),
                        WidgetMode::Source,
                        false,
                        None,
                    );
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

    #[test]
    fn auto_print_hydrates_widget_value_streams_fonts_and_clears_need_appearances() {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();

        // Embedded TrueType font referenced via /AcroForm /DR.
        let font_program = doc.add_object(Stream::new(
            Dictionary::new(),
            crate::text_box_font::FONTS[2].to_vec(),
        ));
        let descriptor = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "DocFormSans",
            "FontFile2" => font_program,
            "Flags" => 32,
            "FontBBox" => vec![0.into(), (-200).into(), 1000.into(), 900.into()],
            "ItalicAngle" => 0,
            "Ascent" => 900,
            "Descent" => -200,
            "CapHeight" => 700,
            "StemV" => 80,
        });
        let doc_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "DocFormSans",
            "FontDescriptor" => descriptor,
        });

        // Flate-compressed indirect stream-backed /V inherited from /Parent.
        let mut v_stream = Stream::new(
            Dictionary::new(),
            b"Streamed form value with plenty of padding for flate compression!".to_vec(),
        );
        v_stream.compress().unwrap();
        let v_stream_id = doc.add_object(v_stream);
        let parent_tx = doc.add_object(dictionary! {
            "FT" => "Tx",
            "T" => Object::string_literal("stream_tx"),
            "V" => v_stream_id,
        });
        // Broken unread base /AP (zero-area BBox) must be treated as unusable in Auto print.
        let bad_ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 0.into(), 0.into()],
            },
            b"1 0 0 rg 0 0 10 10 re f".to_vec(),
        ));
        let widget_tx = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => parent_tx,
            "Rect" => vec![10.into(), 60.into(), 220.into(), 90.into()],
            "F" => 4,
            "AP" => dictionary! { "N" => bad_ap },
        });
        // Unmaterializable printable Pushbutton prevents clearing NeedAppearances.
        let pushbutton = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Btn",
            "Ff" => FIELD_FLAG_PUSHBUTTON,
            "T" => Object::string_literal("push"),
            "Rect" => vec![10.into(), 10.into(), 60.into(), 30.into()],
            "F" => 4,
        });

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 240.into(), 110.into()],
            "Annots" => vec![widget_tx.into(), pushbutton.into()],
        });
        doc.set_object(
            pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let acroform = doc.add_object(dictionary! {
            "Fields" => vec![parent_tx.into(), pushbutton.into()],
            "NeedAppearances" => true,
            "DR" => dictionary! { "Font" => dictionary! { "DocF" => doc_font } },
            "DA" => Object::string_literal("/DocF 12 Tf 0 g"),
        });
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages,
            "AcroForm" => acroform,
        });
        doc.trailer.set("Root", catalog);

        let run_auto = |document: &mut Document| -> Vec<u8> {
            let mut base = Vec::new();
            document.save_to(&mut base).unwrap();
            let mut out = base.clone();
            let (page_count, changed, _) =
                write_print_appearances_to_source(&base[..], base.len() as u64, |rev| {
                    out.extend_from_slice(rev);
                    Ok(rev.to_vec())
                })
                .unwrap();
            assert_eq!(page_count, 1);
            assert!(changed);
            out
        };

        // 1. With an appearance-less printable Pushbutton still present, NeedAppearances stays true.
        let out_with_push = run_auto(&mut doc);
        let loaded = Document::load_mem(&out_with_push).unwrap();
        assert!(
            acroform_need_appearances(&loaded),
            "NeedAppearances must stay true while an appearance-less printable Pushbutton remains"
        );
        let ap_stream =
            annotation_normal_appearance(&loaded, loaded.get_dictionary(widget_tx).unwrap())
                .expect("stream-backed Tx with invalid BBox /AP must be synthesized");
        let content =
            String::from_utf8(crate::decompressed_stream_with_limit(ap_stream, 64 * 1024).unwrap())
                .unwrap();
        let expected_hex: String = "Streamed form value"
            .encode_utf16()
            .map(|u| format!("{u:04X}"))
            .collect();
        assert!(
            content.contains(&expected_hex),
            "Auto print must hydrate Flate stream-backed /V, got: {content}"
        );
        assert!(
            content.contains("/TextFont3"),
            "Auto print must hydrate document FontFile2 for widgets, got: {content}"
        );

        // 2. Without the Pushbutton, NeedAppearances is cleared to false on indirect /AcroForm.
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![widget_tx.into()]);
        let out_indirect = run_auto(&mut doc);
        let loaded_indirect = Document::load_mem(&out_indirect).unwrap();
        assert!(
            !acroform_need_appearances(&loaded_indirect),
            "NeedAppearances must be cleared on indirect /AcroForm when all printed widgets have /AP"
        );

        // 3. Direct inline /AcroForm inside Catalog is also cleared cleanly.
        let inline_acro = doc.get_dictionary(acroform).unwrap().clone();
        doc.get_dictionary_mut(catalog)
            .unwrap()
            .set("AcroForm", Object::Dictionary(inline_acro));
        let out_direct = run_auto(&mut doc);
        let loaded_direct = Document::load_mem(&out_direct).unwrap();
        assert!(
            !acroform_need_appearances(&loaded_direct),
            "NeedAppearances must be cleared on direct inline /AcroForm"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn composed_print_choice_and_rotated_widgets_raster_check() {
        use crate::print_layout::{print_layout_bytes, PrintOrientation, PrintViewMode};
        use evb_pdf_tile::{SinglePageSlice, TileBackground};

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));

        // Ambiguous choice with valid stored green /AP under NeedAppearances true keeps stored /AP.
        let stored_green = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 60.into(), 24.into()],
            },
            b"0 0.8 0 rg 0 0 60 24 re f".to_vec(),
        ));
        let amb_choice_keep = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Ch", "Ff" => FIELD_FLAG_COMBO,
            "T" => Object::string_literal("amb_keep"), "F" => 4,
            "Opt" => vec![
                Object::Array(vec![Object::string_literal("x"), Object::string_literal("First")]),
                Object::Array(vec![Object::string_literal("x"), Object::string_literal("Second")]),
            ],
            "V" => Object::string_literal("x"),
            "Rect" => vec![10.into(), 10.into(), 70.into(), 34.into()],
            "AP" => dictionary! { "N" => stored_green },
        });
        // Ambiguous choice WITHOUT stored /AP emits AmbiguousWidgetState omission warning.
        let amb_choice_omit = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Ch", "Ff" => FIELD_FLAG_COMBO,
            "T" => Object::string_literal("amb_omit"), "F" => 4,
            "Opt" => vec![
                Object::Array(vec![Object::string_literal("x"), Object::string_literal("First")]),
                Object::Array(vec![Object::string_literal("x"), Object::string_literal("Second")]),
            ],
            "V" => Object::string_literal("x"),
            "Rect" => vec![80.into(), 10.into(), 140.into(), 34.into()],
        });
        // Valid combo with /DV fallback (no /V) and /MK /R 90 checkbox.
        let dv_combo = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Ch", "Ff" => FIELD_FLAG_COMBO,
            "T" => Object::string_literal("dv_combo"), "F" => 4,
            "Opt" => vec![Object::Array(vec![
                Object::string_literal("k"),
                Object::string_literal("DefaultLabel"),
            ])],
            "DV" => Object::string_literal("k"),
            "Rect" => vec![10.into(), 44.into(), 140.into(), 68.into()],
        });
        let btn_r90 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Btn",
            "T" => Object::string_literal("chk90"), "V" => "Yes", "F" => 4,
            "Rect" => vec![150.into(), 10.into(), 210.into(), 70.into()],
            "MK" => dictionary! { "R" => 90, "BC" => Vec::<Object>::new() },
        });

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 841.89.into(), 595.28.into()],
            "Contents" => content,
            "Annots" => vec![
                amb_choice_keep.into(),
                amb_choice_omit.into(),
                dv_combo.into(),
                btn_r90.into(),
            ],
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "AcroForm" => dictionary! {
                "NeedAppearances" => true,
                "Fields" => vec![
                    amb_choice_keep.into(),
                    amb_choice_omit.into(),
                    dv_combo.into(),
                    btn_r90.into(),
                ],
                "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            },
        });
        doc.trailer.set("Root", catalog);

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let printed = print_layout_bytes(
            &bytes,
            None,
            PrintViewMode::Single,
            PrintOrientation::Landscape,
        )
        .unwrap();
        let report: PrintLayoutReport = serde_json::from_slice(&printed.report).unwrap();
        assert_eq!(report.omitted_annotation_count, 1);
        assert_eq!(
            report.warnings,
            vec![PrintLayoutWarning::AnnotationAppearanceOmitted {
                page_number: 1,
                annotation_index: 2,
                reason: PrintAnnotationOmissionReason::AmbiguousWidgetState,
            }]
        );

        let (width, height) = (842usize, 595usize);
        let pixels = SinglePageSlice::open(printed.data)
            .unwrap()
            .render_tile(
                width as u32,
                height as u32,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 595.28],
            )
            .and_then(evb_pdf_tile::Rendered::complete)
            .unwrap();
        let count_rect = |rect: [usize; 4], pred: fn(&[u8]) -> bool| -> usize {
            let mut n = 0;
            for y in (height - rect[3])..(height - rect[1]) {
                for x in rect[0]..rect[2] {
                    let px = &pixels[(y * width + x) * 4..(y * width + x) * 4 + 4];
                    if pred(px) {
                        n += 1;
                    }
                }
            }
            n
        };
        assert!(
            count_rect([10, 10, 70, 34], |px| px[1] > 150
                && px[0] < 60
                && px[2] < 60)
                > 500,
            "Ambiguous Choice under NeedAppearances true must fall back to valid stored green /AP"
        );
        assert!(
            count_rect([10, 44, 140, 68], |px| px[0] < 120
                && px[1] < 120
                && px[2] < 120)
                > 30,
            "Choice combo with /DV fallback must paint dark glyphs"
        );
        // Rotated 90 CCW checkmark in [150, 10, 210, 70]: bottom-left empty, top-left and bottom-right inked.
        let is_dark = |px: &[u8]| px[0] < 120 && px[1] < 120 && px[2] < 120;
        assert_eq!(count_rect([150, 10, 176, 36], is_dark), 0);
        assert!(count_rect([150, 44, 176, 70], is_dark) > 10);
        assert!(count_rect([184, 10, 210, 36], is_dark) > 10);
    }
}
