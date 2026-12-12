//! Bounded, range-backed PDF annotation metadata extraction for `IPdfPage.getAnnotations`.
//!
//! Reads annotation metadata from the requested page branch. Only a display
//! request for link captions also visits its text streams and font resources.
//! Appearance streams, embedded files and executable actions are excluded.

use super::*;
use crate::annotation_identity::format_pdfjs_annotation_ref;
use crate::annotations::pdf_string_to_text;
use crate::page_tree_ops::BoundedPdfWriter;
use crate::scan_cleanup_pdf::written_real;
use crate::text_box_appearance::parse_default_appearance_bytes;
use crate::viewer_text::{
    extract_link_captions_with_font_cache, DocumentFontCache, LinkTextTarget, MAX_LINK_TARGETS,
    MAX_OUTPUT_JSON_BYTES,
};
use serde::Serialize;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::cell::Cell;
use std::io;

const MAX_RANGE_BYTES: u64 = 1024 * 1024;
const MAX_LINK_TEXT_RANGE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PAGE_ANNOTATIONS: usize = 4_096;
const MAX_WORK_STEPS: usize = 32_768;
const MAX_STRING_BYTES: usize = 64 * 1024;
const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_DEST_NAME_BYTES: usize = 65_535;
const MAX_QUAD_POINTS_NUMBERS: usize = 4_096;
const MAX_CHOICE_OPTIONS: usize = 1_024;
const MAX_OCG_STATE_ITEMS: usize = 256;
const MAX_DASH_ARRAY_LEN: usize = 64;

const FLAG_HIDDEN: u32 = 1 << 1;
const FLAG_PRINT: u32 = 1 << 2;
const FLAG_NOROTATE: u32 = 1 << 4;
const FLAG_NOVIEW: u32 = 1 << 5;

const FIELD_FLAG_READONLY: u32 = 1 << 0;
const FIELD_FLAG_REQUIRED: u32 = 1 << 1;
const FIELD_FLAG_MULTILINE: u32 = 1 << 12;
const FIELD_FLAG_PASSWORD: u32 = 1 << 13;
const FIELD_FLAG_RADIO: u32 = 1 << 15;
const FIELD_FLAG_PUSHBUTTON: u32 = 1 << 16;
const FIELD_FLAG_COMBO: u32 = 1 << 17;
const FIELD_FLAG_MULTISELECT: u32 = 1 << 21;
const FIELD_FLAG_COMB: u32 = 1 << 24;

struct BoundedByteSource<'a, S: ByteSource + ?Sized> {
    inner: &'a S,
    bytes_read: Cell<u64>,
    limit: Cell<u64>,
    exceeded: Cell<bool>,
}

impl<'a, S: ByteSource + ?Sized> BoundedByteSource<'a, S> {
    fn new(inner: &'a S, limit: u64) -> Self {
        Self {
            inner,
            bytes_read: Cell::new(0),
            limit: Cell::new(limit),
            exceeded: Cell::new(false),
        }
    }

    fn reset_budget(&self, limit: u64) {
        self.bytes_read.set(0);
        self.limit.set(limit);
        self.exceeded.set(false);
    }

    fn clear_exceeded(&self) {
        self.exceeded.set(false);
    }

    fn charge(&self, amount: u64) -> io::Result<()> {
        let next = self.bytes_read.get().saturating_add(amount);
        if next > self.limit.get() {
            self.exceeded.set(true);
            return Err(io::Error::other("viewer annotation range budget exceeded"));
        }
        self.bytes_read.set(next);
        Ok(())
    }
}

impl<S: ByteSource + ?Sized> ByteSource for BoundedByteSource<'_, S> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.charge(buffer.len() as u64)?;
        self.inner.read_at(offset, buffer)
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl io::Write) -> io::Result<()> {
        self.charge(len)?;
        self.inner.copy_range(offset, len, output)
    }

    fn cached_prefix(&self, offset: u64, max_len: usize) -> Option<Vec<u8>> {
        let prefix = self.inner.cached_prefix(offset, max_len)?;
        self.charge(prefix.len() as u64).ok()?;
        Some(prefix)
    }

    fn with_cached_prefix<R>(
        &self,
        offset: u64,
        max_len: usize,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        self.inner.with_cached_prefix(offset, max_len, |slice| {
            self.charge(slice.len() as u64).ok().map(|()| f(slice))
        })?
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnnotationIntent {
    Display,
    Print,
    Any,
}

impl AnnotationIntent {
    fn parse(intent: &str) -> Option<Self> {
        match intent {
            "display" => Some(Self::Display),
            "print" => Some(Self::Print),
            "any" => Some(Self::Any),
            _ => None,
        }
    }

    fn includes_flags(self, flags: u32) -> bool {
        match self {
            Self::Display => (flags & (FLAG_HIDDEN | FLAG_NOVIEW)) == 0,
            Self::Print => (flags & FLAG_HIDDEN) == 0 && (flags & FLAG_PRINT) != 0,
            Self::Any => true,
        }
    }
}

pub(super) struct WorkBudget {
    pub(super) remaining: usize,
    choice_bytes: usize,
}

impl WorkBudget {
    fn new(limit: usize) -> Self {
        Self {
            remaining: limit,
            choice_bytes: MAX_RANGE_BYTES as usize,
        }
    }

    pub(super) fn for_page() -> Self {
        Self::new(MAX_WORK_STEPS)
    }

    fn choice_text(&mut self, obj: &Object) -> Option<String> {
        // Charge every use of an indirect label, even if its object is cached.
        let bytes = match obj {
            Object::Name(bytes) | Object::String(bytes, _) => bytes,
            _ => return None,
        };
        if bytes.len() > MAX_STRING_BYTES {
            return None;
        }
        self.choice_bytes = self.choice_bytes.checked_sub(bytes.len())?;
        match obj {
            Object::Name(_) => std::str::from_utf8(bytes).ok().map(str::to_owned),
            _ => pdf_string_to_text(obj),
        }
    }

    fn take(&mut self, cost: usize) -> bool {
        match self.remaining.checked_sub(cost) {
            Some(next) => {
                self.remaining = next;
                true
            }
            None => {
                self.remaining = 0;
                false
            }
        }
    }
}

enum Step<T> {
    Ok(T),
    Unsupported,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ViewerAnnotationsResponse {
    kind: &'static str,
    annotations: Vec<ViewerAnnotation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_index: Option<usize>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum OcRef {
    Id(String),
    Inline(bool),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TextObject {
    str: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BorderStyle {
    width: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    raw_width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    style: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dash_array: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    horizontal_corner_radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vertical_corner_radius: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OcgStateAction {
    state: Vec<String>,
    #[serde(rename = "preserveRB", skip_serializing_if = "Option::is_none")]
    preserve_rb: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileInfo {
    filename: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChoiceOption {
    export_value: String,
    display_value: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DefaultAppearanceData {
    #[serde(skip_serializing_if = "Option::is_none")]
    font_size: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    font_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    font_color: Option<[u8; 3]>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum FieldValue {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ViewerAnnotation {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    annotation_type: Option<u8>,
    subtype: String,
    has_appearance: bool,
    has_own_canvas: bool,
    annotation_flags: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    rect: Option<[f64; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quad_points: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rotation: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    no_rotate: Option<bool>,
    #[serde(rename = "noHTML", skip_serializing_if = "Option::is_none")]
    no_html: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hidden: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    oc: Option<OcRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<[u8; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    background_color: Option<[u8; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    border_color: Option<[u8; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    border_style: Option<BorderStyle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contents_obj: Option<TextObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title_obj: Option<TextObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overlaid_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overlaid_text_clipped: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked_url_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_window: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dest: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<String>,
    #[serde(rename = "setOCGState", skip_serializing_if = "Option::is_none")]
    set_ocg_state: Option<OcgStateAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<FileInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    field_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    field_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    field_value: Option<FieldValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_field_value: Option<FieldValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alternative_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    field_flags: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    read_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    multi_line: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comb: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_len: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_alignment: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    push_button: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    check_box: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    radio_button: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    button_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    export_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    combo: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    multi_select: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<Vec<ChoiceOption>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_appearance_data: Option<DefaultAppearanceData>,
}

const UNSUPPORTED_BYTES: &[u8] = br#"{"kind":"unsupported"}"#;
const EMPTY_ANNOTATIONS_BYTES: &[u8] = br#"{"kind":"annotations","annotations":[]}"#;

fn framed_static(prefix_len: usize, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix_len + payload.len());
    out.resize(prefix_len, 0);
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
pub(super) fn read_annotations<S: crate::ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    intent: &str,
    include_link_text: bool,
    start_index: Option<usize>,
) -> crate::Result<serde_json::Value> {
    let bytes = read_annotations_with_prefix(
        source,
        len,
        page_number,
        intent,
        include_link_text,
        start_index,
        0,
        None,
    )?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn read_annotations_with_prefix<S: crate::ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    intent: &str,
    include_link_text: bool,
    start_index: Option<usize>,
    prefix_len: usize,
    doc_font_cache: Option<&mut DocumentFontCache>,
) -> crate::Result<Vec<u8>> {
    let Some(intent) = AnnotationIntent::parse(intent) else {
        return Ok(framed_static(prefix_len, UNSUPPORTED_BYTES));
    };
    let bounded = BoundedByteSource::new(&source, MAX_RANGE_BYTES);
    match read_annotations_inner_bytes(
        &bounded,
        len,
        page_number,
        intent,
        include_link_text,
        start_index,
        MAX_LINK_TEXT_RANGE_BYTES,
        prefix_len,
        None,
        doc_font_cache,
    ) {
        Ok(bytes) => Ok(bytes),
        Err(_) if bounded.exceeded.get() => Ok(framed_static(prefix_len, UNSUPPORTED_BYTES)),
        Err(error) => Err(error),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn read_annotations_with_session<S: crate::ByteSource>(
    source: &S,
    len: u64,
    page_number: u32,
    intent: &str,
    include_link_text: bool,
    start_index: Option<usize>,
    prefix_len: usize,
    base: u64,
    version: &str,
    index: &XrefIndex,
    object_streams: &mut ObjectStreamCache,
    doc_font_cache: &mut DocumentFontCache,
) -> crate::Result<Vec<u8>> {
    let Some(intent) = AnnotationIntent::parse(intent) else {
        return Ok(framed_static(prefix_len, UNSUPPORTED_BYTES));
    };
    let bounded = BoundedByteSource::new(source, MAX_RANGE_BYTES);
    match read_annotations_inner_bytes(
        &bounded,
        len,
        page_number,
        intent,
        include_link_text,
        start_index,
        MAX_LINK_TEXT_RANGE_BYTES,
        prefix_len,
        Some((base, version, index, object_streams)),
        Some(doc_font_cache),
    ) {
        Ok(bytes) => Ok(bytes),
        Err(_) if bounded.exceeded.get() => Ok(framed_static(prefix_len, UNSUPPORTED_BYTES)),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
fn read_annotations_inner<S: ByteSource + ?Sized>(
    source: &BoundedByteSource<'_, S>,
    len: u64,
    page_number: u32,
    intent: AnnotationIntent,
    include_link_text: bool,
    start_index: Option<usize>,
    link_text_range_budget: u64,
) -> Result<Value> {
    let bytes = read_annotations_inner_bytes(
        source,
        len,
        page_number,
        intent,
        include_link_text,
        start_index,
        link_text_range_budget,
        0,
        None,
        None,
    )?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[allow(clippy::too_many_arguments)]
fn read_annotations_inner_bytes<S: ByteSource + ?Sized>(
    source: &BoundedByteSource<'_, S>,
    len: u64,
    page_number: u32,
    intent: AnnotationIntent,
    include_link_text: bool,
    start_index: Option<usize>,
    link_text_range_budget: u64,
    prefix_len: usize,
    session_ctx: Option<(u64, &str, &XrefIndex, &mut ObjectStreamCache)>,
    doc_font_cache: Option<&mut DocumentFontCache>,
) -> Result<Vec<u8>> {
    let mut annotations = Vec::new();
    let mut next_index = None;
    let resolved_page_id;
    let mut link_targets = Vec::new();
    const HEAD: &[u8] = br#"{"kind":"annotations","annotations":["#;
    // Charge exact escaped UTF-8 bytes before retaining the next item,
    // writing directly into the framed output buffer so the common non-caption
    // path serializes each annotation only once. Leave 32 bytes for `],"nextIndex":4096}`.
    let mut budget = BoundedPdfWriter::with_prefix_and_capacity(
        MAX_OUTPUT_JSON_BYTES - 32,
        prefix_len,
        HEAD.len() + 256,
    );
    let _ = io::Write::write_all(&mut budget, HEAD);

    let (link_text_parts, early_return): (Option<TargetedParts>, Option<Vec<u8>>) = {
        let owned_index;
        let owned_reader;
        let (reader_ref, index_ref, mut session_streams) = match session_ctx {
            Some((base, version, index, streams)) => {
                owned_reader = Reader {
                    bytes: source,
                    len,
                    base,
                    version: version.to_string(),
                    strict: false,
                    conformance: false,
                    track_reals: false,
                    object_headers: ObjectHeaders::Viewer,
                };
                (&owned_reader, index, Some(streams))
            }
            None => {
                let (r, idx) = viewer_index(source, len, ObjectHeaders::Viewer)?;
                owned_reader = r;
                owned_index = idx;
                (&owned_reader, &owned_index, None)
            }
        };
        let mut target = TargetedLoader::new(reader_ref, index_ref);
        if let Some(streams) = session_streams.as_deref_mut() {
            target.loader.object_streams = std::mem::take(streams);
        }
        let body = (|target: &mut TargetedLoader<'_, '_, BoundedByteSource<'_, S>>| -> Result<(bool, Option<Vec<u8>>, ObjectId)> {
            let (sparse_page_id, ancestors) = target.load_viewer_page_branch(page_number)?;

            let resolver = PageTreeResolver::new(&target.document)?;
            check_page_count_ceiling(resolver.page_count() as usize)?;
            let verified_page_id = resolver.page_id(&target.document, page_number)?;
            if verified_page_id != sparse_page_id {
                return Ok((false, Some(framed_static(prefix_len, UNSUPPORTED_BYTES)), (0, 0)));
            }

            let resolved_page_id = target.resolve_object_id(verified_page_id)?;
            let annots_raw = match target
                .document
                .get_dictionary(resolved_page_id)?
                .get(b"Annots")
                .cloned()
            {
                Ok(value) => value,
                Err(_) => {
                    return Ok((
                        false,
                        Some(framed_static(prefix_len, EMPTY_ANNOTATIONS_BYTES)),
                        resolved_page_id,
                    ));
                }
            };

            let annots_items = match target.ensure_resolved_object(annots_raw)? {
                Object::Null => {
                    return Ok((
                        false,
                        Some(framed_static(prefix_len, EMPTY_ANNOTATIONS_BYTES)),
                        resolved_page_id,
                    ));
                }
                Object::Array(items) => items,
                _ => {
                    return Ok((
                        false,
                        Some(framed_static(prefix_len, UNSUPPORTED_BYTES)),
                        resolved_page_id,
                    ))
                }
            };

            if annots_items.len() > MAX_PAGE_ANNOTATIONS
                || start_index.unwrap_or(0) > annots_items.len()
            {
                return Ok((
                    false,
                    Some(framed_static(prefix_len, UNSUPPORTED_BYTES)),
                    resolved_page_id,
                ));
            }
            if annots_items.is_empty() {
                return Ok((
                    false,
                    Some(framed_static(prefix_len, EMPTY_ANNOTATIONS_BYTES)),
                    resolved_page_id,
                ));
            }

            let mut work = WorkBudget::for_page();
            let mut uri_base_cache: Option<Option<String>> = None;
            let mut acroform_da_cache: Option<Option<DefaultAppearanceData>> = None;
            let mut seen_ids = HashSet::new();
            annotations = Vec::with_capacity(annots_items.len().min(64));

            for (entry_index, item) in annots_items
                .into_iter()
                .enumerate()
                .skip(start_index.unwrap_or(0))
            {
                if !work.take(1) {
                    return Ok((
                        false,
                        Some(framed_static(prefix_len, UNSUPPORTED_BYTES)),
                        resolved_page_id,
                    ));
                }
                let (id, dict) = match item {
                    Object::Null => continue,
                    Object::Reference(raw_id) => {
                        if raw_id.0 == 0 {
                            return Ok((
                                false,
                                Some(framed_static(prefix_len, UNSUPPORTED_BYTES)),
                                resolved_page_id,
                            ));
                        }
                        let resolved_id = match target.resolve_object_id(raw_id) {
                            Err(_)
                                if source.exceeded.get()
                                    && start_index.is_some()
                                    && !annotations.is_empty() =>
                            {
                                next_index = Some(entry_index);
                                source.clear_exceeded();
                                break;
                            }
                            result => result?,
                        };
                        if !seen_ids.insert(resolved_id) {
                            continue;
                        }
                        match target.document.objects.get(&resolved_id).cloned() {
                            Some(Object::Null) | None => continue,
                            Some(Object::Dictionary(dict)) => {
                                (format_pdfjs_annotation_ref(resolved_id), dict)
                            }
                            Some(_) => {
                                return Ok((
                                    false,
                                    Some(framed_static(prefix_len, UNSUPPORTED_BYTES)),
                                    resolved_page_id,
                                ))
                            }
                        }
                    }
                    Object::Dictionary(dict) => {
                        (format!("inline_{page_number}_{entry_index}"), dict)
                    }
                    _ => {
                        return Ok((
                            false,
                            Some(framed_static(prefix_len, UNSUPPORTED_BYTES)),
                            resolved_page_id,
                        ))
                    }
                };

                let result = extract_annotation(
                    target,
                    id,
                    &dict,
                    intent,
                    &mut work,
                    &mut uri_base_cache,
                    &mut acroform_da_cache,
                );
                if source.exceeded.get() && start_index.is_some() && !annotations.is_empty() {
                    next_index = Some(entry_index);
                    source.clear_exceeded();
                    break;
                }
                match result? {
                    Step::Ok(Some(annotation)) => {
                        let mark = budget.bytes.len();
                        if !annotations.is_empty() {
                            let _ = io::Write::write_all(&mut budget, b",");
                        }
                        let encoded = if budget.limit_exceeded {
                            Ok(())
                        } else {
                            serde_json::to_writer(&mut budget, &annotation)
                        };
                        if budget.limit_exceeded {
                            budget.bytes.truncate(mark);
                            budget.limit_exceeded = false;
                            // Never split a record, return an incomplete unpaged
                            // response or issue a cursor that makes no progress.
                            if start_index.is_none() || annotations.is_empty() {
                                return Ok((
                                    false,
                                    Some(framed_static(prefix_len, UNSUPPORTED_BYTES)),
                                    resolved_page_id,
                                ));
                            }
                            next_index = Some(entry_index);
                            break;
                        }
                        encoded?;
                        annotations.push(annotation);
                    }
                    Step::Ok(None) => {}
                    Step::Unsupported => {
                        return Ok((
                            false,
                            Some(framed_static(prefix_len, UNSUPPORTED_BYTES)),
                            resolved_page_id,
                        ))
                    }
                }
            }

            if include_link_text && intent != AnnotationIntent::Print {
                link_targets = collect_actionable_link_targets(&annotations);
            }

            let needs_link_text = if !link_targets.is_empty() && link_targets.len() <= MAX_LINK_TARGETS {
                source.reset_budget(link_text_range_budget);
                let loaded =
                    target.load_viewer_page_link_text_metadata(resolved_page_id, &ancestors);
                if loaded.is_ok() && !source.exceeded.get() {
                    true
                } else {
                    source.clear_exceeded();
                    false
                }
            } else {
                false
            };
            Ok((needs_link_text, None, resolved_page_id))
        })(&mut target);
        if let Some(streams) = session_streams {
            *streams = std::mem::take(&mut target.loader.object_streams);
        }
        let (needs_link_text, early, pid) = body?;
        resolved_page_id = pid;
        (needs_link_text.then(|| target.into_parts()), early)
    };

    if let Some(early) = early_return {
        return Ok(early);
    }

    let mut attached_captions = false;
    if let Some(parts) = link_text_parts {
        let targets: Vec<LinkTextTarget> = link_targets.iter().map(|(_, t)| t.clone()).collect();
        let pdf = SourcePdf::from_targeted_parts(parts, source, len);
        if let Some(captions) =
            extract_link_captions_with_font_cache(&pdf, resolved_page_id, &targets, doc_font_cache)
        {
            if !source.exceeded.get() {
                for ((annot_idx, _), caption) in link_targets.into_iter().zip(captions) {
                    if let Some(caption) = caption {
                        annotations[annot_idx].overlaid_text = Some(caption.text);
                        annotations[annot_idx].overlaid_text_clipped =
                            caption.clipped.then_some(true);
                        attached_captions = true;
                    }
                }
            }
        }
        source.clear_exceeded();
    }

    // Captions are optional. If captions were attached and fit in the wire
    // limit, emit that directly; otherwise reuse the already-serialized
    // non-caption buffer without a second serialization pass.
    if attached_captions {
        let payload = ViewerAnnotationsResponse {
            kind: "annotations",
            annotations,
            next_index,
        };
        let mut writer = BoundedPdfWriter::with_prefix_and_capacity(
            MAX_OUTPUT_JSON_BYTES,
            prefix_len,
            budget.bytes.len().saturating_sub(prefix_len) + 256,
        );
        let result = serde_json::to_writer(&mut writer, &payload);
        if !writer.limit_exceeded {
            result?;
            return Ok(writer.bytes);
        }
    }

    // Finish the already-serialized `budget.bytes` envelope in place.
    let mut out = budget.bytes;
    out.push(b']');
    if let Some(next) = next_index {
        let _ = io::Write::write_fmt(&mut out, format_args!(",\"nextIndex\":{next}"));
    }
    out.push(b'}');
    Ok(out)
}

fn collect_actionable_link_targets(
    annotations: &[ViewerAnnotation],
) -> Vec<(usize, LinkTextTarget)> {
    let mut out = Vec::new();
    for (idx, ann) in annotations.iter().enumerate() {
        if ann.subtype != "Link" {
            continue;
        }
        let actionable = ann.url.is_some()
            || ann.dest.is_some()
            || ann.action.is_some()
            || ann.set_ocg_state.is_some();
        if !actionable {
            continue;
        }
        if let Some(target) = build_link_text_target(ann.rect, ann.quad_points.as_deref()) {
            out.push((idx, target));
        }
    }
    out
}

fn build_link_text_target(
    rect: Option<[f64; 4]>,
    quad_points: Option<&[f64]>,
) -> Option<LinkTextTarget> {
    if let Some(points) = quad_points {
        if !points.is_empty() && points.len().is_multiple_of(8) {
            let mut quads = Vec::with_capacity(points.len() / 8);
            let mut valid = true;
            for chunk in points.chunks_exact(8) {
                let min_x = chunk[0].min(chunk[2]).min(chunk[4]).min(chunk[6]);
                let max_x = chunk[0].max(chunk[2]).max(chunk[4]).max(chunk[6]);
                let min_y = chunk[1].min(chunk[3]).min(chunk[5]).min(chunk[7]);
                let max_y = chunk[1].max(chunk[3]).max(chunk[5]).max(chunk[7]);
                if !(min_x.is_finite()
                    && min_y.is_finite()
                    && max_x.is_finite()
                    && max_y.is_finite())
                {
                    valid = false;
                    break;
                }
                if let Some(r) = rect {
                    if min_x < r[0] || max_x > r[2] || min_y < r[1] || max_y > r[3] {
                        valid = false;
                        break;
                    }
                }
                quads.push([min_x, min_y, max_x, max_y]);
            }
            if valid && !quads.is_empty() {
                let fallback_rect = rect.unwrap_or(quads[0]);
                return Some(LinkTextTarget {
                    rect: fallback_rect,
                    quads,
                });
            }
        }
    }
    let rect = rect?;
    if rect[2] > rect[0] && rect[3] > rect[1] {
        Some(LinkTextTarget {
            rect,
            quads: Vec::new(),
        })
    } else {
        None
    }
}

fn annotation_type_code(subtype: &str) -> Option<u8> {
    match subtype {
        "Text" => Some(1),
        "Link" => Some(2),
        "FreeText" => Some(3),
        "Line" => Some(4),
        "Square" => Some(5),
        "Circle" => Some(6),
        "Polygon" => Some(7),
        "PolyLine" => Some(8),
        "Highlight" => Some(9),
        "Underline" => Some(10),
        "Squiggly" => Some(11),
        "StrikeOut" => Some(12),
        "Stamp" => Some(13),
        "Caret" => Some(14),
        "Ink" => Some(15),
        "Popup" => Some(16),
        "FileAttachment" => Some(17),
        "Widget" => Some(20),
        _ => None,
    }
}

fn is_non_html_subtype(subtype: &str) -> bool {
    matches!(
        subtype,
        "Sound" | "Movie" | "Screen" | "PrinterMark" | "TrapNet" | "Watermark" | "3D" | "RichMedia"
    )
}

#[allow(clippy::too_many_arguments)]
fn extract_annotation<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    id: String,
    dict: &Dictionary,
    intent: AnnotationIntent,
    work: &mut WorkBudget,
    uri_base_cache: &mut Option<Option<String>>,
    acroform_da_cache: &mut Option<Option<DefaultAppearanceData>>,
) -> Result<Step<Option<ViewerAnnotation>>> {
    let subtype = match read_name_entry(target, dict, b"Subtype", work)? {
        Step::Ok(Some(name)) if !name.is_empty() => name,
        _ => return Ok(Step::Unsupported),
    };

    let flags = match read_u32_entry(target, dict, b"F", work)? {
        Step::Ok(Some(value)) => value,
        Step::Ok(None) => 0,
        Step::Unsupported => return Ok(Step::Unsupported),
    };

    if !intent.includes_flags(flags) {
        return Ok(Step::Ok(None));
    }

    let rect = match read_rect_entry(target, dict, work)? {
        Step::Ok(value) => value,
        Step::Unsupported => return Ok(Step::Unsupported),
    };

    let quad_points = match read_quad_points_entry(target, dict, work)? {
        Step::Ok(value) => value,
        Step::Unsupported => return Ok(Step::Unsupported),
    };

    let annotation_type = annotation_type_code(&subtype);
    let is_widget = subtype == "Widget";
    let is_link = subtype == "Link";
    let is_file_attachment = subtype == "FileAttachment";

    let oc = match dict.get(b"OC") {
        Ok(Object::Null) | Err(_) => None,
        Ok(Object::Reference(oc_id)) if oc_id.0 > 0 => {
            Some(OcRef::Id(format_pdfjs_annotation_ref(*oc_id)))
        }
        Ok(_) => Some(OcRef::Inline(true)),
    };

    let color = match read_color_entry(target, dict, b"C", work)? {
        Step::Ok(value) => value,
        Step::Unsupported => return Ok(Step::Unsupported),
    };
    let mut background_color = match read_color_entry(target, dict, b"IC", work)? {
        Step::Ok(value) => value,
        Step::Unsupported => return Ok(Step::Unsupported),
    };
    let mut border_color = None;

    let border_style = match read_border_style(target, dict, work)? {
        Step::Ok(value) => value,
        Step::Unsupported => return Ok(Step::Unsupported),
    };

    let contents_obj = match read_text_object_entry(target, dict, b"Contents", work)? {
        Step::Ok(value) => value,
        Step::Unsupported => return Ok(Step::Unsupported),
    };
    let title_obj = if is_widget {
        None
    } else {
        match read_text_object_entry(target, dict, b"T", work)? {
            Step::Ok(value) => value,
            Step::Unsupported => return Ok(Step::Unsupported),
        }
    };

    let name = match read_name_entry(target, dict, b"Name", work)? {
        Step::Ok(value) => value.filter(|v| !v.is_empty()),
        Step::Unsupported => return Ok(Step::Unsupported),
    };

    let mut rotation = match read_rotation_entry(target, dict, b"Rotate", work)? {
        Step::Ok(value) => value,
        Step::Unsupported => return Ok(Step::Unsupported),
    };

    let no_rotate = if (flags & FLAG_NOROTATE) != 0 || subtype == "Text" {
        Some(true)
    } else {
        None
    };
    let no_html = is_non_html_subtype(&subtype).then_some(true);
    let hidden = ((flags & FLAG_HIDDEN) != 0).then_some(true);

    let file = if is_file_attachment {
        match read_file_attachment_info(target, dict, work)? {
            Step::Ok(value) => value,
            Step::Unsupported => return Ok(Step::Unsupported),
        }
    } else {
        None
    };

    let mut field_type = None;
    let mut field_name = None;
    let mut field_value = None;
    let mut default_field_value = None;
    let mut alternative_text = None;
    let mut field_flags = None;
    let mut read_only = None;
    let mut required = None;
    let mut multi_line = None;
    let mut password = None;
    let mut comb = None;
    let mut max_len = None;
    let mut text_alignment = None;
    let mut push_button = None;
    let mut check_box = None;
    let mut radio_button = None;
    let mut button_value = None;
    let mut export_value = None;
    let mut combo = None;
    let mut multi_select = None;
    let mut options = None;
    let mut default_appearance_data = None;

    let mut is_button_state_widget = false;
    let mut is_push_button = false;

    if is_widget {
        let Some(chain) = collect_widget_chain(target, dict, &mut work.remaining)? else {
            return Ok(Step::Unsupported);
        };

        if let Some(mk_dict) = match read_dict_entry(target, dict, b"MK", work)? {
            Step::Ok(d) => d,
            Step::Unsupported => return Ok(Step::Unsupported),
        } {
            if rotation.is_none() {
                rotation = match read_rotation_entry(target, &mk_dict, b"R", work)? {
                    Step::Ok(v) => v,
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
            }
            if border_color.is_none() {
                border_color = match read_color_entry(target, &mk_dict, b"BC", work)? {
                    Step::Ok(v) => v,
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
            }
            if background_color.is_none() {
                background_color = match read_color_entry(target, &mk_dict, b"BG", work)? {
                    Step::Ok(v) => v,
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
            }
        }

        let ft = match read_inherited_name(target, &chain, b"FT", work)? {
            Step::Ok(v) => v,
            Step::Unsupported => return Ok(Step::Unsupported),
        };
        let valid_ft = ft.filter(|v| matches!(v.as_str(), "Btn" | "Tx" | "Ch" | "Sig"));

        field_name = match build_widget_field_name(target, &chain, work)? {
            Step::Ok(v) => v,
            Step::Unsupported => return Ok(Step::Unsupported),
        };
        alternative_text = match read_inherited_string(target, &chain, b"TU", work)? {
            Step::Ok(v) => v.filter(|s| !s.is_empty()),
            Step::Unsupported => return Ok(Step::Unsupported),
        };
        let ff = match read_inherited_u32(target, &chain, b"Ff", work)? {
            Step::Ok(v) => v.unwrap_or(0),
            Step::Unsupported => return Ok(Step::Unsupported),
        };
        field_flags = Some(ff);
        if (ff & FIELD_FLAG_READONLY) != 0 {
            read_only = Some(true);
        }
        if (ff & FIELD_FLAG_REQUIRED) != 0 {
            required = Some(true);
        }

        match valid_ft.as_deref() {
            Some("Tx") => {
                if (ff & FIELD_FLAG_MULTILINE) != 0 {
                    multi_line = Some(true);
                }
                if (ff & FIELD_FLAG_PASSWORD) != 0 {
                    password = Some(true);
                }
                if (ff & FIELD_FLAG_COMB) != 0 {
                    comb = Some(true);
                }
                max_len = match read_inherited_u32(target, &chain, b"MaxLen", work)? {
                    Step::Ok(v) => v.filter(|&n| n > 0),
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
                text_alignment = match read_inherited_alignment(target, &chain, work)? {
                    Step::Ok(v) => v,
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
                field_value = match read_inherited_string(target, &chain, b"V", work)? {
                    Step::Ok(v) => v.map(FieldValue::Single),
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
                default_field_value = match read_inherited_string(target, &chain, b"DV", work)? {
                    Step::Ok(v) => v.map(FieldValue::Single),
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
            }
            Some("Btn") => {
                let push = (ff & FIELD_FLAG_PUSHBUTTON) != 0;
                let radio = !push && (ff & FIELD_FLAG_RADIO) != 0;
                let check = !push && !radio;
                is_push_button = push;
                is_button_state_widget = radio || check;
                if push {
                    push_button = Some(true);
                }
                if radio {
                    radio_button = Some(true);
                }
                if check {
                    check_box = Some(true);
                }
                let btn_val = match read_inherited_name_or_string(target, &chain, b"V", work)? {
                    Step::Ok(Some(v)) => Some(v),
                    Step::Ok(None) => match read_name_entry(target, dict, b"AS", work)? {
                        Step::Ok(v) => v,
                        Step::Unsupported => return Ok(Step::Unsupported),
                    },
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
                field_value = btn_val.map(FieldValue::Single);
            }
            Some("Ch") => {
                if (ff & FIELD_FLAG_COMBO) != 0 {
                    combo = Some(true);
                }
                if (ff & FIELD_FLAG_MULTISELECT) != 0 {
                    multi_select = Some(true);
                }
                // Choice details are optional for annotation metadata. Discard
                // an invalid array as a unit so indices cannot shift and the
                // page's links and other widgets remain available. Painting
                // instead falls back to the stored appearance for that field.
                if let Step::Ok(value) = read_inherited_choice_options(target, &chain, work)? {
                    options = value;
                }
                if let Step::Ok(value) = read_inherited_field_value(target, &chain, b"V", work)? {
                    field_value = value;
                }
                if let Step::Ok(value) = read_inherited_field_value(target, &chain, b"DV", work)? {
                    default_field_value = value;
                }
            }
            Some("Sig") => {}
            _ => {}
        }

        default_appearance_data = match read_inherited_da(target, &chain, work)? {
            Step::Ok(Some(da)) => Some(da),
            Step::Ok(None) => read_catalog_acroform_da(target, work, acroform_da_cache)?,
            Step::Unsupported => return Ok(Step::Unsupported),
        };

        field_type = valid_ft;
    }

    let (has_appearance, ap_on_state) =
        match inspect_appearance(target, dict, is_button_state_widget, work)? {
            Step::Ok(res) => res,
            Step::Unsupported => return Ok(Step::Unsupported),
        };

    if is_button_state_widget {
        let on_state = match ap_on_state {
            Some(state) => Some(state),
            None => match read_name_entry(target, dict, b"AS", work)? {
                Step::Ok(v) => v.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("off")),
                Step::Unsupported => return Ok(Step::Unsupported),
            },
        };
        if radio_button == Some(true) {
            button_value = on_state;
        } else if check_box == Some(true) {
            export_value = on_state;
        }
    }

    let mut url = None;
    let mut blocked_url_label = None;
    let mut new_window = None;
    let mut dest = None;
    let mut action = None;
    let mut set_ocg_state = None;

    if is_link || is_push_button {
        match extract_link_target(target, dict, work, uri_base_cache)? {
            Step::Ok(link_target) => {
                url = link_target.url;
                blocked_url_label = link_target.blocked_url_label;
                new_window = link_target.new_window;
                dest = link_target.dest;
                action = link_target.action;
                set_ocg_state = link_target.set_ocg_state;
            }
            Step::Unsupported => return Ok(Step::Unsupported),
        }
    }

    Ok(Step::Ok(Some(ViewerAnnotation {
        id,
        annotation_type,
        subtype,
        has_appearance,
        has_own_canvas: false,
        annotation_flags: flags,
        rect,
        quad_points,
        rotation,
        no_rotate,
        no_html,
        hidden,
        oc,
        color,
        background_color,
        border_color,
        border_style,
        contents_obj,
        title_obj,
        overlaid_text: None,
        overlaid_text_clipped: None,
        name,
        url,
        blocked_url_label,
        new_window,
        dest,
        action,
        set_ocg_state,
        file,
        field_type,
        field_name,
        field_value,
        default_field_value,
        alternative_text,
        field_flags,
        read_only,
        required,
        multi_line,
        password,
        comb,
        max_len,
        text_alignment,
        push_button,
        check_box,
        radio_button,
        button_value,
        export_value,
        combo,
        multi_select,
        options,
        default_appearance_data,
    })))
}

#[derive(Default)]
struct LinkTarget {
    url: Option<String>,
    blocked_url_label: Option<String>,
    new_window: Option<bool>,
    dest: Option<Value>,
    action: Option<String>,
    set_ocg_state: Option<OcgStateAction>,
}

fn extract_link_target<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    work: &mut WorkBudget,
    uri_base_cache: &mut Option<Option<String>>,
) -> Result<Step<LinkTarget>> {
    if let Ok(raw_action) = dict.get(b"A").cloned() {
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        match target.ensure_resolved_object(raw_action)? {
            Object::Null => {}
            Object::Dictionary(action_dict) => {
                let mut out = LinkTarget::default();
                let action_type = match read_name_entry(target, &action_dict, b"S", work)? {
                    Step::Ok(v) => v,
                    Step::Unsupported => return Ok(Step::Unsupported),
                };
                match action_type.as_deref() {
                    Some("URI") => {
                        if let Ok(raw_uri) = action_dict.get(b"URI").cloned() {
                            if !work.take(1) {
                                return Ok(Step::Unsupported);
                            }
                            if let Object::String(bytes, _) =
                                target.ensure_resolved_object(raw_uri)?
                            {
                                if bytes.len() > MAX_URL_BYTES {
                                    return Ok(Step::Ok(out));
                                }
                                let raw_str = decode_uri_bytes(&bytes);
                                let uri_base = read_catalog_uri_base(target, work, uri_base_cache)?;
                                if let Some(safe) =
                                    sanitize_safe_external_url(&raw_str, uri_base.as_deref())
                                {
                                    out.url = Some(safe);
                                    if let Ok(raw_nw) = action_dict.get(b"NewWindow").cloned() {
                                        if !work.take(1) {
                                            return Ok(Step::Unsupported);
                                        }
                                        if matches!(
                                            target.ensure_resolved_object(raw_nw)?,
                                            Object::Boolean(true)
                                        ) {
                                            out.new_window = Some(true);
                                        }
                                    }
                                } else {
                                    out.blocked_url_label = blocked_link_label(&raw_str);
                                }
                            }
                        }
                    }
                    Some("GoTo") => {
                        if let Ok(raw_d) = action_dict.get(b"D").cloned() {
                            match extract_destination(target, raw_d, work)? {
                                Step::Ok(d) => out.dest = d,
                                Step::Unsupported => return Ok(Step::Unsupported),
                            }
                        }
                    }
                    Some("Named") => {
                        if let Step::Ok(Some(named)) =
                            read_name_entry(target, &action_dict, b"N", work)?
                        {
                            if is_safe_named_action(&named) {
                                out.action = Some(named);
                            }
                        }
                    }
                    Some("SetOCGState") => {
                        match extract_set_ocg_state(target, &action_dict, work)? {
                            Step::Ok(ocg_action) => out.set_ocg_state = ocg_action,
                            Step::Unsupported => return Ok(Step::Unsupported),
                        }
                    }
                    // Unsafe or unsupported action types (/JavaScript, /Launch,
                    // /SubmitForm, /ResetForm, /GoToR, /GoToE, etc.) are
                    // intentionally neutralized so only static metadata is emitted.
                    _ => {}
                }
                return Ok(Step::Ok(out));
            }
            _ => return Ok(Step::Unsupported),
        }
    }

    if let Ok(raw_dest) = dict.get(b"Dest").cloned() {
        let mut out = LinkTarget::default();
        match extract_destination(target, raw_dest, work)? {
            Step::Ok(d) => {
                out.dest = d;
                return Ok(Step::Ok(out));
            }
            Step::Unsupported => return Ok(Step::Unsupported),
        }
    }

    Ok(Step::Ok(LinkTarget::default()))
}

fn is_safe_named_action(name: &str) -> bool {
    matches!(
        name,
        "NextPage" | "PrevPage" | "FirstPage" | "LastPage" | "GoBack" | "GoForward" | "GoToPage"
    )
}

fn extract_set_ocg_state<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    action_dict: &Dictionary,
    work: &mut WorkBudget,
) -> Result<Step<Option<OcgStateAction>>> {
    let Ok(raw_state) = action_dict.get(b"State").cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let Object::Array(items) = target.ensure_resolved_object(raw_state)? else {
        return Ok(Step::Ok(None));
    };
    if items.len() > MAX_OCG_STATE_ITEMS {
        return Ok(Step::Unsupported);
    }
    let mut state = Vec::with_capacity(items.len());
    for item in items {
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        match item {
            Object::Name(bytes) => match bytes.as_slice() {
                b"ON" => state.push("ON".to_string()),
                b"OFF" => state.push("OFF".to_string()),
                b"Toggle" => state.push("Toggle".to_string()),
                _ => {}
            },
            Object::Reference(id) if id.0 > 0 => {
                state.push(format_pdfjs_annotation_ref(id));
            }
            _ => {}
        }
    }
    if state.is_empty() {
        return Ok(Step::Ok(None));
    }
    let preserve_rb = match action_dict.get(b"PreserveRB").cloned() {
        Ok(raw) => {
            if !work.take(1) {
                return Ok(Step::Unsupported);
            }
            match target.ensure_resolved_object(raw)? {
                Object::Boolean(b) => Some(b),
                _ => None,
            }
        }
        Err(_) => None,
    };
    Ok(Step::Ok(Some(OcgStateAction { state, preserve_rb })))
}

fn extract_destination<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    raw: Object,
    work: &mut WorkBudget,
) -> Result<Step<Option<Value>>> {
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let resolved = target.ensure_resolved_object(raw)?;
    match resolved {
        Object::Null => Ok(Step::Ok(None)),
        Object::String(ref bytes, _) => {
            if bytes.len() > MAX_DEST_NAME_BYTES {
                return Ok(Step::Unsupported);
            }
            let Some(name) = pdf_string_to_text(&resolved) else {
                return Ok(Step::Ok(None));
            };
            if name.trim().is_empty() || name.len() > MAX_DEST_NAME_BYTES {
                Ok(Step::Ok(None))
            } else {
                Ok(Step::Ok(Some(Value::String(name))))
            }
        }
        Object::Name(bytes) => {
            if bytes.len() > MAX_DEST_NAME_BYTES {
                return Ok(Step::Unsupported);
            }
            let name = match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) => pdf_string_to_text(&Object::string_literal(error.into_bytes()))
                    .unwrap_or_default(),
            };
            if name.trim().is_empty() || name.len() > MAX_DEST_NAME_BYTES {
                Ok(Step::Ok(None))
            } else {
                Ok(Step::Ok(Some(Value::String(name))))
            }
        }
        Object::Array(_) => {
            let dest = target.explicit_destination(resolved)?;
            Ok(Step::Ok(dest.filter(is_valid_explicit_destination)))
        }
        Object::Dictionary(ref dict) if dict.has(b"D") => {
            let dest = target.explicit_destination(resolved)?;
            Ok(Step::Ok(dest.filter(is_valid_explicit_destination)))
        }
        _ => Ok(Step::Ok(None)),
    }
}

fn is_valid_explicit_destination(value: &Value) -> bool {
    let Some(items) = value.as_array() else {
        return false;
    };
    let Some(target) = items.first() else {
        return false;
    };
    match target {
        Value::Object(map) => {
            let num = map.get("num").and_then(Value::as_u64);
            let gen = map.get("gen").and_then(Value::as_u64);
            matches!((num, gen), (Some(n), Some(g)) if (1..=0xffff_ffff).contains(&n) && g <= 65535)
        }
        Value::Number(index) => index.as_u64().is_some_and(|n| n <= u64::from(u32::MAX - 1)),
        _ => false,
    }
}

fn read_catalog_uri_base<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    work: &mut WorkBudget,
    cache: &mut Option<Option<String>>,
) -> Result<Option<String>> {
    if let Some(cached) = cache {
        return Ok(cached.clone());
    }
    let resolved_base = (|| -> Result<Option<String>> {
        let Ok(catalog) = target.document.catalog() else {
            return Ok(None);
        };
        let Ok(raw_uri) = catalog.get(b"URI").cloned() else {
            return Ok(None);
        };
        if !work.take(1) {
            return Ok(None);
        }
        let Object::Dictionary(uri_dict) = target.ensure_resolved_object(raw_uri)? else {
            return Ok(None);
        };
        let Ok(raw_base) = uri_dict.get(b"Base").cloned() else {
            return Ok(None);
        };
        if !work.take(1) {
            return Ok(None);
        }
        let Object::String(bytes, _) = target.ensure_resolved_object(raw_base)? else {
            return Ok(None);
        };
        if bytes.len() > MAX_URL_BYTES {
            return Ok(None);
        }
        let base_str = decode_uri_bytes(&bytes);
        Ok(sanitize_http_url(&base_str))
    })()?;
    *cache = Some(resolved_base.clone());
    Ok(resolved_base)
}

fn decode_uri_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        if let Ok(s) = std::str::from_utf8(rest) {
            return s.to_string();
        }
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    pdf_string_to_text(&Object::string_literal(bytes.to_vec())).unwrap_or_default()
}

// Preserve discoverable labels for the two legacy link types the app
// declines to open. Never pass these to the shell as a navigation target.
fn blocked_link_label(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.len() > MAX_URL_BYTES || raw.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = raw.split_once(':')?;
    if scheme.eq_ignore_ascii_case("ftp") {
        let authority = rest.strip_prefix("//")?.split(['/', '?', '#']).next()?;
        if !authority.contains('@') {
            return validate_authority_url("ftp", rest);
        }
    } else if scheme.eq_ignore_ascii_case("tel") && !rest.trim().is_empty() {
        return Some(format!("tel:{rest}"));
    }
    None
}

fn sanitize_safe_external_url(raw: &str, base: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES {
        return None;
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }

    if let Some(colon_idx) = trimmed.find(':') {
        let before_colon = &trimmed[..colon_idx];
        // A scheme contains only ASCII alpha/digit/+/-/. and appears before /, ?, #.
        let looks_like_scheme = !before_colon.is_empty()
            && before_colon.as_bytes()[0].is_ascii_alphabetic()
            && before_colon
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        if looks_like_scheme {
            let scheme_lower = before_colon.to_ascii_lowercase();
            let rest = &trimmed[colon_idx + 1..];
            return match scheme_lower.as_str() {
                "http" | "https" => validate_authority_url(&scheme_lower, rest),
                "mailto" => validate_mailto_rest(rest),
                _ => None,
            };
        }
    }

    let base_url = base?;
    let resolved = resolve_relative_http_url(base_url, trimmed)?;
    sanitize_http_url(&resolved)
}

fn sanitize_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES {
        return None;
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }
    let colon_idx = trimmed.find(':')?;
    let scheme_lower = trimmed[..colon_idx].to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return None;
    }
    validate_authority_url(&scheme_lower, &trimmed[colon_idx + 1..])
}

fn validate_authority_url(scheme: &str, rest: &str) -> Option<String> {
    let after_slashes = rest.strip_prefix("//")?;
    let authority_end = after_slashes
        .find(['/', '?', '#'])
        .unwrap_or(after_slashes.len());
    let authority = &after_slashes[..authority_end];
    if authority.is_empty()
        || authority.bytes().any(|b| {
            b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'\\' | b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`'
                )
        })
    {
        return None;
    }
    let host_port = match authority.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => authority,
    };
    if host_port.is_empty() {
        return None;
    }
    if let Some(after_open) = host_port.strip_prefix('[') {
        let close_idx = after_open.find(']')?;
        let ipv6 = &after_open[..close_idx];
        if ipv6.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        let trailing = &after_open[close_idx + 1..];
        if !trailing.is_empty() {
            let port = trailing.strip_prefix(':')?;
            if !port.is_empty() && port.parse::<u16>().is_err() {
                return None;
            }
        }
    } else {
        let (host, port_opt) = match host_port.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        };
        if host.is_empty()
            || host.contains(['[', ']', ':', '%', ' ', '\t'])
            || host.bytes().any(|b| b >= 0x80)
        {
            return None;
        }
        if let Some(port) = port_opt {
            if !port.is_empty() && port.parse::<u16>().is_err() {
                return None;
            }
        }
    }
    let combined = format!("{scheme}://{after_slashes}");
    if combined.len() > MAX_URL_BYTES {
        return None;
    }
    Some(combined)
}

fn validate_mailto_rest(rest: &str) -> Option<String> {
    if rest.is_empty()
        || rest.starts_with('/')
        || rest.starts_with('\\')
        || rest.starts_with(char::is_whitespace)
    {
        return None;
    }
    let combined = format!("mailto:{rest}");
    if combined.len() > MAX_URL_BYTES {
        return None;
    }
    Some(combined)
}

fn resolve_relative_http_url(base: &str, relative: &str) -> Option<String> {
    let scheme_end = base.find("://")?;
    let scheme = &base[..scheme_end];
    let after_scheme = &base[scheme_end + 3..];
    if relative.starts_with("//") {
        return Some(format!("{scheme}:{relative}"));
    }
    let origin_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let origin = &base[..scheme_end + 3 + origin_end];
    if relative.starts_with('/') {
        return Some(format!("{origin}{relative}"));
    }
    let path_end = base.find(['?', '#']).unwrap_or(base.len());
    let base_no_query = &base[..path_end];
    if relative.starts_with('?') {
        return Some(format!("{base_no_query}{relative}"));
    }
    if relative.starts_with('#') {
        let before_frag = base.split('#').next().unwrap_or(base);
        return Some(format!("{before_frag}{relative}"));
    }
    let dir_prefix = match base_no_query[origin.len()..].rfind('/') {
        Some(idx) => &base_no_query[..origin.len() + idx + 1],
        None => origin,
    };
    if dir_prefix.ends_with('/') {
        Some(format!("{dir_prefix}{relative}"))
    } else {
        Some(format!("{dir_prefix}/{relative}"))
    }
}

/// Checks `/AP /N` without reading appearance stream binaries.
///
/// For checkbox/radio widgets (`inspect_button_states == true`), inspects keys
/// of an indirect `/AP /N` subdictionary to discover the non-`Off` state name
/// without loading the referenced appearance streams.
fn inspect_appearance<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    inspect_button_states: bool,
    work: &mut WorkBudget,
) -> Result<Step<(bool, Option<String>)>> {
    let Ok(raw_ap) = dict.get(b"AP").cloned() else {
        return Ok(Step::Ok((false, None)));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let Object::Dictionary(ap_dict) = target.ensure_resolved_object(raw_ap)? else {
        return Ok(Step::Ok((false, None)));
    };
    let Ok(normal) = ap_dict.get(b"N") else {
        return Ok(Step::Ok((false, None)));
    };
    match normal {
        Object::Null => Ok(Step::Ok((false, None))),
        Object::Stream(_) => Ok(Step::Ok((true, None))),
        Object::Dictionary(sub) => {
            let on_state = if inspect_button_states {
                first_non_off_state(sub)
            } else {
                None
            };
            Ok(Step::Ok((!sub.is_empty(), on_state)))
        }
        Object::Reference(ap_ref) => {
            if !index_has_object(target.index, *ap_ref) {
                return Ok(Step::Ok((false, None)));
            }
            if !inspect_button_states {
                return Ok(Step::Ok((true, None)));
            }
            if !work.take(1) {
                return Ok(Step::Unsupported);
            }
            match target.ensure_resolved_object(Object::Reference(*ap_ref))? {
                Object::Null => Ok(Step::Ok((false, None))),
                Object::Stream(_) => Ok(Step::Ok((true, None))),
                Object::Dictionary(sub) => {
                    Ok(Step::Ok((!sub.is_empty(), first_non_off_state(&sub))))
                }
                _ => Ok(Step::Ok((false, None))),
            }
        }
        _ => Ok(Step::Ok((false, None))),
    }
}

fn first_non_off_state(sub: &Dictionary) -> Option<String> {
    for (key, _) in sub.iter() {
        if !key.eq_ignore_ascii_case(b"Off") {
            if let Ok(name) = std::str::from_utf8(key) {
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

fn read_file_attachment_info<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    work: &mut WorkBudget,
) -> Result<Step<Option<FileInfo>>> {
    let Ok(raw_fs) = dict.get(b"FS").cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    match target.ensure_resolved_object(raw_fs)? {
        Object::String(ref bytes, _) => {
            if bytes.len() > MAX_STRING_BYTES {
                return Ok(Step::Unsupported);
            }
            let filename =
                pdf_string_to_text(&Object::String(bytes.clone(), lopdf::StringFormat::Literal))
                    .unwrap_or_default();
            Ok(Step::Ok(
                (!filename.is_empty()).then_some(FileInfo { filename }),
            ))
        }
        Object::Dictionary(fs_dict) => {
            for key in [
                b"UF".as_slice(),
                b"F".as_slice(),
                b"DOS".as_slice(),
                b"Mac".as_slice(),
                b"Unix".as_slice(),
            ] {
                match read_string_entry(target, &fs_dict, key, work)? {
                    Step::Ok(Some(filename)) if !filename.is_empty() => {
                        return Ok(Step::Ok(Some(FileInfo { filename })));
                    }
                    Step::Ok(_) => {}
                    Step::Unsupported => return Ok(Step::Unsupported),
                }
            }
            Ok(Step::Ok(None))
        }
        _ => Ok(Step::Ok(None)),
    }
}

fn build_widget_field_name<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    work: &mut WorkBudget,
) -> Result<Step<Option<String>>> {
    let mut parts = Vec::new();
    for dict in chain.iter().rev() {
        match read_string_entry(target, dict, b"T", work)? {
            Step::Ok(Some(part)) if !part.is_empty() => parts.push(part),
            Step::Ok(_) => {}
            Step::Unsupported => return Ok(Step::Unsupported),
        }
    }
    if parts.is_empty() {
        Ok(Step::Ok(None))
    } else {
        Ok(Step::Ok(Some(parts.join("."))))
    }
}

fn read_inherited_name<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<String>>> {
    for dict in chain {
        if dict.has(key) {
            return read_name_entry(target, dict, key, work);
        }
    }
    Ok(Step::Ok(None))
}

fn read_inherited_string<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<String>>> {
    for dict in chain {
        if dict.has(key) {
            return read_string_entry(target, dict, key, work);
        }
    }
    Ok(Step::Ok(None))
}

fn read_inherited_name_or_string<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<String>>> {
    for dict in chain {
        let Ok(raw) = dict.get(key).cloned() else {
            continue;
        };
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        match target.ensure_resolved_object(raw)? {
            Object::Null => return Ok(Step::Ok(None)),
            Object::Name(bytes) => {
                if bytes.len() > MAX_STRING_BYTES {
                    return Ok(Step::Unsupported);
                }
                return Ok(Step::Ok(String::from_utf8(bytes).ok()));
            }
            obj @ Object::String(_, _) => {
                if let Object::String(ref bytes, _) = obj {
                    if bytes.len() > MAX_STRING_BYTES {
                        return Ok(Step::Unsupported);
                    }
                }
                return Ok(Step::Ok(pdf_string_to_text(&obj)));
            }
            _ => return Ok(Step::Ok(None)),
        }
    }
    Ok(Step::Ok(None))
}

fn read_inherited_field_value<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<FieldValue>>> {
    let Some(obj) = inherited_value(target, chain, key)? else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let result = match obj {
        Object::Array(items) => {
            if items.len() > MAX_CHOICE_OPTIONS || !work.take(items.len()) {
                return Ok(Step::Unsupported);
            }
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let Some(text) = work.choice_text(&target.ensure_resolved_object(item)?) else {
                    return Ok(Step::Unsupported);
                };
                values.push(text);
            }
            FieldValue::Multiple(values)
        }
        _ => {
            let Some(text) = work.choice_text(&obj) else {
                return Ok(Step::Unsupported);
            };
            FieldValue::Single(text)
        }
    };
    Ok(Step::Ok(Some(result)))
}

fn read_inherited_u32<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<u32>>> {
    for dict in chain {
        if dict.has(key) {
            return read_u32_entry(target, dict, key, work);
        }
    }
    Ok(Step::Ok(None))
}

fn read_inherited_alignment<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    work: &mut WorkBudget,
) -> Result<Step<Option<u8>>> {
    for dict in chain {
        let Ok(raw) = dict.get(b"Q").cloned() else {
            continue;
        };
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        return Ok(Step::Ok(match target.ensure_resolved_object(raw)? {
            Object::Integer(0) => Some(0),
            Object::Integer(1) => Some(1),
            Object::Integer(2) => Some(2),
            _ => None,
        }));
    }
    Ok(Step::Ok(None))
}

fn read_inherited_choice_options<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    work: &mut WorkBudget,
) -> Result<Step<Option<Vec<ChoiceOption>>>> {
    let Some(raw) = inherited_value(target, chain, b"Opt")? else {
        return Ok(Step::Ok(None));
    };
    let Object::Array(items) = raw else {
        return Ok(Step::Unsupported);
    };
    if items.len() > MAX_CHOICE_OPTIONS || !work.take(1 + items.len()) {
        return Ok(Step::Unsupported);
    }
    let mut options = Vec::with_capacity(items.len());
    for item in items {
        let resolved = target.ensure_resolved_object(item)?;
        let (export_value, display_value) = if let Object::Array(pair) = resolved {
            let Ok([export, display]) = <[Object; 2]>::try_from(pair) else {
                return Ok(Step::Unsupported);
            };
            if !work.take(2) {
                return Ok(Step::Unsupported);
            }
            let Some(export) = work.choice_text(&target.ensure_resolved_object(export)?) else {
                return Ok(Step::Unsupported);
            };
            let Some(display) = work.choice_text(&target.ensure_resolved_object(display)?) else {
                return Ok(Step::Unsupported);
            };
            (export, display)
        } else {
            let Some(text) = work.choice_text(&resolved) else {
                return Ok(Step::Unsupported);
            };
            (text.clone(), text)
        };
        options.push(ChoiceOption {
            export_value,
            display_value,
        });
    }
    Ok(Step::Ok(Some(options)))
}

#[path = "viewer_choice.rs"]
mod choice;
pub(super) use choice::project_choice;

fn read_inherited_da<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    work: &mut WorkBudget,
) -> Result<Step<Option<DefaultAppearanceData>>> {
    for dict in chain {
        let Ok(raw) = dict.get(b"DA").cloned() else {
            continue;
        };
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        if let Object::String(bytes, _) = target.ensure_resolved_object(raw)? {
            if bytes.len() > MAX_STRING_BYTES {
                return Ok(Step::Unsupported);
            }
            return Ok(Step::Ok(parse_da_metadata(&bytes)));
        }
        return Ok(Step::Ok(None));
    }
    Ok(Step::Ok(None))
}

fn read_catalog_acroform_da<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    work: &mut WorkBudget,
    cache: &mut Option<Option<DefaultAppearanceData>>,
) -> Result<Option<DefaultAppearanceData>> {
    if let Some(cached) = cache {
        return Ok(cached.as_ref().map(|da| DefaultAppearanceData {
            font_size: da.font_size,
            font_name: da.font_name.clone(),
            font_color: da.font_color,
        }));
    }
    let parsed = (|| -> Result<Option<DefaultAppearanceData>> {
        let Ok(catalog) = target.document.catalog() else {
            return Ok(None);
        };
        let Ok(raw_acroform) = catalog.get(b"AcroForm").cloned() else {
            return Ok(None);
        };
        if !work.take(1) {
            return Ok(None);
        }
        let Object::Dictionary(acroform) = target.ensure_resolved_object(raw_acroform)? else {
            return Ok(None);
        };
        let Ok(raw_da) = acroform.get(b"DA").cloned() else {
            return Ok(None);
        };
        if !work.take(1) {
            return Ok(None);
        }
        let Object::String(bytes, _) = target.ensure_resolved_object(raw_da)? else {
            return Ok(None);
        };
        if bytes.len() > MAX_STRING_BYTES {
            return Ok(None);
        }
        Ok(parse_da_metadata(&bytes))
    })()?;
    let cloned = parsed.as_ref().map(|da| DefaultAppearanceData {
        font_size: da.font_size,
        font_name: da.font_name.clone(),
        font_color: da.font_color,
    });
    *cache = Some(parsed);
    Ok(cloned)
}

fn parse_da_metadata(bytes: &[u8]) -> Option<DefaultAppearanceData> {
    let parsed = parse_default_appearance_bytes(bytes)?;
    let font_size = parsed
        .da
        .size
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(written_real);
    let font_name = parsed
        .da
        .font
        .and_then(|f| String::from_utf8(f).ok())
        .filter(|s| !s.is_empty());
    let font_color = parsed
        .da
        .fill
        .as_deref()
        .and_then(pdf_color_components_to_rgb);
    if font_size.is_none() && font_name.is_none() && font_color.is_none() {
        return None;
    }
    Some(DefaultAppearanceData {
        font_size,
        font_name,
        font_color,
    })
}

fn read_rect_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    work: &mut WorkBudget,
) -> Result<Step<Option<[f64; 4]>>> {
    let Ok(raw) = dict.get(b"Rect").cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let Object::Array(items) = target.ensure_resolved_object(raw)? else {
        return Ok(Step::Unsupported);
    };
    if items.len() != 4 {
        return Ok(Step::Unsupported);
    }
    let mut values = [0.0; 4];
    for (slot, item) in values.iter_mut().zip(items) {
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        let Some(num) = resolve_finite_number(target, item)? else {
            return Ok(Step::Unsupported);
        };
        *slot = num;
    }
    Ok(Step::Ok(Some([
        written_real(values[0].min(values[2])),
        written_real(values[1].min(values[3])),
        written_real(values[0].max(values[2])),
        written_real(values[1].max(values[3])),
    ])))
}

fn read_quad_points_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    work: &mut WorkBudget,
) -> Result<Step<Option<Vec<f64>>>> {
    let Ok(raw) = dict.get(b"QuadPoints").cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let Object::Array(items) = target.ensure_resolved_object(raw)? else {
        return Ok(Step::Ok(None));
    };
    if items.len() > MAX_QUAD_POINTS_NUMBERS {
        return Ok(Step::Unsupported);
    }
    if items.is_empty() || items.len() % 8 != 0 {
        return Ok(Step::Ok(None));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        let Some(num) = resolve_finite_number(target, item)? else {
            return Ok(Step::Ok(None));
        };
        out.push(written_real(num));
    }
    Ok(Step::Ok(Some(out)))
}

fn read_color_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<[u8; 3]>>> {
    let Ok(raw) = dict.get(key).cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let Object::Array(items) = target.ensure_resolved_object(raw)? else {
        return Ok(Step::Ok(None));
    };
    if !matches!(items.len(), 1 | 3 | 4) {
        return Ok(Step::Ok(None));
    }
    let mut components = Vec::with_capacity(items.len());
    for item in items {
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        let Some(num) = resolve_finite_number(target, item)? else {
            return Ok(Step::Ok(None));
        };
        components.push(num);
    }
    Ok(Step::Ok(pdf_color_components_to_rgb(&components)))
}

fn pdf_color_components_to_rgb(components: &[f64]) -> Option<[u8; 3]> {
    let to_byte = |v: f64| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    match components {
        [g] => {
            let v = to_byte(*g);
            Some([v, v, v])
        }
        [r, g, b] => Some([to_byte(*r), to_byte(*g), to_byte(*b)]),
        [c, m, y, k] => {
            let r = 1.0 - (c.clamp(0.0, 1.0) + k.clamp(0.0, 1.0)).min(1.0);
            let g = 1.0 - (m.clamp(0.0, 1.0) + k.clamp(0.0, 1.0)).min(1.0);
            let b = 1.0 - (y.clamp(0.0, 1.0) + k.clamp(0.0, 1.0)).min(1.0);
            Some([to_byte(r), to_byte(g), to_byte(b)])
        }
        _ => None,
    }
}

fn read_border_style<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    work: &mut WorkBudget,
) -> Result<Step<Option<BorderStyle>>> {
    let border_array = match dict.get(b"Border").cloned() {
        Ok(raw) => {
            if !work.take(1) {
                return Ok(Step::Unsupported);
            }
            match target.ensure_resolved_object(raw)? {
                Object::Array(items) if items.len() >= 3 => Some(items),
                _ => None,
            }
        }
        Err(_) => None,
    };

    let mut corner_rx = None;
    let mut corner_ry = None;
    if let Some(ref items) = border_array {
        if !work.take(2) {
            return Ok(Step::Unsupported);
        }
        corner_rx = resolve_finite_number(target, items[0].clone())?
            .filter(|&v| v >= 0.0)
            .map(written_real);
        corner_ry = resolve_finite_number(target, items[1].clone())?
            .filter(|&v| v >= 0.0)
            .map(written_real);
    }

    if let Some(bs) = match read_dict_entry(target, dict, b"BS", work)? {
        Step::Ok(v) => v,
        Step::Unsupported => return Ok(Step::Unsupported),
    } {
        let width = match bs.get(b"W").cloned() {
            Ok(raw) => {
                if !work.take(1) {
                    return Ok(Step::Unsupported);
                }
                resolve_finite_number(target, raw)?
                    .filter(|&v| v >= 0.0)
                    .map(written_real)
                    .unwrap_or(1.0)
            }
            Err(_) => 1.0,
        };
        let style = match read_name_entry(target, &bs, b"S", work)? {
            Step::Ok(Some(name)) => match name.as_str() {
                "S" => 1,
                "D" => 2,
                "B" => 3,
                "I" => 4,
                "U" => 5,
                _ => 1,
            },
            Step::Ok(None) => 1,
            Step::Unsupported => return Ok(Step::Unsupported),
        };
        let dash_array = match bs.get(b"D").cloned() {
            Ok(raw) => match read_dash_array(target, raw, work)? {
                Step::Ok(v) => v,
                Step::Unsupported => return Ok(Step::Unsupported),
            },
            Err(_) if style == 2 => Some(vec![3.0]),
            Err(_) => None,
        };
        return Ok(Step::Ok(Some(BorderStyle {
            width,
            raw_width: Some(width),
            style: Some(style),
            dash_array,
            horizontal_corner_radius: corner_rx,
            vertical_corner_radius: corner_ry,
        })));
    }

    if let Some(items) = border_array {
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        let Some(width) = resolve_finite_number(target, items[2].clone())?
            .filter(|&v| v >= 0.0)
            .map(written_real)
        else {
            return Ok(Step::Ok(None));
        };
        let dash_array = if items.len() >= 4 {
            match read_dash_array(target, items[3].clone(), work)? {
                Step::Ok(v) => v,
                Step::Unsupported => return Ok(Step::Unsupported),
            }
        } else {
            None
        };
        let style = if dash_array.as_ref().is_some_and(|d| !d.is_empty()) {
            2
        } else {
            1
        };
        return Ok(Step::Ok(Some(BorderStyle {
            width,
            raw_width: Some(width),
            style: Some(style),
            dash_array,
            horizontal_corner_radius: corner_rx,
            vertical_corner_radius: corner_ry,
        })));
    }

    Ok(Step::Ok(None))
}

fn read_dash_array<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    raw: Object,
    work: &mut WorkBudget,
) -> Result<Step<Option<Vec<f64>>>> {
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let Object::Array(items) = target.ensure_resolved_object(raw)? else {
        return Ok(Step::Ok(None));
    };
    if items.len() > MAX_DASH_ARRAY_LEN {
        return Ok(Step::Unsupported);
    }
    if items.is_empty() {
        return Ok(Step::Ok(None));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if !work.take(1) {
            return Ok(Step::Unsupported);
        }
        let Some(val) = resolve_finite_number(target, item)?.filter(|&v| v >= 0.0) else {
            return Ok(Step::Ok(None));
        };
        out.push(written_real(val));
    }
    Ok(Step::Ok(Some(out)))
}

fn read_text_object_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<TextObject>>> {
    match read_string_entry(target, dict, key, work)? {
        Step::Ok(Some(str_value)) => {
            let dir = infer_text_direction(&str_value);
            Ok(Step::Ok(Some(TextObject {
                str: str_value,
                dir: Some(dir),
            })))
        }
        Step::Ok(None) => Ok(Step::Ok(None)),
        Step::Unsupported => Ok(Step::Unsupported),
    }
}

fn infer_text_direction(text: &str) -> &'static str {
    for ch in text.chars() {
        match unicode_bidi::bidi_class(ch) {
            unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL => return "rtl",
            unicode_bidi::BidiClass::L => return "ltr",
            _ => {}
        }
    }
    "ltr"
}

fn read_dict_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<Dictionary>>> {
    let Ok(raw) = dict.get(key).cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    Ok(Step::Ok(match target.ensure_resolved_object(raw)? {
        Object::Dictionary(d) => Some(d),
        _ => None,
    }))
}

fn read_name_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<String>>> {
    let Ok(raw) = dict.get(key).cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    Ok(Step::Ok(match target.ensure_resolved_object(raw)? {
        Object::Name(bytes) => {
            if bytes.len() > MAX_STRING_BYTES {
                return Ok(Step::Unsupported);
            }
            String::from_utf8(bytes).ok()
        }
        _ => None,
    }))
}

fn read_string_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<String>>> {
    let Ok(raw) = dict.get(key).cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    let resolved = target.ensure_resolved_object(raw)?;
    if let Object::String(ref bytes, _) = resolved {
        if bytes.len() > MAX_STRING_BYTES {
            return Ok(Step::Unsupported);
        }
        return Ok(Step::Ok(pdf_string_to_text(&resolved)));
    }
    Ok(Step::Ok(None))
}

fn read_u32_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<u32>>> {
    let Ok(raw) = dict.get(key).cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    Ok(Step::Ok(match target.ensure_resolved_object(raw)? {
        Object::Integer(v) => u32::try_from(v).ok(),
        _ => None,
    }))
}

fn read_rotation_entry<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    key: &[u8],
    work: &mut WorkBudget,
) -> Result<Step<Option<u16>>> {
    let Ok(raw) = dict.get(key).cloned() else {
        return Ok(Step::Ok(None));
    };
    if !work.take(1) {
        return Ok(Step::Unsupported);
    }
    Ok(Step::Ok(match target.ensure_resolved_object(raw)? {
        Object::Integer(deg) => match deg.rem_euclid(360) {
            0 => Some(0),
            90 => Some(90),
            180 => Some(180),
            270 => Some(270),
            _ => None,
        },
        _ => None,
    }))
}

fn resolve_finite_number<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    raw: Object,
) -> Result<Option<f64>> {
    match target.ensure_resolved_object(raw)? {
        Object::Integer(n) => Ok(Some(n as f64)),
        Object::Real(n) if n.is_finite() => Ok(Some(f64::from(n))),
        _ => Ok(None),
    }
}

#[cfg(test)]
#[path = "viewer_annotations_tests.rs"]
mod tests;
