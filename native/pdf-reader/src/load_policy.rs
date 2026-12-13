use crate::decrypt::{preflight_declared_default_crypt_filters, preflight_decrypted_crypt_filters};
use crate::pdf_source::IndirectStreamEnds;
use crate::types::{
    domain_error, page_tree_damaged, PageTreeResolver, Result, PDF_REFERENCE_LIMIT,
};
#[cfg(test)]
use evb_pdf_wasm_support::bounded_io::read_file_bounded;
use evb_pdf_wasm_support::{NativeError, NativeErrorCode};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use std::collections::HashSet;
use std::error::Error;
#[cfg(test)]
use std::path::Path;

#[path = "xref_admission.rs"]
mod xref_admission;
use lopdf::{encryption::DecryptionError, DecompressError, Error as LopdfError, LoadOptions};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    Mutex,
};
pub use xref_admission::check_xref_chain;
use xref_admission::preflight_pdf_xref_chain;

pub const MAX_ENCODED_PDF_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_DECOMPRESSED_PDF_STREAM_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_PDF_OBJECTS: usize = 1_000_000;
// Compatibility byte-array loads keep this page budget; browser loads use the path budget.
const MAX_BYTE_INPUT_PDF_PAGES: usize = 100_000;
// Path-backed loads need to admit the xlarge acceptance document, but they
// still need a finite page-count guard before lopdf builds its object graph.
pub const MAX_PATH_INPUT_PDF_PAGES: usize = 200_000;
pub const MAX_PDF_STRUCTURAL_NESTING: usize = 256;
const MAX_PDF_XREF_REVISIONS: usize = 4_096;
const MAX_XREF_PROBE_BYTES: usize = 64 * 1024 * 1024;
// A revision's section is usually a few hundred bytes; a window grows only
// when its section parse runs out of input.
const FIRST_XREF_SECTION_WINDOW_BYTES: usize = 4 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PdfLoadPolicy {
    pub max_encoded_bytes: usize,
    pub max_decompressed_stream_bytes: usize,
    pub max_objects: usize,
    max_pages: Option<usize>,
    max_structural_nesting: usize,
}

const PDF_LOAD_POLICY: PdfLoadPolicy = PdfLoadPolicy {
    max_encoded_bytes: MAX_ENCODED_PDF_BYTES,
    max_decompressed_stream_bytes: MAX_DECOMPRESSED_PDF_STREAM_BYTES,
    max_objects: MAX_PDF_OBJECTS,
    max_pages: Some(MAX_BYTE_INPUT_PDF_PAGES),
    max_structural_nesting: MAX_PDF_STRUCTURAL_NESTING,
};

pub const PDF_PATH_LOAD_POLICY: PdfLoadPolicy = PdfLoadPolicy {
    max_pages: Some(MAX_PATH_INPUT_PDF_PAGES),
    ..PDF_LOAD_POLICY
};

static PDF_LOAD_GUARD: Mutex<()> = Mutex::new(());
static ACTIVE_STREAM_LIMIT: AtomicUsize = AtomicUsize::new(MAX_DECOMPRESSED_PDF_STREAM_BYTES);
static OBJECT_STREAM_LIMIT_HIT: AtomicBool = AtomicBool::new(false);

impl PdfLoadPolicy {
    /// The largest encoded file this policy's reader loads eagerly.
    pub fn max_encoded_bytes(self) -> usize {
        self.max_encoded_bytes
    }

    fn lopdf_options(self) -> LoadOptions {
        let mut options =
            LoadOptions::with_max_decompressed_size(self.max_decompressed_stream_bytes);
        options.filter = Some(admit_loaded_object);
        options
    }
}

/// lopdf sizes predictor buffers from /DecodeParms before its output limit
/// applies, with unchecked arithmetic: two PNG rows (predictors 10-15) of
/// ceil(Columns * Colors * BitsPerComponent / 8) bytes, or for TIFF predictor 2
/// a row of that width and a Colors-sample accumulator. Values are read as
/// lopdf reads them: direct integers, at least 1. A row that cannot fit
/// `max_bytes`, or whose size overflows, cannot decode within the limit.
pub fn predictor_rows_fit(
    predictor: i64,
    columns: i64,
    colors: i64,
    bits_per_component: i64,
    max_bytes: usize,
) -> bool {
    if predictor != 2 && !(10..=15).contains(&predictor) {
        return true;
    }
    let [columns, colors, bits] =
        [columns, colors, bits_per_component].map(|value| value.max(1) as u64);
    let max_bytes = max_bytes as u64;
    columns
        .checked_mul(colors)
        .and_then(|samples| samples.checked_mul(bits))
        .is_some_and(|row_bits| row_bits.div_ceil(8) <= max_bytes)
        && colors
            .checked_mul(2)
            .is_some_and(|accumulator| accumulator <= max_bytes)
}

const DECODE_PARMS_SCALAR_KEYS: [&[u8]; 5] = [
    b"Predictor",
    b"Columns",
    b"Colors",
    b"BitsPerComponent",
    b"EarlyChange",
];

fn is_predicted_filter(filter: &[u8]) -> bool {
    filter == b"FlateDecode" || filter == b"LZWDecode"
}

fn check_predictor_dict(params: &Dictionary, max_bytes: usize) -> lopdf::Result<()> {
    for key in DECODE_PARMS_SCALAR_KEYS {
        if matches!(params.get(key), Ok(Object::Reference(_))) {
            return Err(LopdfError::InvalidStream(
                "cannot resolve indirect /DecodeParms entry".to_string(),
            ));
        }
    }
    let value = |key: &[u8], default| params.get(key).and_then(Object::as_i64).unwrap_or(default);
    if predictor_rows_fit(
        value(b"Predictor", 1),
        value(b"Columns", 1),
        value(b"Colors", 1),
        value(b"BitsPerComponent", 8),
        max_bytes,
    ) {
        return Ok(());
    }
    Err(DecompressError::MemoryLimitExceeded { limit: max_bytes }.into())
}

/// Rejects a stream whose predictor rows cannot fit `max_bytes` with the
/// error lopdf gives any other oversized stream, before lopdf allocates them.
/// lopdf 0.47 applies direct and per-slot array /DecodeParms dictionaries to
/// Flate and LZW layers and silently skips indirect parameter references, so
/// unresolved indirect parameters for a declared filter are refused here.
fn check_stream_predictor(stream: &Stream, max_bytes: usize) -> lopdf::Result<()> {
    let Ok(filters) = stream.filters() else {
        return Ok(());
    };
    if filters.is_empty() {
        return Ok(());
    }
    let Ok(decode_parms) = stream.dict.get(b"DecodeParms") else {
        return Ok(());
    };
    match decode_parms {
        Object::Null => Ok(()),
        Object::Dictionary(params) => {
            if filters.iter().any(|filter| is_predicted_filter(filter)) {
                check_predictor_dict(params, max_bytes)?;
            }
            Ok(())
        }
        Object::Array(slots) => {
            for (index, slot) in slots.iter().enumerate() {
                match slot {
                    Object::Null => {}
                    Object::Dictionary(params) => {
                        if filters
                            .get(index)
                            .is_some_and(|filter| is_predicted_filter(filter))
                        {
                            check_predictor_dict(params, max_bytes)?;
                        }
                    }
                    Object::Reference(_) => {
                        if index < filters.len() {
                            return Err(LopdfError::InvalidStream(
                                "cannot resolve indirect /DecodeParms array entry".to_string(),
                            ));
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        }
        Object::Reference(_) => Err(LopdfError::InvalidStream(
            "cannot resolve indirect /DecodeParms".to_string(),
        )),
        _ => Ok(()),
    }
}

fn resolve_decode_parms_dict(
    document: &Document,
    params: &Dictionary,
) -> lopdf::Result<(Dictionary, bool)> {
    let mut changed = false;
    let mut resolved = params.clone();
    for key in DECODE_PARMS_SCALAR_KEYS {
        if let Ok(value @ Object::Reference(_)) = params.get(key) {
            let (_, dereferenced) = document.dereference(value)?;
            resolved.set(key, dereferenced.clone());
            changed = true;
        }
    }
    Ok((resolved, changed))
}

fn resolve_decode_parms_array(
    document: &Document,
    slots: &[Object],
) -> lopdf::Result<(Vec<Object>, bool)> {
    let mut changed = false;
    let mut resolved = Vec::with_capacity(slots.len());
    for slot in slots {
        match slot {
            Object::Reference(_) => {
                changed = true;
                match document.dereference(slot)?.1 {
                    Object::Null => resolved.push(Object::Null),
                    Object::Dictionary(dict) => {
                        let (dict, _) = resolve_decode_parms_dict(document, dict)?;
                        resolved.push(Object::Dictionary(dict));
                    }
                    other => {
                        return Err(LopdfError::InvalidStream(format!(
                            "indirect /DecodeParms array entry resolved to {}",
                            other.enum_variant()
                        )));
                    }
                }
            }
            Object::Dictionary(dict) => {
                let (dict, dict_changed) = resolve_decode_parms_dict(document, dict)?;
                changed |= dict_changed;
                resolved.push(Object::Dictionary(dict));
            }
            other => resolved.push(other.clone()),
        }
    }
    Ok((resolved, changed))
}

fn resolve_stream_decode_parms<'a>(
    document: &Document,
    stream: &'a Stream,
) -> lopdf::Result<std::borrow::Cow<'a, Stream>> {
    let Ok(filters) = stream.filters() else {
        return Ok(std::borrow::Cow::Borrowed(stream));
    };
    if filters.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(stream));
    }
    let Ok(decode_parms) = stream.dict.get(b"DecodeParms") else {
        return Ok(std::borrow::Cow::Borrowed(stream));
    };
    let resolved_parms = match decode_parms {
        Object::Reference(_) => match document.dereference(decode_parms)?.1 {
            Object::Null => Some(Object::Null),
            Object::Dictionary(dict) => {
                let (dict, _) = resolve_decode_parms_dict(document, dict)?;
                Some(Object::Dictionary(dict))
            }
            Object::Array(slots) => {
                let (slots, _) = resolve_decode_parms_array(document, slots)?;
                Some(Object::Array(slots))
            }
            other => {
                return Err(LopdfError::InvalidStream(format!(
                    "indirect /DecodeParms resolved to {}",
                    other.enum_variant()
                )));
            }
        },
        Object::Dictionary(dict) => {
            let (dict, changed) = resolve_decode_parms_dict(document, dict)?;
            changed.then_some(Object::Dictionary(dict))
        }
        Object::Array(slots) => {
            let (slots, changed) = resolve_decode_parms_array(document, slots)?;
            changed.then_some(Object::Array(slots))
        }
        _ => None,
    };
    match resolved_parms {
        Some(parms) => {
            let mut owned = stream.clone();
            owned.dict.set(b"DecodeParms", parms);
            Ok(std::borrow::Cow::Owned(owned))
        }
        None => Ok(std::borrow::Cow::Borrowed(stream)),
    }
}

fn decode_with_short_png_row_fallback(stream: &Stream, max_bytes: usize) -> lopdf::Result<Vec<u8>> {
    let filters = stream.filters()?;
    let decode_parms = stream.dict.get(b"DecodeParms").ok();
    let mut data = stream.content.clone();
    for (index, filter) in filters.iter().enumerate() {
        let params = match decode_parms {
            Some(Object::Array(slots)) => slots.get(index).and_then(|slot| slot.as_dict().ok()),
            Some(Object::Dictionary(dict)) => Some(dict),
            _ => None,
        };
        let png_predictor = is_predicted_filter(filter)
            .then_some(params)
            .flatten()
            .and_then(|dict| {
                let predictor = dict.get(b"Predictor").and_then(Object::as_i64).unwrap_or(1);
                (10..=15).contains(&predictor).then_some(dict)
            });
        let Some(params) = png_predictor else {
            let mut stage_dict = Dictionary::new();
            stage_dict.set("Filter", Object::Name((*filter).to_vec()));
            if let Some(params) = params {
                stage_dict.set("DecodeParms", Object::Dictionary(params.clone()));
            }
            let stage = Stream::new(stage_dict, data);
            data = stage.decompressed_content_with_limit(max_bytes)?;
            continue;
        };
        let columns = params
            .get(b"Columns")
            .and_then(Object::as_i64)
            .unwrap_or(1)
            .max(1) as usize;
        let colors = params
            .get(b"Colors")
            .and_then(Object::as_i64)
            .unwrap_or(1)
            .max(1) as usize;
        let bpc = params
            .get(b"BitsPerComponent")
            .and_then(Object::as_i64)
            .unwrap_or(8)
            .max(1) as usize;
        let bytes_per_row = columns
            .checked_mul(colors)
            .and_then(|samples| samples.checked_mul(bpc))
            .map(|bits| bits.div_ceil(8))
            .ok_or(DecompressError::MemoryLimitExceeded { limit: max_bytes })?;
        if bytes_per_row > max_bytes {
            return Err(DecompressError::MemoryLimitExceeded { limit: max_bytes }.into());
        }
        let bpp = colors.saturating_mul(bpc).div_ceil(8).max(1);
        let row_stride = bytes_per_row
            .checked_add(1)
            .ok_or(DecompressError::MemoryLimitExceeded { limit: max_bytes })?;
        let mut unpredicted_params = params.clone();
        unpredicted_params.remove(b"Predictor");
        let mut stage_dict = Dictionary::new();
        stage_dict.set("Filter", Object::Name((*filter).to_vec()));
        stage_dict.set("DecodeParms", Object::Dictionary(unpredicted_params));
        let stage = Stream::new(stage_dict, data);
        let max_rows = max_bytes / bytes_per_row;
        let raw_limit = max_rows.saturating_mul(row_stride).max(row_stride);
        let mut raw =
            stage
                .decompressed_content_with_limit(raw_limit)
                .map_err(|error| match error {
                    LopdfError::Decompress(DecompressError::MemoryLimitExceeded { .. }) => {
                        DecompressError::MemoryLimitExceeded { limit: max_bytes }.into()
                    }
                    other => other,
                })?;
        if !raw.is_empty() {
            let remainder = raw.len() % row_stride;
            if remainder != 0 {
                let pad = row_stride - remainder;
                let padded_len = raw
                    .len()
                    .checked_add(pad)
                    .ok_or(DecompressError::MemoryLimitExceeded { limit: max_bytes })?;
                if (padded_len / row_stride).saturating_mul(bytes_per_row) > max_bytes {
                    return Err(DecompressError::MemoryLimitExceeded { limit: max_bytes }.into());
                }
                raw.resize(padded_len, 0);
            }
            let decoded = lopdf::filters::png::decode_frame(&raw, bpp, bytes_per_row)
                .map_err(LopdfError::IO)?;
            if decoded.len() > max_bytes {
                return Err(DecompressError::MemoryLimitExceeded { limit: max_bytes }.into());
            }
            data = decoded;
        } else {
            data = raw;
        }
    }
    Ok(data)
}

fn has_png_predictor(stream: &Stream) -> bool {
    let Ok(filters) = stream.filters() else {
        return false;
    };
    let Ok(decode_parms) = stream.dict.get(b"DecodeParms") else {
        return false;
    };
    let dict_is_png = |dict: &Dictionary| {
        (10..=15).contains(&dict.get(b"Predictor").and_then(Object::as_i64).unwrap_or(1))
    };
    match decode_parms {
        Object::Dictionary(dict) => {
            filters.iter().any(|filter| is_predicted_filter(filter)) && dict_is_png(dict)
        }
        Object::Array(slots) => filters.iter().enumerate().any(|(index, filter)| {
            is_predicted_filter(filter)
                && slots
                    .get(index)
                    .and_then(|slot| slot.as_dict().ok())
                    .is_some_and(dict_is_png)
        }),
        _ => false,
    }
}

/// `Stream::decompressed_content_with_limit` with its predictor rows bounded too.
pub fn decompressed_stream_with_limit(stream: &Stream, max_bytes: usize) -> lopdf::Result<Vec<u8>> {
    check_stream_predictor(stream, max_bytes)?;
    match stream.decompressed_content_with_limit(max_bytes) {
        Err(LopdfError::IO(ref error))
            if error.kind() == std::io::ErrorKind::UnexpectedEof && has_png_predictor(stream) =>
        {
            decode_with_short_png_row_fallback(stream, max_bytes)
        }
        result => result,
    }
}

const MAX_STREAM_FILTER_NAME_BYTES: usize = 64;

fn resolve_filter_array(
    document: &Document,
    items: &[Object],
) -> lopdf::Result<(Vec<Object>, bool)> {
    if items.len() > Stream::MAX_FILTERS {
        return Err(LopdfError::InvalidStream(format!(
            "/Filter array has {} entries, exceeding limit {}",
            items.len(),
            Stream::MAX_FILTERS
        )));
    }
    let mut changed = false;
    let mut resolved = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Object::Reference(_) => {
                changed = true;
                match resolve_filter_object(document, item) {
                    Ok(Some(Object::Name(name))) => {
                        if name.len() > MAX_STREAM_FILTER_NAME_BYTES {
                            return Err(LopdfError::InvalidStream(
                                "indirect /Filter name exceeds length limit".into(),
                            ));
                        }
                        resolved.push(Object::Name(name.clone()));
                    }
                    Ok(Some(other)) => {
                        return Err(LopdfError::InvalidStream(format!(
                            "indirect /Filter array entry resolved to {}",
                            other.enum_variant()
                        )));
                    }
                    Ok(None) => {
                        return Err(LopdfError::InvalidStream(
                            "missing indirect /Filter array entry".into(),
                        ));
                    }
                    Err(()) => {
                        return Err(LopdfError::InvalidStream(
                            "cyclic or overly deep indirect /Filter array entry".into(),
                        ));
                    }
                }
            }
            Object::Name(name) if name.len() > MAX_STREAM_FILTER_NAME_BYTES => {
                return Err(LopdfError::InvalidStream(
                    "/Filter name exceeds length limit".into(),
                ));
            }
            other => resolved.push(other.clone()),
        }
    }
    Ok((resolved, changed))
}

fn resolve_stream_filters<'a>(
    document: &Document,
    stream: &'a Stream,
) -> lopdf::Result<std::borrow::Cow<'a, Stream>> {
    let Ok(filter_obj) = stream.dict.get(b"Filter") else {
        return Ok(std::borrow::Cow::Borrowed(stream));
    };
    enum ResolvedFilter {
        Unchanged,
        Remove,
        Replace(Object),
    }
    let action = match filter_obj {
        Object::Reference(_) => match resolve_filter_object(document, filter_obj) {
            Ok(Some(Object::Null)) => ResolvedFilter::Remove,
            Ok(Some(Object::Name(name))) => {
                if name.len() > MAX_STREAM_FILTER_NAME_BYTES {
                    return Err(LopdfError::InvalidStream(
                        "indirect /Filter name exceeds length limit".into(),
                    ));
                }
                ResolvedFilter::Replace(Object::Name(name.clone()))
            }
            Ok(Some(Object::Array(items))) => {
                let (items, _) = resolve_filter_array(document, items)?;
                ResolvedFilter::Replace(Object::Array(items))
            }
            Ok(Some(other)) => {
                return Err(LopdfError::InvalidStream(format!(
                    "indirect /Filter resolved to {}",
                    other.enum_variant()
                )));
            }
            Ok(None) => {
                return Err(LopdfError::InvalidStream(
                    "missing indirect /Filter target".into(),
                ));
            }
            Err(()) => {
                return Err(LopdfError::InvalidStream(
                    "cyclic or overly deep indirect /Filter".into(),
                ));
            }
        },
        Object::Array(items) => {
            let (items, changed) = resolve_filter_array(document, items)?;
            if changed {
                ResolvedFilter::Replace(Object::Array(items))
            } else {
                ResolvedFilter::Unchanged
            }
        }
        _ => ResolvedFilter::Unchanged,
    };
    match action {
        ResolvedFilter::Unchanged => Ok(std::borrow::Cow::Borrowed(stream)),
        ResolvedFilter::Remove => {
            let mut owned = stream.clone();
            owned.dict.remove(b"Filter");
            Ok(std::borrow::Cow::Owned(owned))
        }
        ResolvedFilter::Replace(filter) => {
            let mut owned = stream.clone();
            owned.dict.set(b"Filter", filter);
            Ok(std::borrow::Cow::Owned(owned))
        }
    }
}

/// [`decompressed_stream_with_limit`] with bounded resolution of indirect
/// `/Filter` and `/DecodeParms` objects against `document`.
pub fn decompressed_stream_with_limit_in_document(
    document: &Document,
    stream: &Stream,
    max_bytes: usize,
) -> lopdf::Result<Vec<u8>> {
    let with_filters = resolve_stream_filters(document, stream)?;
    let resolved = resolve_stream_decode_parms(document, &with_filters)?;
    decompressed_stream_with_limit(&resolved, max_bytes)
}

/// `Stream::get_plain_content_with_limit` with its predictor rows bounded too.
pub fn plain_stream_with_limit(stream: &Stream, max_bytes: usize) -> lopdf::Result<Vec<u8>> {
    check_stream_predictor(stream, max_bytes)?;
    match stream.get_plain_content_with_limit(max_bytes) {
        Err(LopdfError::IO(ref error))
            if error.kind() == std::io::ErrorKind::UnexpectedEof && has_png_predictor(stream) =>
        {
            decode_with_short_png_row_fallback(stream, max_bytes)
        }
        result => result,
    }
}

/// `Document::get_page_content_with_limit` decoding each content stream through
/// [`decompressed_stream_with_limit_in_document`]: the remaining budget per
/// stream, propagating declared-filter decode errors instead of falling back to
/// raw encoded bytes, and one newline after each stream.
pub fn page_content_with_limit(
    document: &Document,
    page_id: ObjectId,
    max_bytes: usize,
) -> lopdf::Result<Vec<u8>> {
    page_content_read_with_limit(document, page_id, max_bytes, |_, stream, _| {
        Ok(std::borrow::Cow::Borrowed(stream))
    })
}

/// [`page_content_with_limit`] taking each content stream with its encoded
/// bytes from `read(id, stream, max_bytes)`, which may read them from a source
/// that holds them, at most the page's whole budget of them.
pub fn page_content_read_with_limit<'d>(
    document: &'d Document,
    page_id: ObjectId,
    max_bytes: usize,
    read: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> lopdf::Result<Vec<u8>> {
    let mut content = Vec::new();
    for object_id in document.get_page_contents(page_id) {
        let Ok(stream) = document.get_object(object_id).and_then(Object::as_stream) else {
            continue;
        };
        let remaining = max_bytes.saturating_sub(content.len());
        // The encoded bytes may exceed what decoding has left, as a small
        // Flate stream's overhead does; only the decoded output must fit.
        let stream = read(object_id, stream, max_bytes)?;
        match decompressed_stream_with_limit_in_document(document, &stream, remaining) {
            Ok(data) => content.extend_from_slice(&data),
            Err(LopdfError::Decompress(DecompressError::MemoryLimitExceeded { .. })) => {
                return Err(DecompressError::MemoryLimitExceeded { limit: max_bytes }.into());
            }
            Err(error) => {
                let has_declared_filter = stream
                    .dict
                    .get(b"Filter")
                    .ok()
                    .is_some_and(|filter| !matches!(filter, Object::Null));
                if has_declared_filter {
                    return Err(error);
                }
                if stream.content.len() > remaining {
                    return Err(DecompressError::MemoryLimitExceeded { limit: max_bytes }.into());
                }
                content.extend_from_slice(&stream.content);
            }
        }
        content.push(b'\n');
    }
    Ok(content)
}

fn admit_loaded_object(object_id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    if let Ok(stream) = object.as_stream() {
        let limit_exceeded = stream.dict.has_type(b"ObjStm")
            && matches!(
                decompressed_stream_with_limit(
                    stream,
                    ACTIVE_STREAM_LIMIT.load(AtomicOrdering::SeqCst),
                ),
                Err(LopdfError::Decompress(
                    DecompressError::MemoryLimitExceeded { .. }
                ))
            );
        if limit_exceeded {
            OBJECT_STREAM_LIMIT_HIT.store(true, AtomicOrdering::SeqCst);
            return None;
        }
        // Streams only reach `filter_func` as top-level indirect objects (lopdf's
        // `ObjectStream` parses direct objects only). At that call site lopdf
        // checks `.is_none()` and retains `&mut object` while discarding the
        // returned `Object`, so returning `Object::Null` skips deep-cloning every
        // stream buffer during eager load.
        return Some((object_id, Object::Null));
    }
    // Non-stream objects can arrive either as top-level indirect objects (where
    // lopdf keeps `&mut object`) or as `ObjStm` members (where lopdf keeps the
    // returned `Object`), so both must remain intact.
    Some((object_id, object.clone()))
}

#[cfg(test)]
pub fn load_pdf_path(path: &Path) -> Result<Document> {
    load_pdf_path_with_password(path, None)
}

/// Print layout keeps only the objects the selected pages reach, so a source
/// above the full-rewrite budget still fits one eager load.
pub const PRINT_LAYOUT_LOAD_POLICY: PdfLoadPolicy = PdfLoadPolicy {
    max_encoded_bytes: 768 * 1024 * 1024,
    ..PDF_PATH_LOAD_POLICY
};

#[cfg(test)]
pub fn load_print_layout_pdf_path(path: &Path) -> Result<Document> {
    let bytes = read_file_bounded(
        path,
        PRINT_LAYOUT_LOAD_POLICY.max_encoded_bytes,
        "PDF input",
    )
    .map_err(|error| Box::new(error) as Box<dyn Error>)?;
    load_pdf_bytes_with_policy(&bytes, PRINT_LAYOUT_LOAD_POLICY)
}

#[cfg(test)]
pub fn load_pdf_path_with_password(path: &Path, password: Option<&str>) -> Result<Document> {
    let bytes = read_file_bounded(path, PDF_PATH_LOAD_POLICY.max_encoded_bytes, "PDF input")
        .map_err(|error| Box::new(error) as Box<dyn Error>)?;
    load_pdf_bytes_with_policy_and_password(&bytes, PDF_PATH_LOAD_POLICY, password)
}

/// Loads a compatibility-sized raw PDF input through the standard byte-input
/// policy with an optional password, for the decrypt operation.
pub fn load_pdf_bytes_bounded(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    load_pdf_bytes_with_policy_and_password(bytes, PDF_LOAD_POLICY, password)
}

/// Policy for the eager byte-buffer WASM route, where each request supplies
/// the full PDF in one request buffer (large browser/WASM files instead stream
/// by range through `HostSource`). Admit what that buffer can carry, and the
/// pages desktop admits through its path loads.
pub const BROWSER_PDF_LOAD_POLICY: PdfLoadPolicy = PdfLoadPolicy {
    max_encoded_bytes: evb_pdf_wasm_support::wasm_request_allocation::WASM_MAX_BUFFER_BYTES,
    ..PDF_PATH_LOAD_POLICY
};

pub fn load_pdf_bytes(bytes: &[u8]) -> Result<Document> {
    load_pdf_bytes_with_policy(bytes, BROWSER_PDF_LOAD_POLICY)
}

/// Native annotation history contains a small PDF object graph without a
/// page tree. Apply the same lexer and structural admission as document loads.
pub fn preflight_pdf_object_graph(
    bytes: &[u8],
    max_bytes: usize,
    max_objects: usize,
) -> Result<()> {
    if bytes.len() > max_bytes {
        return Err(limit_error("PDF object graph exceeds its byte ceiling"));
    }
    preflight_pdf_structure(
        bytes,
        PdfLoadPolicy {
            max_encoded_bytes: max_bytes,
            max_decompressed_stream_bytes: max_bytes,
            max_objects,
            max_pages: None,
            max_structural_nesting: 64,
        },
    )
}

/// Loads raw PDF bytes with an optional decryption password for encrypted inputs.
///
/// lopdf skips `LoadOptions.filter` on the encrypted-load path (reader.rs keeps
/// the raw-object loader), so the ObjStm admission filter below does not run for
/// an encrypted input. `max_decompressed_size` still bounds every stream the
/// encrypted loader inflates, `preflight_pdf_structure` still runs before the
/// load, and `validate_loaded_document` still runs after it. Callers that admit
/// an encrypted base must therefore re-check `assert_plaintext_base` before
/// writing anything onto it.
pub fn load_pdf_bytes_with_policy_and_password(
    bytes: &[u8],
    policy: PdfLoadPolicy,
    password: Option<&str>,
) -> Result<Document> {
    if bytes.len() > policy.max_encoded_bytes {
        return Err(limit_error(format!(
            "Encoded PDF input exceeds the {}-byte admission ceiling",
            policy.max_encoded_bytes
        )));
    }
    preflight_pdf_structure(bytes, policy)?;
    let _load_guard = PDF_LOAD_GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    ACTIVE_STREAM_LIMIT.store(policy.max_decompressed_stream_bytes, AtomicOrdering::SeqCst);
    OBJECT_STREAM_LIMIT_HIT.store(false, AtomicOrdering::SeqCst);
    let mut options = policy.lopdf_options();
    options.password = password.map(str::to_string);
    let loaded = Document::load_mem_with_options(bytes, options);
    if OBJECT_STREAM_LIMIT_HIT.load(AtomicOrdering::SeqCst) {
        return Err(limit_error(format!(
            "PDF object stream exceeds the {}-byte decompression ceiling",
            policy.max_decompressed_stream_bytes
        )));
    }
    let mut document = loaded.map_err(|error| classify_lopdf_load_error(error, policy, bytes))?;
    validate_object_count(&document, policy)?;
    if document.was_encrypted() {
        preflight_declared_default_crypt_filters(&document)?;
        take_identity_crypt_streams(&mut document)?;
        preflight_decrypted_crypt_filters(bytes, &document)?;
    }
    validate_page_tree(&document, policy)?;
    Ok(document)
}

fn resolve_filter_object<'a>(
    document: &'a Document,
    mut object: &'a Object,
) -> std::result::Result<Option<&'a Object>, ()> {
    let mut seen = HashSet::new();
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Object::Reference(id) = object else {
            return Ok(Some(object));
        };
        if !seen.insert(*id) {
            return Err(());
        }
        let Some(next) = document.objects.get(id) else {
            return Ok(None);
        };
        object = next;
    }
    Err(())
}

/// Reports whether a stream whose direct `Stream::filters()` failed nonetheless
/// declares `/Crypt` through an indirect `/Filter` name, indirect array, or
/// indirect array element (or hides its filter behind a cyclic/overly deep
/// reference chain). `lopdf` does not dereference indirect `/Filter` entries
/// during decryption and instead transforms the stream with the document
/// default `/StmF`, so any such `/Crypt` override must be refused.
fn stream_has_unresolved_crypt_filter(document: &Document, stream: &Stream) -> bool {
    let Ok(filter_obj) = stream.dict.get(b"Filter") else {
        return false;
    };
    let resolved = match resolve_filter_object(document, filter_obj) {
        Ok(Some(object)) => object,
        Ok(None) => return false,
        Err(()) => return true,
    };
    match resolved {
        Object::Name(name) => name == b"Crypt",
        Object::Array(items) => {
            items
                .iter()
                .any(|item| match resolve_filter_object(document, item) {
                    Ok(Some(Object::Name(name))) => name == b"Crypt",
                    Ok(_) => false,
                    Err(()) => true,
                })
        }
        _ => false,
    }
}

/// Removes the `/Crypt` stage from streams of a decrypted document that lopdf
/// already handled accurately: streams with a direct `/DecodeParms` dictionary
/// selecting `/Identity` (or omitting `/Name`) or a filter declared in `/CF`,
/// and unencrypted `/Type /Metadata` streams under `/EncryptMetadata false`.
/// Array-form `/DecodeParms` on other streams, `/Filter /Crypt` without
/// `/DecodeParms`, and indirect `/Filter` entries resolving to `/Crypt` are
/// refused because lopdf applies the document default `/StmF` to them instead
/// of the per-stream override.
fn take_identity_crypt_streams(document: &mut Document) -> Result<()> {
    let encrypt_metadata = document
        .encryption_state
        .as_ref()
        .is_none_or(|state| state.encrypt_metadata());
    let declared_filters: HashSet<Vec<u8>> = document
        .encryption_state
        .as_ref()
        .map(|state| state.crypt_filters().keys().cloned().collect())
        .unwrap_or_default();
    let mut to_strip: Vec<(ObjectId, usize)> = Vec::new();
    for (&object_id, object) in &document.objects {
        let Ok(stream) = object.as_stream() else {
            continue;
        };
        let (index, crypt_count) = match stream.filters() {
            Ok(filters) => {
                let mut first = None;
                let mut count = 0_usize;
                for (position, filter) in filters.iter().enumerate() {
                    if *filter == b"Crypt" {
                        first.get_or_insert(position);
                        count += 1;
                    }
                }
                match first {
                    Some(position) => (position, count),
                    None => continue,
                }
            }
            Err(_) => {
                if stream_has_unresolved_crypt_filter(document, stream) {
                    return Err(domain_error(
                        NativeErrorCode::UnsupportedFilter,
                        "The encrypted PDF has streams with their own /Crypt filter, which cannot be decrypted yet",
                    ));
                }
                continue;
            }
        };
        // Parameters without a /Name select the Identity filter.
        let names_identity = |parameters: Option<&Object>| {
            parameters
                .and_then(|parameters| parameters.as_dict().ok())
                .and_then(|parameters| parameters.get(b"Name").ok())
                .is_none_or(|name| name.as_name().ok() == Some(b"Identity"))
        };
        let handled = crypt_count == 1
            && match stream.dict.get(b"DecodeParms") {
                Ok(Object::Dictionary(dict)) => match dict.get(b"Name") {
                    Err(_) => true,
                    Ok(name) => name
                        .as_name()
                        .ok()
                        .is_some_and(|name| name == b"Identity" || declared_filters.contains(name)),
                },
                parameters => {
                    let parameters = match parameters {
                        Ok(Object::Array(parameters)) => parameters.get(index),
                        _ => None,
                    };
                    names_identity(parameters)
                        && !encrypt_metadata
                        && stream.dict.get(b"Type").and_then(Object::as_name).ok()
                            == Some(b"Metadata")
                }
            };
        if !handled {
            return Err(domain_error(
                NativeErrorCode::UnsupportedFilter,
                "The encrypted PDF has streams with their own /Crypt filter, which cannot be decrypted yet",
            ));
        }
        to_strip.push((object_id, index));
    }
    for (object_id, index) in to_strip {
        let Some(Ok(stream)) = document
            .objects
            .get_mut(&object_id)
            .map(Object::as_stream_mut)
        else {
            continue;
        };
        match stream.dict.get_mut(b"Filter") {
            Ok(Object::Array(filters)) if filters.len() > 1 => {
                filters.remove(index);
                if let Ok(Object::Array(parameters)) = stream.dict.get_mut(b"DecodeParms") {
                    if index < parameters.len() {
                        parameters.remove(index);
                    }
                } else {
                    stream.dict.remove(b"DecodeParms");
                }
            }
            _ => {
                stream.dict.remove(b"Filter");
                stream.dict.remove(b"DecodeParms");
            }
        }
    }
    Ok(())
}

/// The one owner of the plaintext-base rule: a document whose base revision
/// carries encryption must be refused even when lopdf auto-decrypted it at
/// load. `Document::is_encrypted()` alone admits empty-user-password files,
/// because lopdf strips `/Encrypt` from the trailer after authenticating the
/// empty password; `was_encrypted()` catches exactly those files.
pub fn assert_plaintext_base(document: &Document, message: &str) -> Result<()> {
    if document.was_encrypted() || document.is_encrypted() {
        return Err(domain_error(
            NativeErrorCode::Encrypted,
            message.to_string(),
        ));
    }
    Ok(())
}

pub fn load_pdf_bytes_with_password(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    load_pdf_bytes_with_policy_and_password(bytes, BROWSER_PDF_LOAD_POLICY, password)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AdmissionKey {
    BitsPerComponent,
    Colors,
    Columns,
    Count,
    DecodeParms,
    First,
    Index,
    Length,
    N,
    Predictor,
    Prev,
    Size,
    Type,
    W,
    XrefStm,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AdmissionArrayKey {
    Index,
    W,
}

impl AdmissionArrayKey {
    fn from_key(key: AdmissionKey) -> Option<Self> {
        match key {
            AdmissionKey::Index => Some(Self::Index),
            AdmissionKey::W => Some(Self::W),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AdmissionDictionaryType {
    ObjectStream,
    PageTree,
    Xref,
}

#[derive(Clone, Copy, Debug)]
struct AdmissionArray {
    depth: usize,
    key: AdmissionArrayKey,
    item_count: usize,
    range_total: u64,
    pending_range_start: u64,
    largest_range_end: u64,
}

/// The predictor entries of a direct /DecodeParms dictionary.
#[derive(Clone, Copy, Default)]
struct AdmissionPredictorParms {
    predictor: Option<u64>,
    columns: Option<u64>,
    colors: Option<u64>,
    bits_per_component: Option<u64>,
}

#[derive(Default)]
struct AdmissionDictionary {
    dictionary_type: Option<AdmissionDictionaryType>,
    /// This dictionary is a direct /DecodeParms dictionary (or array slot) of its parent.
    is_decode_parms: bool,
    predictor_parms: AdmissionPredictorParms,
    decode_parms: Vec<AdmissionPredictorParms>,
    decode_parms_array_depth: Option<usize>,
    has_encrypt: bool,
    pending_key: Option<AdmissionKey>,
    count: Option<u64>,
    first: Option<u64>,
    n: Option<u64>,
    prev: Option<u64>,
    size: Option<u64>,
    xref_stm: Option<u64>,
    index_total: Option<u64>,
    length: Option<u64>,
    /// Present when `length` is the object number of an indirect `/Length`.
    length_generation: Option<u64>,
    /// A `/Length` key was met, whether or not its value parsed: the first
    /// of duplicate keys counts, as the indexed reader reads it.
    length_seen: bool,
    largest_index_end: Option<u64>,
    width_count: Option<usize>,
    largest_width: Option<u64>,
    array: Option<AdmissionArray>,
}

impl AdmissionDictionary {
    /// Reads the value that follows key `name`, unless it repeats a
    /// `/Length` already met, whose first value stands.
    fn expect_value_of(&mut self, name: &[u8]) {
        self.pending_key = match admission_key(name) {
            Some(AdmissionKey::Length) if self.length_seen => None,
            Some(AdmissionKey::Length) => {
                self.length_seen = true;
                Some(AdmissionKey::Length)
            }
            key => key,
        };
    }
}

/// How the preflight steps over the body of a top-level stream.
#[derive(Clone, Copy)]
enum StreamLength {
    Direct(usize),
    /// An indirect `/Length`, or none the body can be measured by.
    Recovered(Option<ObjectId>),
}

#[derive(Clone, Copy, Debug)]
enum AdmissionToken<'a> {
    ArrayEnd,
    ArrayStart,
    DictionaryEnd,
    DictionaryStart,
    Integer(u64),
    Keyword(&'a [u8]),
    Name(&'a [u8]),
}

thread_local! {
    // Set when a lexer or cursor asks for a byte past the end of its input. A
    // cross-reference section that failed to parse after that may only need a
    // longer window; one that failed before it is damaged.
    static INPUT_END_REACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn input_byte(bytes: &[u8], index: usize) -> Option<&u8> {
    let byte = bytes.get(index);
    if byte.is_none() {
        INPUT_END_REACHED.with(|reached| reached.set(true));
    }
    byte
}

struct AdmissionLexer<'a> {
    bytes: &'a [u8],
    cursor: usize,
}

impl<'a> AdmissionLexer<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, cursor: 0 }
    }

    fn next_token(&mut self) -> Option<AdmissionToken<'a>> {
        loop {
            self.skip_whitespace_and_comments();
            let start = self.cursor;
            let byte = *input_byte(self.bytes, start)?;
            match byte {
                b'<' if input_byte(self.bytes, start + 1) == Some(&b'<') => {
                    self.cursor += 2;
                    return Some(AdmissionToken::DictionaryStart);
                }
                b'>' if input_byte(self.bytes, start + 1) == Some(&b'>') => {
                    self.cursor += 2;
                    return Some(AdmissionToken::DictionaryEnd);
                }
                b'[' => {
                    self.cursor += 1;
                    return Some(AdmissionToken::ArrayStart);
                }
                b']' => {
                    self.cursor += 1;
                    return Some(AdmissionToken::ArrayEnd);
                }
                b'/' => {
                    self.cursor += 1;
                    let name_start = self.cursor;
                    self.skip_regular_bytes();
                    return Some(AdmissionToken::Name(&self.bytes[name_start..self.cursor]));
                }
                b'(' => {
                    self.skip_literal_string();
                }
                b'<' => {
                    self.skip_hex_string();
                }
                b'+' | b'0'..=b'9' => {
                    if let Some(integer) = self.read_unsigned_integer() {
                        return Some(AdmissionToken::Integer(integer));
                    }
                }
                b'-' => {
                    self.cursor += 1;
                    self.skip_digits();
                }
                _ if is_pdf_delimiter(byte) => {
                    self.cursor += 1;
                }
                _ => {
                    self.skip_regular_bytes();
                    let keyword = &self.bytes[start..self.cursor];
                    return Some(AdmissionToken::Keyword(keyword));
                }
            }
        }
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            while input_byte(self.bytes, self.cursor).is_some_and(|byte| is_pdf_whitespace(*byte)) {
                self.cursor += 1;
            }
            if input_byte(self.bytes, self.cursor) != Some(&b'%') {
                return;
            }
            while input_byte(self.bytes, self.cursor)
                .is_some_and(|byte| !matches!(*byte, b'\r' | b'\n'))
            {
                self.cursor += 1;
            }
        }
    }

    fn skip_regular_bytes(&mut self) {
        while input_byte(self.bytes, self.cursor)
            .is_some_and(|byte| !is_pdf_whitespace(*byte) && !is_pdf_delimiter(*byte))
        {
            self.cursor += 1;
        }
    }

    fn skip_digits(&mut self) {
        while input_byte(self.bytes, self.cursor).is_some_and(u8::is_ascii_digit) {
            self.cursor += 1;
        }
    }

    fn read_unsigned_integer(&mut self) -> Option<u64> {
        if input_byte(self.bytes, self.cursor) == Some(&b'+') {
            self.cursor += 1;
        }
        let digit_start = self.cursor;
        self.skip_digits();
        if self.cursor == digit_start {
            return None;
        }
        Some(
            self.bytes[digit_start..self.cursor]
                .iter()
                .fold(0_u64, |value, digit| {
                    value
                        .saturating_mul(10)
                        .saturating_add(u64::from(digit - b'0'))
                }),
        )
    }

    fn skip_literal_string(&mut self) {
        self.cursor += 1;
        let mut depth = 1_usize;
        while let Some(byte) = input_byte(self.bytes, self.cursor).copied() {
            self.cursor += 1;
            match byte {
                b'\\' => {
                    if input_byte(self.bytes, self.cursor).is_some() {
                        self.cursor += 1;
                    }
                }
                b'(' => depth = depth.saturating_add(1),
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn skip_hex_string(&mut self) {
        self.cursor += 1;
        while let Some(byte) = input_byte(self.bytes, self.cursor).copied() {
            self.cursor += 1;
            if byte == b'>' {
                return;
            }
        }
    }

    /// Steps over a body of `declared_length` bytes from `data`, where its
    /// stream's data starts, to the `endstream` after it.
    fn skip_stream_body(&mut self, data: usize, declared_length: usize) -> bool {
        self.cursor = data;
        let Some(stream_end) = self.cursor.checked_add(declared_length) else {
            self.cursor = self.bytes.len();
            return false;
        };
        if stream_end > self.bytes.len() {
            self.cursor = self.bytes.len();
            return false;
        }
        self.cursor = stream_end;
        self.skip_whitespace_and_comments();
        let marker_end = self.cursor.saturating_add(b"endstream".len());
        if self.bytes.get(self.cursor..marker_end) != Some(b"endstream") {
            return false;
        }
        self.cursor = marker_end;
        true
    }
}

/// Where a stream's data starts when its `stream` keyword ends at `at`:
/// after spaces and tabs, one end of line (CRLF, LF or CR), as lopdf, the
/// indexed reader and the admission scan all read it. `Err(true)` when
/// `bytes` end first, `Err(false)` when no end of line follows.
pub fn stream_data_offset(bytes: &[u8], mut at: usize) -> std::result::Result<usize, bool> {
    while matches!(bytes.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    match bytes.get(at) {
        None => Err(true),
        Some(b'\n') => Ok(at + 1),
        Some(b'\r') => match bytes.get(at + 1) {
            None => Err(true),
            Some(b'\n') => Ok(at + 2),
            Some(_) => Ok(at + 1),
        },
        Some(_) => Err(false),
    }
}

pub fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | 12 | b'\r' | b' ')
}

pub fn is_pdf_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn decoded_name_matches(mut encoded: &[u8], expected: &[u8]) -> bool {
    let mut expected_index = 0_usize;
    while !encoded.is_empty() {
        let value = if encoded.len() >= 3 && encoded[0] == b'#' {
            let Some(high) = hex_value(encoded[1]) else {
                return false;
            };
            let Some(low) = hex_value(encoded[2]) else {
                return false;
            };
            encoded = &encoded[3..];
            (high << 4) | low
        } else {
            let value = encoded[0];
            encoded = &encoded[1..];
            value
        };
        if expected.get(expected_index) != Some(&value) {
            return false;
        }
        expected_index += 1;
    }
    expected_index == expected.len()
}

fn decode_pdf_name(mut encoded: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(encoded.len());
    while !encoded.is_empty() {
        if encoded.len() >= 3 && encoded[0] == b'#' {
            if let (Some(high), Some(low)) = (hex_value(encoded[1]), hex_value(encoded[2])) {
                out.push((high << 4) | low);
                encoded = &encoded[3..];
                continue;
            }
        }
        out.push(encoded[0]);
        encoded = &encoded[1..];
    }
    out
}

/// Reads the raw `/EFF` name from the original `/Encrypt` dictionary in `bytes`
/// after lopdf has decrypted and dropped that object from `document.objects`.
pub fn read_encrypt_eff_filter(bytes: &[u8], document: &Document) -> Option<Vec<u8>> {
    let encrypt_id = document.encryption_state.as_ref()?.encrypt_object_id()?;
    let offset = match document.reference_table.get(encrypt_id.0) {
        Some(lopdf::xref::XrefEntry::Normal { offset, .. }) => *offset as usize,
        _ => return None,
    };
    let base = bytes
        .windows(5)
        .position(|window| window == b"%PDF-")
        .unwrap_or(0);
    let slice = bytes.get(base.saturating_add(offset)..)?;
    let mut lexer = AdmissionLexer::new(slice);
    loop {
        match lexer.next_token()? {
            AdmissionToken::DictionaryStart => break,
            AdmissionToken::Keyword(b"endobj") => return None,
            _ => {}
        }
    }
    let mut dict_depth = 1_usize;
    let mut array_depth = 0_usize;
    let mut expect_eff = false;
    while let Some(token) = lexer.next_token() {
        match token {
            AdmissionToken::DictionaryStart => {
                dict_depth = dict_depth.saturating_add(1);
                expect_eff = false;
            }
            AdmissionToken::DictionaryEnd => {
                dict_depth = dict_depth.saturating_sub(1);
                expect_eff = false;
                if dict_depth == 0 {
                    return None;
                }
            }
            AdmissionToken::ArrayStart => {
                array_depth = array_depth.saturating_add(1);
                expect_eff = false;
            }
            AdmissionToken::ArrayEnd => {
                array_depth = array_depth.saturating_sub(1);
                expect_eff = false;
            }
            AdmissionToken::Name(name) if dict_depth == 1 && array_depth == 0 => {
                if expect_eff {
                    return Some(decode_pdf_name(name));
                }
                expect_eff = decoded_name_matches(name, b"EFF");
            }
            AdmissionToken::Integer(obj_num)
                if dict_depth == 1 && array_depth == 0 && expect_eff =>
            {
                if let Some(generation) = lexer.next_reference_generation() {
                    if let (Ok(num), Ok(gen_num)) =
                        (u32::try_from(obj_num), u16::try_from(generation))
                    {
                        if let Ok(name) = document
                            .get_object((num, gen_num))
                            .and_then(Object::as_name)
                        {
                            return Some(name.to_vec());
                        }
                    }
                }
                expect_eff = false;
            }
            _ if dict_depth == 1 && array_depth == 0 => {
                expect_eff = false;
            }
            _ => {}
        }
    }
    None
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn admission_key(name: &[u8]) -> Option<AdmissionKey> {
    [
        (
            b"BitsPerComponent".as_slice(),
            AdmissionKey::BitsPerComponent,
        ),
        (b"Colors".as_slice(), AdmissionKey::Colors),
        (b"Columns".as_slice(), AdmissionKey::Columns),
        (b"Count".as_slice(), AdmissionKey::Count),
        (b"DecodeParms".as_slice(), AdmissionKey::DecodeParms),
        (b"First".as_slice(), AdmissionKey::First),
        (b"Index".as_slice(), AdmissionKey::Index),
        (b"Length".as_slice(), AdmissionKey::Length),
        (b"N".as_slice(), AdmissionKey::N),
        (b"Predictor".as_slice(), AdmissionKey::Predictor),
        (b"Prev".as_slice(), AdmissionKey::Prev),
        (b"Size".as_slice(), AdmissionKey::Size),
        (b"Type".as_slice(), AdmissionKey::Type),
        (b"W".as_slice(), AdmissionKey::W),
        (b"XRefStm".as_slice(), AdmissionKey::XrefStm),
    ]
    .into_iter()
    .find_map(|(expected, key)| decoded_name_matches(name, expected).then_some(key))
}

fn admission_dictionary_type(name: &[u8]) -> Option<AdmissionDictionaryType> {
    [
        (b"ObjStm".as_slice(), AdmissionDictionaryType::ObjectStream),
        (b"Pages".as_slice(), AdmissionDictionaryType::PageTree),
        (b"XRef".as_slice(), AdmissionDictionaryType::Xref),
    ]
    .into_iter()
    .find_map(|(expected, kind)| decoded_name_matches(name, expected).then_some(kind))
}

fn preflight_pdf_structure(bytes: &[u8], policy: PdfLoadPolicy) -> Result<()> {
    // The chain first: the scan reads it to resolve an indirect /Length.
    preflight_pdf_xref_chain(bytes, policy)?;
    let mut lexer = AdmissionLexer::new(bytes);
    let mut dictionaries = Vec::<AdmissionDictionary>::new();
    let mut array_depth = 0_usize;
    let mut previous_integers = [None, None];
    let mut indirect_object_count = 0_usize;
    let mut declared_object_stream_objects = 0_u64;
    // The `/Length` of the top-level dictionary just closed, which a
    // `stream` keyword after it applies to.
    let mut pending_stream = None;
    let mut stream_ends = IndirectStreamEnds::new(bytes);

    while let Some(token) = lexer.next_token() {
        match token {
            AdmissionToken::DictionaryStart => {
                pending_stream = None;
                let is_decode_parms = dictionaries.last_mut().is_some_and(|parent| {
                    parent
                        .pending_key
                        .take_if(|key| *key == AdmissionKey::DecodeParms)
                        .is_some()
                        || parent.decode_parms_array_depth == Some(array_depth)
                });
                dictionaries.push(AdmissionDictionary {
                    is_decode_parms,
                    ..AdmissionDictionary::default()
                });
                enforce_structural_nesting(dictionaries.len(), array_depth, policy)?;
                previous_integers = [None, None];
            }
            AdmissionToken::DictionaryEnd => {
                let Some(dictionary) = dictionaries.pop() else {
                    previous_integers = [None, None];
                    continue;
                };
                validate_admission_dictionary(
                    &dictionary,
                    policy,
                    &mut declared_object_stream_objects,
                )?;
                if dictionary.is_decode_parms {
                    if let Some(parent) = dictionaries.last_mut() {
                        parent.decode_parms.push(dictionary.predictor_parms);
                    }
                }
                if dictionaries.is_empty() {
                    pending_stream =
                        Some(match (dictionary.length, dictionary.length_generation) {
                            (Some(length), None) => match usize::try_from(length) {
                                Ok(length) => StreamLength::Direct(length),
                                Err(_) => StreamLength::Recovered(None),
                            },
                            (Some(number), Some(generation)) => StreamLength::Recovered(
                                u32::try_from(number)
                                    .ok()
                                    .zip(u16::try_from(generation).ok()),
                            ),
                            (None, _) => StreamLength::Recovered(None),
                        });
                }
                previous_integers = [None, None];
            }
            AdmissionToken::ArrayStart => {
                array_depth = array_depth.saturating_add(1);
                enforce_structural_nesting(dictionaries.len(), array_depth, policy)?;
                if let Some(dictionary) = dictionaries.last_mut() {
                    match dictionary.pending_key.take() {
                        Some(AdmissionKey::DecodeParms) => {
                            dictionary.decode_parms_array_depth = Some(array_depth);
                        }
                        Some(key) => {
                            if let Some(key) = AdmissionArrayKey::from_key(key) {
                                dictionary.array = Some(AdmissionArray {
                                    depth: array_depth,
                                    key,
                                    item_count: 0,
                                    range_total: 0,
                                    pending_range_start: 0,
                                    largest_range_end: 0,
                                });
                            }
                        }
                        None => {}
                    }
                }
                previous_integers = [None, None];
            }
            AdmissionToken::ArrayEnd => {
                if let Some(dictionary) = dictionaries.last_mut() {
                    if dictionary
                        .array
                        .is_some_and(|array| array.depth == array_depth)
                    {
                        let array = dictionary.array.take().unwrap();
                        match array.key {
                            AdmissionArrayKey::Index => {
                                dictionary.index_total = Some(array.range_total);
                                dictionary.largest_index_end = Some(array.largest_range_end);
                            }
                            AdmissionArrayKey::W => {
                                dictionary.width_count = Some(array.item_count);
                                dictionary.largest_width = Some(array.largest_range_end);
                            }
                        }
                    }
                    if dictionary.decode_parms_array_depth == Some(array_depth) {
                        dictionary.decode_parms_array_depth = None;
                    }
                }
                array_depth = array_depth.saturating_sub(1);
                previous_integers = [None, None];
            }
            AdmissionToken::Name(name) => {
                if let Some(dictionary) = dictionaries.last_mut() {
                    if dictionary.pending_key == Some(AdmissionKey::Type) {
                        dictionary.dictionary_type = admission_dictionary_type(name);
                        dictionary.pending_key = None;
                    } else {
                        dictionary.expect_value_of(name);
                    }
                }
                pending_stream = None;
                previous_integers = [None, None];
            }
            AdmissionToken::Integer(value) => {
                if let Some(dictionary) = dictionaries.last_mut() {
                    if dictionary
                        .array
                        .is_some_and(|array| array.depth == array_depth)
                    {
                        let array = dictionary.array.as_mut().unwrap();
                        if array.key == AdmissionArrayKey::Index {
                            if array.item_count % 2 == 0 {
                                array.pending_range_start = value;
                            } else {
                                array.range_total = array.range_total.saturating_add(value);
                                array.largest_range_end = array
                                    .largest_range_end
                                    .max(array.pending_range_start.saturating_add(value));
                            }
                        } else {
                            array.largest_range_end = array.largest_range_end.max(value);
                        }
                        array.item_count += 1;
                    } else if let Some(key) = dictionary.pending_key.take() {
                        match key {
                            AdmissionKey::Count => dictionary.count = Some(value),
                            AdmissionKey::First => dictionary.first = Some(value),
                            AdmissionKey::Length => {
                                dictionary.length = Some(value);
                                dictionary.length_generation = lexer.next_reference_generation();
                            }
                            AdmissionKey::N => dictionary.n = Some(value),
                            AdmissionKey::Prev => dictionary.prev = Some(value),
                            AdmissionKey::Size => dictionary.size = Some(value),
                            AdmissionKey::XrefStm => dictionary.xref_stm = Some(value),
                            AdmissionKey::Predictor => {
                                dictionary.predictor_parms.predictor = Some(value)
                            }
                            AdmissionKey::Columns => {
                                dictionary.predictor_parms.columns = Some(value)
                            }
                            AdmissionKey::Colors => dictionary.predictor_parms.colors = Some(value),
                            AdmissionKey::BitsPerComponent => {
                                dictionary.predictor_parms.bits_per_component = Some(value)
                            }
                            _ => {}
                        }
                    }
                }
                previous_integers = [previous_integers[1], Some(value)];
            }
            AdmissionToken::Keyword(keyword) => {
                if keyword == b"stream" {
                    let pending = pending_stream.take();
                    let data = match pending {
                        Some(_) => stream_data_offset(lexer.bytes, lexer.cursor).map_err(|_| {
                            limit_error("PDF stream keyword is not followed by an end of line")
                        })?,
                        None => lexer.cursor,
                    };
                    let length = match pending {
                        Some(StreamLength::Direct(length)) => Some(length),
                        // An indirect or unusable /Length is resolved as the
                        // indexed reader resolves it, so every object after
                        // the body is admitted too.
                        Some(StreamLength::Recovered(reference)) => {
                            let length = stream_ends.body_len(reference, data as u64)?;
                            Some(usize::try_from(length).map_err(|_| {
                                limit_error("PDF stream body exceeds the addressable input")
                            })?)
                        }
                        None => None,
                    };
                    if let Some(length) = length {
                        if !lexer.skip_stream_body(data, length) {
                            return Err(limit_error(
                                "PDF stream body exceeds its declared bounds or is missing endstream",
                            ));
                        }
                    }
                    previous_integers = [None, None];
                    continue;
                }
                pending_stream = None;
                if keyword == b"obj" && previous_integers.iter().all(Option::is_some) {
                    indirect_object_count = indirect_object_count.saturating_add(1);
                    if indirect_object_count > policy.max_objects {
                        return Err(limit_error(format!(
                            "PDF indirect object declarations exceed the {}-object admission ceiling",
                            policy.max_objects
                        )));
                    }
                }
                if let Some(dictionary) = dictionaries.last_mut() {
                    dictionary.pending_key = None;
                }
                previous_integers = [None, None];
            }
        }
    }

    if declared_object_stream_objects > policy.max_objects as u64 {
        return Err(limit_error(format!(
            "PDF object streams declare more than the {}-object admission ceiling",
            policy.max_objects
        )));
    }
    Ok(())
}

struct XrefCursor<'a> {
    bytes: &'a [u8],
    cursor: usize,
}

impl<'a> XrefCursor<'a> {
    fn at(bytes: &'a [u8], cursor: usize) -> Self {
        Self { bytes, cursor }
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            while input_byte(self.bytes, self.cursor).is_some_and(|byte| is_pdf_whitespace(*byte)) {
                self.cursor += 1;
            }
            if input_byte(self.bytes, self.cursor) != Some(&b'%') {
                return;
            }
            while input_byte(self.bytes, self.cursor)
                .is_some_and(|byte| !matches!(*byte, b'\r' | b'\n'))
            {
                self.cursor += 1;
            }
        }
    }

    fn token(&mut self) -> Option<&'a [u8]> {
        self.skip_whitespace_and_comments();
        let start = self.cursor;
        let first = *input_byte(self.bytes, start)?;
        if is_pdf_delimiter(first) {
            self.cursor += 1;
            if matches!(first, b'<' | b'>') && input_byte(self.bytes, self.cursor) == Some(&first) {
                self.cursor += 1;
            }
        } else {
            while input_byte(self.bytes, self.cursor)
                .is_some_and(|byte| !is_pdf_whitespace(*byte) && !is_pdf_delimiter(*byte))
            {
                self.cursor += 1;
            }
        }
        Some(&self.bytes[start..self.cursor])
    }

    fn unsigned(&mut self) -> Option<u64> {
        let token = self.token()?;
        if token.is_empty() || !token.iter().all(u8::is_ascii_digit) {
            return None;
        }
        Some(token.iter().fold(0_u64, |value, digit| {
            value
                .saturating_mul(10)
                .saturating_add(u64::from(digit - b'0'))
        }))
    }

    fn consume(&mut self, expected: &[u8]) -> bool {
        let saved = self.cursor;
        if self.token() == Some(expected) {
            true
        } else {
            self.cursor = saved;
            false
        }
    }
}

fn enforce_structural_nesting(
    dictionary_depth: usize,
    array_depth: usize,
    policy: PdfLoadPolicy,
) -> Result<()> {
    if dictionary_depth.saturating_add(array_depth) > policy.max_structural_nesting {
        return Err(limit_error(format!(
            "PDF structural nesting exceeds the {}-level admission ceiling",
            policy.max_structural_nesting
        )));
    }
    Ok(())
}

fn validate_admission_dictionary(
    dictionary: &AdmissionDictionary,
    policy: PdfLoadPolicy,
    declared_object_stream_objects: &mut u64,
) -> Result<()> {
    // lopdf decodes cross-reference and object streams itself while loading,
    // so their predictor rows (direct or array slots) are bounded here first.
    if matches!(
        dictionary.dictionary_type,
        Some(AdmissionDictionaryType::ObjectStream | AdmissionDictionaryType::Xref)
    ) {
        let value = |value: Option<u64>, default: i64| {
            value.map_or(default, |value| i64::try_from(value).unwrap_or(i64::MAX))
        };
        for parms in &dictionary.decode_parms {
            if !predictor_rows_fit(
                value(parms.predictor, 1),
                value(parms.columns, 1),
                value(parms.colors, 1),
                value(parms.bits_per_component, 8),
                policy.max_decompressed_stream_bytes,
            ) {
                return Err(limit_error(format!(
                    "PDF stream predictor rows exceed the {}-byte decompression ceiling",
                    policy.max_decompressed_stream_bytes
                )));
            }
        }
    }
    match dictionary.dictionary_type {
        Some(AdmissionDictionaryType::ObjectStream) => {
            let declared = dictionary.n.unwrap_or(0);
            if declared > policy.max_objects as u64 {
                return Err(limit_error(format!(
                    "PDF object stream declares more than the {}-object admission ceiling",
                    policy.max_objects
                )));
            }
            if dictionary
                .first
                .is_some_and(|first| first > policy.max_decompressed_stream_bytes as u64)
            {
                return Err(limit_error(format!(
                    "PDF object stream header exceeds the {}-byte decompression ceiling",
                    policy.max_decompressed_stream_bytes
                )));
            }
            *declared_object_stream_objects =
                declared_object_stream_objects.saturating_add(declared);
        }
        Some(AdmissionDictionaryType::PageTree) => {
            if let Some(count) = dictionary.count {
                validate_page_count(count, policy)?;
            }
        }
        Some(AdmissionDictionaryType::Xref) => {
            if dictionary
                .size
                .is_some_and(|size| size > policy.max_objects as u64)
                || dictionary
                    .index_total
                    .is_some_and(|total| total > policy.max_objects as u64)
                || dictionary
                    .largest_index_end
                    .is_some_and(|end| end > policy.max_objects as u64)
            {
                return Err(limit_error(format!(
                    "PDF cross-reference stream exceeds the {}-object admission ceiling",
                    policy.max_objects
                )));
            }
            if dictionary.width_count.is_some_and(|count| count != 3)
                || dictionary.largest_width.is_some_and(|width| width > 8)
            {
                return Err(domain_error(
                    NativeErrorCode::CorruptXref,
                    "PDF cross-reference stream has an unsafe field-width declaration",
                ));
            }
        }
        None => {}
    }
    Ok(())
}

fn validate_object_count(document: &Document, policy: PdfLoadPolicy) -> Result<()> {
    let object_count = document
        .objects
        .len()
        .max(document.reference_table.entries.len());
    if object_count > policy.max_objects {
        return Err(limit_error(format!(
            "PDF object count exceeds the {}-object admission ceiling",
            policy.max_objects
        )));
    }
    Ok(())
}

fn validate_page_tree(document: &Document, policy: PdfLoadPolicy) -> Result<()> {
    // A tree an encrypted file hides is unread, not damaged.
    let page_count = PageTreeResolver::with_both_ends(document)
        .map_err(|error| match document.is_encrypted() {
            true => error,
            false => page_tree_damaged(error),
        })?
        .page_count();
    validate_page_count(u64::from(page_count), policy)
}

#[cfg(test)]
fn validate_loaded_document(document: &Document, policy: PdfLoadPolicy) -> Result<()> {
    validate_object_count(document, policy)?;
    validate_page_tree(document, policy)
}

fn validate_page_count(page_count: u64, policy: PdfLoadPolicy) -> Result<()> {
    let page_count = usize::try_from(page_count)
        .map_err(|_| limit_error("PDF page count exceeds the supported integer range"))?;
    if let Some(max_pages) = policy.max_pages {
        if page_count > max_pages {
            return Err(limit_error(format!(
                "PDF page count exceeds the {}-page admission ceiling",
                max_pages
            )));
        }
    }
    Ok(())
}

pub fn load_pdf_bytes_with_policy(bytes: &[u8], policy: PdfLoadPolicy) -> Result<Document> {
    load_pdf_bytes_with_policy_and_password(bytes, policy, None)
}

/// Best-effort read of the `/Encrypt` dictionary's `/Filter` name for inputs
/// whose password authentication failed. Returns the handler name when it is
/// present and not the built-in `Standard` password handler, `None` otherwise.
fn probe_unsupported_security_handler(bytes: &[u8], policy: PdfLoadPolicy) -> Option<String> {
    let options = LoadOptions {
        max_decompressed_size: Some(policy.max_decompressed_stream_bytes),
        ..LoadOptions::default()
    };
    let document = Document::load_mem_with_options(bytes, options).ok()?;
    let dictionary = document.get_encrypted().ok()?;
    let filter = dictionary.get(b"Filter").ok()?;
    let name = filter.as_name().ok()?;
    if name == b"Standard" {
        None
    } else {
        Some(String::from_utf8_lossy(name).into_owned())
    }
}

fn classify_lopdf_load_error(
    error: LopdfError,
    policy: PdfLoadPolicy,
    bytes: &[u8],
) -> Box<dyn Error> {
    if matches!(
        error,
        LopdfError::Decompress(DecompressError::MemoryLimitExceeded { .. })
    ) {
        return limit_error(format!(
            "PDF stream exceeds the {}-byte decompression ceiling",
            policy.max_decompressed_stream_bytes
        ));
    }
    if matches!(error, LopdfError::InvalidPassword) {
        // lopdf only checks the security handler name inside
        // `EncryptionState::decode`, which runs after a successful password
        // authentication, so a public-key handler surfaces here as
        // `InvalidPassword`. A raw load without a password returns the trailer
        // intact, letting us read the `/Filter` name it refused to decrypt.
        if let Some(handler) = probe_unsupported_security_handler(bytes, policy) {
            return domain_error(
                NativeErrorCode::UnsupportedFilter,
                format!("Unsupported PDF security handler: {handler}"),
            );
        }
        return domain_error(
            NativeErrorCode::NeedsPassword,
            "The supplied password was not accepted by the encrypted PDF",
        );
    }
    if let LopdfError::UnsupportedSecurityHandler(handler) = &error {
        return domain_error(
            NativeErrorCode::UnsupportedFilter,
            format!(
                "Unsupported PDF security handler: {}",
                String::from_utf8_lossy(handler)
            ),
        );
    }
    if matches!(
        error,
        LopdfError::Decryption(DecryptionError::UnsupportedVersion)
            | LopdfError::Decryption(DecryptionError::UnsupportedRevision)
    ) {
        return domain_error(
            NativeErrorCode::UnsupportedFilter,
            "The encrypted PDF uses an encryption revision that is not supported",
        );
    }
    Box::new(error)
}

fn limit_error(message: impl Into<String>) -> Box<dyn Error> {
    domain_error(NativeErrorCode::TooLarge, message)
}

pub fn classify_pdf_load_error(error: Box<dyn Error>, context: &str) -> Box<dyn Error> {
    if error.downcast_ref::<NativeError>().is_some() {
        error
    } else {
        domain_error(NativeErrorCode::CorruptXref, format!("{context}: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{page_tree_node_read_count, reset_page_tree_node_read_count};
    use lopdf::{dictionary, StringFormat};
    use std::collections::{BTreeMap, HashMap};

    fn stored_zlib(raw: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        for (idx, chunk) in raw.chunks(65_535).enumerate() {
            let is_last = (idx + 1) * 65_535 >= raw.len();
            out.push(u8::from(is_last));
            let len = chunk.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
        let mut s1: u32 = 1;
        let mut s2: u32 = 0;
        for &byte in raw {
            s1 = (s1 + u32::from(byte)) % 65_521;
            s2 = (s2 + s1) % 65_521;
        }
        out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
        out
    }

    fn policy(
        max_encoded_bytes: usize,
        max_decompressed_stream_bytes: usize,
        max_objects: usize,
        max_pages: usize,
    ) -> PdfLoadPolicy {
        PdfLoadPolicy {
            max_encoded_bytes,
            max_decompressed_stream_bytes,
            max_objects,
            max_pages: Some(max_pages),
            max_structural_nesting: 32,
        }
    }

    fn document_bytes(page_count: usize, include_object_stream: bool) -> Vec<u8> {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let mut kids = Vec::new();
        for _ in 0..page_count {
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
            });
            kids.push(Object::Reference(page_id));
        }
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_count as i64,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        if include_object_stream {
            document.add_object(Object::String(vec![b'A'; 4_096], StringFormat::Literal));
        }
        let mut bytes = Vec::new();
        if include_object_stream {
            document.save_modern(&mut bytes).unwrap();
        } else {
            document.save_to(&mut bytes).unwrap();
        }
        bytes
    }

    fn assert_too_large(error: Box<dyn Error>) {
        assert_eq!(
            error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::TooLarge
        );
    }

    fn assert_corrupt_xref(error: Box<dyn Error>) {
        assert_eq!(
            error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::CorruptXref
        );
    }

    fn classic_xref_pdf(section: &[u8], trailer: &[u8], startxref: usize) -> Vec<u8> {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        bytes.extend_from_slice(section);
        bytes.extend_from_slice(b"trailer\n");
        bytes.extend_from_slice(trailer);
        bytes.extend_from_slice(format!("\nstartxref\n{startxref}\n%%EOF\n").as_bytes());
        bytes
    }

    #[test]
    fn byte_input_policy_accepts_small_documents_and_caps_encoded_bytes() {
        let bytes = document_bytes(1, false);
        load_pdf_bytes_with_policy(&bytes, policy(bytes.len(), 1_024, 16, 2)).unwrap();
        assert_too_large(
            load_pdf_bytes_with_policy(&bytes, policy(bytes.len() - 1, 1_024, 16, 2)).unwrap_err(),
        );
    }

    #[test]
    fn xref_probe_accepts_revision_windows_that_run_into_later_revisions() {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let first_offset = bytes.len();
        bytes.extend_from_slice(b"xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 1 >>\n");
        bytes.extend_from_slice(format!("startxref\n{first_offset}\n%%EOF\n").as_bytes());
        let second_offset = bytes.len();
        bytes.extend_from_slice(b"xref\n0 1\n0000000000 65535 f \ntrailer\n");
        bytes.extend_from_slice(format!("<< /Size 1 /Prev {first_offset} >>\n").as_bytes());
        bytes.extend_from_slice(format!("startxref\n{second_offset}\n%%EOF\n").as_bytes());

        // The first window reads into the second revision; only the parsed
        // tables count toward the input length, so the chain is admitted.
        let chain = check_xref_chain(
            second_offset,
            bytes.len(),
            PDF_PATH_LOAD_POLICY,
            |offset, window_len| {
                let end = offset.saturating_add(window_len).min(bytes.len());
                Ok((
                    std::borrow::Cow::Borrowed(&bytes[offset..end]),
                    end < bytes.len(),
                ))
            },
        )
        .unwrap();
        assert!(!chain.encrypted);
    }

    #[test]
    fn page_path_load_accepts_a_document_above_the_byte_input_page_ceiling() {
        const PAGE_COUNT: usize = 100_001;
        struct RemoveOnDrop(std::path::PathBuf);

        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(lopdf::dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        });
        document.set_object(
            pages_id,
            lopdf::dictionary! {
                "Type" => "Pages",
                "Kids" => Object::Array(vec![Object::Reference(page_id); PAGE_COUNT]),
                "Count" => i64::try_from(PAGE_COUNT).unwrap(),
            },
        );
        let catalog_id = document.add_object(lopdf::dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_file = RemoveOnDrop(std::env::temp_dir().join(format!(
            "evb-pdf-page-ops-page-size-load-policy-{unique}.pdf"
        )));
        std::fs::write(&temp_file.0, bytes).unwrap();

        let loaded = load_pdf_path(&temp_file.0).unwrap();
        assert_eq!(
            PageTreeResolver::new(&loaded).unwrap().page_count(),
            u32::try_from(PAGE_COUNT).unwrap()
        );
    }

    #[test]
    fn byte_input_policy_caps_objects_and_pages_after_loading() {
        let bytes = document_bytes(2, false);
        assert_too_large(
            load_pdf_bytes_with_policy(&bytes, policy(bytes.len(), 1_024, 2, 10)).unwrap_err(),
        );
        assert_too_large(
            load_pdf_bytes_with_policy(&bytes, policy(bytes.len(), 1_024, 32, 1)).unwrap_err(),
        );
    }

    #[test]
    fn path_policy_accepts_declared_page_count_above_byte_input_budget() {
        let bytes = b"%PDF-1.7\n1 0 obj << /Type /Pages /Count 100001 /Kids [] >> endobj";

        assert_too_large(
            preflight_pdf_structure(&bytes[..], policy(1_024, 1_024, 10, 100_000)).unwrap_err(),
        );
        preflight_pdf_structure(&bytes[..], PDF_PATH_LOAD_POLICY).unwrap();
        validate_page_count(100_001, PDF_PATH_LOAD_POLICY).unwrap();
    }

    #[test]
    fn path_policy_keeps_xlarge_page_admission_finite() {
        validate_page_count(138_000, PDF_PATH_LOAD_POLICY).unwrap();
        assert_too_large(
            validate_page_count(
                u64::try_from(MAX_PATH_INPUT_PDF_PAGES + 1).unwrap(),
                PDF_PATH_LOAD_POLICY,
            )
            .unwrap_err(),
        );
    }

    #[test]
    fn path_validation_checks_sparse_declared_pages_without_a_full_page_walk() {
        const PAGE_COUNT: i64 = 1_000_000;
        let mut document = Document::with_version("1.7");
        let root_pages_id = document.new_object_id();
        let first_group_id = document.new_object_id();
        let last_group_id = document.new_object_id();
        let first_page_id = document.new_object_id();
        let last_page_id = document.new_object_id();
        for (page_id, parent_id) in [
            (first_page_id, first_group_id),
            (last_page_id, last_group_id),
        ] {
            document.set_object(
                page_id,
                dictionary! {
                    "Type" => "Page",
                    "Parent" => parent_id,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                },
            );
        }
        document.set_object(
            first_group_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages_id,
                "Kids" => vec![Object::Reference(first_page_id)],
                "Count" => PAGE_COUNT - 1,
            },
        );
        document.set_object(
            last_group_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages_id,
                "Kids" => vec![Object::Reference(last_page_id)],
                "Count" => 1,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        document.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![
                    Object::Reference(first_group_id),
                    Object::Reference(last_group_id),
                ],
                "Count" => PAGE_COUNT,
            },
        );
        document.trailer.set("Root", catalog_id);

        reset_page_tree_node_read_count();
        let sparse_tree_policy = PdfLoadPolicy {
            max_pages: Some(PAGE_COUNT as usize),
            ..PDF_PATH_LOAD_POLICY
        };
        validate_loaded_document(&document, sparse_tree_policy).unwrap();

        assert_eq!(
            document
                .get_dictionary(first_page_id)
                .unwrap()
                .get(b"Type")
                .unwrap()
                .as_name()
                .unwrap(),
            b"Page"
        );
        assert_eq!(
            document
                .get_dictionary(last_page_id)
                .unwrap()
                .get(b"Type")
                .unwrap()
                .as_name()
                .unwrap(),
            b"Page"
        );
        assert!(page_tree_node_read_count() < 100);
    }

    #[test]
    fn byte_input_policy_detects_lopdf_skipped_oversized_object_streams() {
        let bytes = document_bytes(1, true);
        assert_too_large(
            load_pdf_bytes_with_policy(&bytes, policy(bytes.len(), 64, 32, 2)).unwrap_err(),
        );
    }

    #[test]
    fn preflight_rejects_compact_xref_iteration_bombs_before_lopdf() {
        let bytes = b"%PDF-1.7\n1 0 obj\n<< /Type /XRef /Size 2 /Index [0 1001] /W [0 0 0] /Length 0 >>\nstream\n\nendstream\nendobj\nstartxref\n9\n%%EOF\n";
        assert_too_large(
            preflight_pdf_structure(bytes, policy(bytes.len(), 1_024, 1_000, 10)).unwrap_err(),
        );

        let sparse_range = b"%PDF-1.7\n1 0 obj << /Type /XRef /Size 2 /Index [2000 1 0 1] /W [0 0 0] /Length 0 >> stream\n\nendstream\nendobj";
        assert_too_large(
            preflight_pdf_structure(sparse_range, policy(1_024, 1_024, 1_000, 10)).unwrap_err(),
        );
    }

    #[test]
    fn preflight_bounds_classic_xref_declared_and_actual_rows() {
        let oversized =
            classic_xref_pdf(b"xref\n0 1001\n", b"<< /Size 1001 >>", b"%PDF-1.7\n".len());
        assert_too_large(
            preflight_pdf_structure(&oversized, policy(4_096, 1_024, 1_000, 10)).unwrap_err(),
        );

        let truncated = classic_xref_pdf(
            b"xref\n0 2\n0000000000 65535 f\n",
            b"<< /Size 2 >>",
            b"%PDF-1.7\n".len(),
        );
        assert_corrupt_xref(
            preflight_pdf_structure(&truncated, policy(4_096, 1_024, 10, 10)).unwrap_err(),
        );

        let undeclared_row = classic_xref_pdf(
            b"xref\n0 1\n0000000000 65535 f\n0000000009 00000 n\n",
            b"<< /Size 2 >>",
            b"%PDF-1.7\n".len(),
        );
        assert_corrupt_xref(
            preflight_pdf_structure(&undeclared_row, policy(4_096, 1_024, 10, 10)).unwrap_err(),
        );
    }

    #[test]
    fn preflight_checks_classic_xref_ranges_and_trailer_size() {
        let overflow = classic_xref_pdf(
            b"xref\n18446744073709551615 2\n",
            b"<< /Size 2 >>",
            b"%PDF-1.7\n".len(),
        );
        assert_too_large(
            preflight_pdf_structure(&overflow, policy(4_096, 1_024, 10, 10)).unwrap_err(),
        );

        let oversized_size = classic_xref_pdf(
            b"xref\n0 1\n0000000000 65535 f\n",
            b"<< /Size 11 >>",
            b"%PDF-1.7\n".len(),
        );
        assert_too_large(
            preflight_pdf_structure(&oversized_size, policy(4_096, 1_024, 10, 10)).unwrap_err(),
        );

        let missing_size = classic_xref_pdf(
            b"xref\n0 1\n0000000000 65535 f\n",
            b"<< /Root 1 0 R >>",
            b"%PDF-1.7\n".len(),
        );
        assert_corrupt_xref(
            preflight_pdf_structure(&missing_size, policy(4_096, 1_024, 10, 10)).unwrap_err(),
        );
    }

    #[test]
    fn preflight_rejects_repeated_prev_and_xrefstm_offsets() {
        let root = b"%PDF-1.7\n".len();
        let prev_cycle = classic_xref_pdf(
            b"xref\n0 1\n0000000000 65535 f\n",
            format!("<< /Size 1 /Prev {root} >>").as_bytes(),
            root,
        );
        assert_corrupt_xref(
            preflight_pdf_structure(&prev_cycle, policy(4_096, 1_024, 10, 10)).unwrap_err(),
        );

        let duplicate_hybrid = classic_xref_pdf(
            b"xref\n0 1\n0000000000 65535 f\n",
            format!("<< /Size 1 /Prev {root} /XRefStm {root} >>").as_bytes(),
            root,
        );
        assert_corrupt_xref(
            preflight_pdf_structure(&duplicate_hybrid, policy(4_096, 1_024, 10, 10)).unwrap_err(),
        );
    }

    #[test]
    fn preflight_follows_and_validates_hybrid_xref_streams() {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let stream_offset = bytes.len();
        bytes.extend_from_slice(
            b"1 0 obj\n<< /Type /XRef /Size 2 /Index [0 1] /W [1 1 1] /Length 3 >>\nstream\n\0\0\0\nendstream\nendobj\n",
        );
        let table_offset = bytes.len();
        bytes.extend_from_slice(b"xref\n0 2\n0000000000 65535 f\n0000000009 00000 n\ntrailer\n");
        bytes.extend_from_slice(format!("<< /Size 2 /XRefStm {stream_offset} >>").as_bytes());
        bytes.extend_from_slice(format!("\nstartxref\n{table_offset}\n%%EOF\n").as_bytes());
        preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 10, 10)).unwrap();

        let unsafe_width = bytes
            .windows(b"/W [1 1 1]".len())
            .position(|window| window == b"/W [1 1 1]")
            .unwrap();
        let mut unsafe_bytes = bytes;
        unsafe_bytes.splice(
            unsafe_width..unsafe_width + b"/W [1 1 1]".len(),
            b"/W [1 9 1]".iter().copied(),
        );
        assert_corrupt_xref(
            preflight_pdf_structure(&unsafe_bytes, policy(unsafe_bytes.len(), 1_024, 10, 10))
                .unwrap_err(),
        );
    }

    #[test]
    fn preflight_rejects_compact_object_stream_and_page_tree_bombs() {
        let object_stream = b"%PDF-1.7\n1 0 obj << /Ty#70e /ObjStm /N 101 /First 0 /Length 0 >> stream\n\nendstream\nendobj";
        assert_too_large(
            preflight_pdf_structure(object_stream, policy(1_024, 1_024, 100, 10)).unwrap_err(),
        );

        let page_tree = b"%PDF-1.7\n1 0 obj << /Type /Pages /Count 11 /Kids [] >> endobj";
        assert_too_large(
            preflight_pdf_structure(page_tree, policy(1_024, 1_024, 100, 10)).unwrap_err(),
        );
    }

    #[test]
    fn preflight_bounds_direct_objects_and_structural_nesting() {
        let direct_objects =
            b"%PDF-1.7\n1 0 obj null endobj\n2 0 obj null endobj\n3 0 obj null endobj";
        assert_too_large(
            preflight_pdf_structure(direct_objects, policy(1_024, 1_024, 2, 10)).unwrap_err(),
        );

        let deeply_nested = b"%PDF-1.7\n1 0 obj << /A [ [ [ [ 0 ] ] ] ] >> endobj";
        let mut shallow_policy = policy(1_024, 1_024, 10, 10);
        shallow_policy.max_structural_nesting = 4;
        assert_too_large(preflight_pdf_structure(deeply_nested, shallow_policy).unwrap_err());
    }

    #[test]
    fn preflight_ignores_structural_decoys_in_comments_strings_and_streams() {
        let bytes = b"%PDF-1.7\n% 1 0 obj << /Type /Pages /Count 999 >>\n1 0 obj << /Note (2 0 obj /Type /Pages /Count 999) /Length 34 >>\nstream\n3 0 obj << /Type /ObjStm /N 999 >>\nendstream\nendobj";
        preflight_pdf_structure(bytes, policy(1_024, 1_024, 2, 2)).unwrap();
    }

    #[test]
    fn preflight_uses_declared_stream_length_not_embedded_endstream_bytes() {
        let stream_data = b"prefix endstream 9 0 obj << /Type /ObjStm /N 999 >> suffix";
        let mut bytes = format!(
            "%PDF-1.7\n1 0 obj << /Length {} >>\nstream\n",
            stream_data.len()
        )
        .into_bytes();
        bytes.extend_from_slice(stream_data);
        bytes.extend_from_slice(b"\nendstream\nendobj\n");
        preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 2, 2)).unwrap();
    }

    /// `body` as object 1 with `/Length 2 0 R`, object 2 the body's length,
    /// then `after`, with a classic cross-reference table for objects 1 and 2.
    fn indirect_length_pdf(body: &[u8], after: &[u8]) -> Vec<u8> {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let first = bytes.len();
        bytes.extend_from_slice(b"1 0 obj << /Length 2 0 R >>\nstream\n");
        bytes.extend_from_slice(body);
        bytes.extend_from_slice(b"\nendstream\nendobj\n");
        let second = bytes.len();
        bytes.extend_from_slice(format!("2 0 obj {} endobj\n", body.len()).as_bytes());
        bytes.extend_from_slice(after);
        let xref = bytes.len();
        bytes.extend_from_slice(
            format!(
                "xref\n0 3\n0000000000 65535 f \n{first:010} 00000 n \n{second:010} 00000 n \ntrailer\n<< /Size 3 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );
        bytes
    }

    #[test]
    fn preflight_steps_over_a_body_by_its_indirect_length() {
        // The body spells structure the scan must not read as such.
        let bytes = indirect_length_pdf(
            b"prefix endstream 9 0 obj << /Type /ObjStm /N 999 >> suffix",
            b"",
        );
        preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 3, 2)).unwrap();
    }

    #[test]
    fn preflight_admits_what_follows_a_body_with_an_indirect_length() {
        let bytes = indirect_length_pdf(b"data", b"3 0 obj << /Type /ObjStm /N 999 >> endobj\n");
        assert_too_large(
            preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 10, 2)).unwrap_err(),
        );
    }

    #[test]
    fn preflight_recovers_a_wrong_indirect_length_at_the_only_end() {
        // The same length's digits, so the offsets the table holds stay true.
        let wrong = |body: &[u8]| {
            let digits = body.len().to_string();
            String::from_utf8(indirect_length_pdf(body, b""))
                .unwrap()
                .replacen(
                    &format!("2 0 obj {digits} endobj"),
                    &format!("2 0 obj {:0>width$} endobj", 1, width = digits.len()),
                    1,
                )
                .into_bytes()
        };
        let bytes = wrong(b"data");
        preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 3, 2)).unwrap();
        // A body that holds a second end cannot be measured.
        let bytes = wrong(b"da\nendstream\nendobj\nta");
        assert_corrupt_xref(
            preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 3, 2)).unwrap_err(),
        );
    }

    /// Appends one revision to `bytes`: `objects` written now and `relisted`
    /// at offsets an earlier revision wrote, under a classic cross-reference
    /// section. Returns the section's offset and where each object starts.
    fn append_revision(
        bytes: &mut Vec<u8>,
        objects: &[(u32, String)],
        relisted: &[(u32, usize)],
        prev: Option<usize>,
        size: u32,
    ) -> (usize, Vec<(u32, usize)>) {
        let mut offsets = Vec::new();
        for (number, body) in objects {
            offsets.push((*number, bytes.len()));
            bytes.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref = bytes.len();
        bytes.extend_from_slice(b"xref\n");
        if prev.is_none() {
            bytes.extend_from_slice(b"0 1\n0000000000 65535 f \n");
        }
        for (number, offset) in offsets.iter().chain(relisted) {
            bytes.extend_from_slice(format!("{number} 1\n{offset:010} 00000 n \n").as_bytes());
        }
        let prev = prev.map_or(String::new(), |prev| format!(" /Prev {prev}"));
        bytes.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R{prev} >>\nstartxref\n{xref}\n%%EOF\n")
                .as_bytes(),
        );
        (xref, offsets)
    }

    fn stream(data: &str, length: &str) -> String {
        format!("<< /Length {length} >>\nstream\n{data}\nendstream")
    }

    const PAGE: &str =
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents 4 0 R >>";

    fn page_objects() -> Vec<(u32, String)> {
        vec![
            (1, "<< /Type /Catalog /Pages 2 0 R >>".into()),
            (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
            (3, PAGE.into()),
        ]
    }

    /// Two revisions: the second redefines content streams 4 and 5 and the
    /// first's indirect /Length, object 6.
    fn redefined_streams_pdf() -> Vec<u8> {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let (first, second) = ("0 0 m 10 10 l S", "0 0 m 20 20 l 30 30 l S");
        let mut objects = page_objects();
        objects[2].1 = PAGE.replace("/Contents 4 0 R", "/Contents [4 0 R 5 0 R]");
        objects.extend([
            (4, stream(first, "6 0 R")),
            (5, stream("1 0 0 RG", "8")),
            (6, first.len().to_string()),
        ]);
        let (xref, _) = append_revision(&mut bytes, &objects, &[], None, 7);
        let objects = [
            (4, stream(second, "6 0 R")),
            (5, stream("0 1 0 RG", "8")),
            (6, second.len().to_string()),
        ];
        append_revision(&mut bytes, &objects, &[], Some(xref), 7);
        bytes
    }

    #[test]
    fn preflight_does_not_let_an_indirect_length_reach_past_the_next_object() {
        // Object 7 measures stream 4 through object 6's endstream, which
        // would step over object 5, an object stream above the ceiling.
        let render = |length: usize| {
            let mut objects = page_objects();
            objects.extend([
                (4, stream("AAAA", "7 0 R")),
                (
                    5,
                    "<< /Type /ObjStm /N 999 /First 0 /Length 0 >>\nstream\n\nendstream".into(),
                ),
                (6, stream("BBBB", "4")),
                (7, format!("{length:08}")),
            ]);
            let mut bytes = b"%PDF-1.7\n".to_vec();
            let (_, offsets) = append_revision(&mut bytes, &objects, &[], None, 8);
            (bytes, offsets)
        };
        let (bytes, offsets) = render(0);
        let at = |number| offsets.iter().find(|(n, _)| *n == number).unwrap().1;
        let data = at(4) + b"4 0 obj\n<< /Length 7 0 R >>\nstream\n".len();
        let through_six = at(6) + b"6 0 obj\n<< /Length 4 >>\nstream\nBBBB".len() - data;
        let (bytes, _) = {
            let (rendered, offsets) = render(through_six);
            assert_eq!(rendered.len(), bytes.len());
            (rendered, offsets)
        };
        assert_too_large(
            preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 10, 2)).unwrap_err(),
        );
        // The indexed reader recovers the stream's own end instead.
        let source = crate::pdf_source::SourcePdf::open(&bytes[..], bytes.len() as u64).unwrap();
        assert_eq!(source.stream_range((4, 0)).unwrap().2, 4);
    }

    #[test]
    fn preflight_measures_a_relisted_stream_in_the_revision_that_wrote_it() {
        // Stream 4's body holds a second end, so only its true length
        // measures it; the second revision relists it unchanged and redefines
        // its /Length, object 6.
        let body = "0 0 m\nendstream\nendobj\n10 10 l S";
        let mut objects = page_objects();
        objects.extend([(4, stream(body, "6 0 R")), (6, body.len().to_string())]);
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let (xref, offsets) = append_revision(&mut bytes, &objects, &[], None, 7);
        let four = offsets.iter().find(|(number, _)| *number == 4).unwrap().1;
        append_revision(&mut bytes, &[(6, "1".into())], &[(4, four)], Some(xref), 7);
        preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 10, 2)).unwrap();
    }

    #[test]
    fn preflight_keeps_one_entry_per_listing_across_hundreds_of_revisions() {
        const FILLERS: u32 = 3_000;
        const REVISIONS: usize = 220;
        let header = b"4 0 obj\n<< /Length 5 0 R >>\nstream\n".len();
        let drawing = |revision: usize| format!("0 0 m {revision} {revision} l S");
        let mut objects = page_objects();
        objects.extend([
            (4, stream(&drawing(0), "5 0 R")),
            (5, drawing(0).len().to_string()),
        ]);
        objects.extend((10..10 + FILLERS).map(|number| (number, number.to_string())));
        let size = 10 + FILLERS;
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let (mut xref, offsets) = append_revision(&mut bytes, &objects, &[], None, size);
        let mut streams = vec![(offsets[3].1 + header, drawing(0).len())];
        let mut listed = 1 + objects.len();
        for revision in 1..=REVISIONS {
            let objects = [
                (4, stream(&drawing(revision), "5 0 R")),
                (5, drawing(revision).len().to_string()),
                (10 + revision as u32, revision.to_string()),
            ];
            let (next, offsets) = append_revision(&mut bytes, &objects, &[], Some(xref), size);
            streams.push((offsets[0].1 + header, drawing(revision).len()));
            listed += objects.len();
            xref = next;
        }
        preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 10_000, 2)).unwrap();
        // Each revision's stream 4 measures by its own object 5, and what the
        // measuring keeps follows the entries listed, not revisions × objects.
        let mut ends = IndirectStreamEnds::new(&bytes);
        for (data, len) in &streams {
            assert_eq!(
                ends.body_len(Some((5, 0)), *data as u64).unwrap(),
                *len as u64
            );
        }
        let (entries, offsets, cached, values) = ends.retained();
        assert_eq!(entries, listed);
        assert_eq!(offsets, listed - 1);
        assert_eq!(cached, 0);
        // Every lookup's length counted against one read-wide ceiling.
        assert_eq!(values, streams.len());
    }

    #[test]
    fn preflight_measures_an_earlier_revisions_stream_by_its_own_length() {
        let bytes = redefined_streams_pdf();
        preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 10, 2)).unwrap();
        // The decrypt and byte-input loads share that preflight.
        let document = load_pdf_bytes_bounded(&bytes, Some("")).unwrap();
        let contents = document.get_page_contents(*document.get_pages().get(&1).unwrap());
        let first = document
            .get_object(contents[0])
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(first.content, b"0 0 m 20 20 l 30 30 l S");
    }

    #[test]
    fn preflight_refuses_an_indirect_length_without_an_index() {
        let mut bytes = b"%PDF-1.7\n1 0 obj << /Length 2 0 R >>\nstream\nab".to_vec();
        bytes.extend_from_slice(b"\nendstream\nendobj\n2 0 obj 2 endobj\n");
        assert_corrupt_xref(
            preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 3, 2)).unwrap_err(),
        );
    }

    #[test]
    fn preflight_takes_the_first_of_duplicate_lengths() {
        // As the indexed reader reads the dictionary: 4, not the 999999 after.
        let bytes =
            b"%PDF-1.7\n1 0 obj << /Length 4 /Length 999999 >>\nstream\nAAAA\nendstream\nendobj\n";
        preflight_pdf_structure(bytes, policy(bytes.len(), 1_024, 10, 2)).unwrap();
    }

    #[test]
    fn preflight_reads_a_padded_stream_keyword_as_the_indexed_reader_does() {
        // Spaces between `stream` and its end of line do not start the data.
        let after = (
            3,
            "<< /Type /ObjStm /N 999 /First 0 /Length 0 >>\nstream\n\nendstream".to_string(),
        );
        for length in ["4", "2 0 R"] {
            let mut bytes = b"%PDF-1.7\n".to_vec();
            let objects = [
                (
                    1,
                    format!("<< /Length {length} >>\nstream   \nAAAA\nendstream"),
                ),
                (2, "4".to_string()),
                after.clone(),
            ];
            append_revision(&mut bytes, &objects, &[], None, 4);
            // The scan steps over the body to the object stream after it.
            assert_too_large(
                preflight_pdf_structure(&bytes, policy(bytes.len(), 1_024, 10, 2)).unwrap_err(),
            );
            let without = String::from_utf8(bytes.clone())
                .unwrap()
                .replace("/N 999", "/N 001");
            preflight_pdf_structure(without.as_bytes(), policy(without.len(), 1_024, 10, 2))
                .unwrap();
        }
    }

    #[test]
    fn preflight_does_not_let_a_bare_stream_keyword_hide_structure() {
        let bytes = b"%PDF-1.7\nstream\n1 0 obj << /Type /ObjStm /N 999 >>\nendstream";
        assert_too_large(
            preflight_pdf_structure(bytes, policy(bytes.len(), 1_024, 10, 2)).unwrap_err(),
        );
    }

    #[test]
    fn admission_lexer_preserves_the_delimiter_after_an_overflowing_integer() {
        let mut lexer = AdmissionLexer::new(b"184467440737095516160/Count");

        assert!(matches!(
            lexer.next_token(),
            Some(AdmissionToken::Integer(u64::MAX))
        ));
        assert!(matches!(
            lexer.next_token(),
            Some(AdmissionToken::Name(b"Count"))
        ));
    }

    #[test]
    fn preflight_rejects_a_direct_stream_length_outside_the_input() {
        let bytes = b"%PDF-1.7\n1 0 obj << /Length 999999 >>\nstream\nx\nendstream\nendobj\n2 0 obj << /Type /ObjStm /N 101 /First 0 /Length 0 >>\nstream\n\nendstream\nendobj";

        assert_too_large(
            preflight_pdf_structure(bytes, policy(bytes.len(), 1_024, 100, 10)).unwrap_err(),
        );
    }

    /// zlib of one PNG-predicted four-byte row, and of two Columns-2 rows
    /// (None [1 2], then Up [1 1]) that decode to [1 2 2 3].
    const OVERSIZED_ROW_ZLIB: [u8; 12] = [
        0x78, 0x9c, 0x63, 0x62, 0x60, 0x60, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x03,
    ];
    const VALID_ROWS_ZLIB: [u8; 14] = [
        0x78, 0x9c, 0x63, 0x60, 0x64, 0x62, 0x62, 0x64, 0x04, 0x00, 0x00, 0x1c, 0x00, 0x08,
    ];

    fn predicted_stream(decode_parms: Dictionary, content: &[u8]) -> Stream {
        Stream::new(
            dictionary! {"Filter" => "FlateDecode", "DecodeParms" => decode_parms},
            content.to_vec(),
        )
    }

    fn is_limit_error(result: lopdf::Result<Vec<u8>>, limit: usize) -> bool {
        matches!(
            result,
            Err(LopdfError::Decompress(DecompressError::MemoryLimitExceeded { limit: actual }))
                if actual == limit
        )
    }

    #[test]
    fn bounded_decodes_reject_predictor_rows_that_cannot_fit_the_limit() {
        const LIMIT: usize = 1024;
        for decode_parms in [
            // PNG rows one byte wider than the limit: lopdf would allocate two.
            dictionary! {"Predictor" => 12, "Columns" => 1025},
            // A row size that overflows lopdf's unchecked product.
            dictionary! {"Predictor" => 12, "Columns" => i64::MAX, "Colors" => 4},
            // TIFF predictor 2 allocates a Colors-sample accumulator per row.
            dictionary! {"Predictor" => 2, "Colors" => 1024, "BitsPerComponent" => 4},
        ] {
            let stream = predicted_stream(decode_parms, &OVERSIZED_ROW_ZLIB);
            assert!(is_limit_error(
                decompressed_stream_with_limit(&stream, LIMIT),
                LIMIT
            ));
            assert!(is_limit_error(
                plain_stream_with_limit(&stream, LIMIT),
                LIMIT
            ));
        }

        let mut document = Document::with_version("1.7");
        let content_id = document.add_object(predicted_stream(
            dictionary! {"Predictor" => 12, "Columns" => 1025},
            &OVERSIZED_ROW_ZLIB,
        ));
        let page_id = document.add_object(dictionary! {"Type" => "Page", "Contents" => content_id});
        assert!(is_limit_error(
            page_content_with_limit(&document, page_id, LIMIT),
            LIMIT
        ));

        // Rows within the limit decode exactly as lopdf decodes them.
        let valid = predicted_stream(
            dictionary! {"Predictor" => 12, "Columns" => 2},
            &VALID_ROWS_ZLIB,
        );
        assert_eq!(
            decompressed_stream_with_limit(&valid, LIMIT).unwrap(),
            valid.decompressed_content_with_limit(LIMIT).unwrap()
        );
        assert_eq!(
            decompressed_stream_with_limit(&valid, LIMIT).unwrap(),
            [1, 2, 2, 3]
        );
    }

    #[test]
    fn preflight_rejects_oversized_predictor_rows_lopdf_decodes_while_loading() {
        for stream_type in ["ObjStm/N 1/First 4", "XRef/Size 2/W[1 1 1]"] {
            let oversized = format!(
                "%PDF-1.7\n1 0 obj\n<</Type/{stream_type}/Length 0/Filter/FlateDecode/DecodeParms<</Predictor 12/Columns 1025>>>>\nstream\n\nendstream\nendobj\n"
            );
            let bytes = oversized.as_bytes();
            assert_too_large(
                preflight_pdf_structure(bytes, policy(bytes.len(), 1024, 100, 10)).unwrap_err(),
            );

            // lopdf 0.47 decodes array-form /DecodeParms too, so preflight
            // rejects oversized predictor rows in every array slot.
            let array_form = oversized
                .replace("/DecodeParms<<", "/DecodeParms[<<")
                .replace(">>>>", ">>]>>");
            let bytes = array_form.as_bytes();
            assert_too_large(
                preflight_pdf_structure(bytes, policy(bytes.len(), 1024, 100, 10)).unwrap_err(),
            );
        }
    }

    /// Object 1, a stream holding `body` whose `/Length` is object 2, which
    /// holds `length`, behind a cross-reference stream of PNG-predicted rows
    /// (predictor 12, `/Columns columns`) stored in zlib's uncompressed form.
    fn predicted_xref_pdf(columns: usize, body: &str, length: usize) -> Vec<u8> {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let first = bytes.len();
        bytes.extend_from_slice(
            format!("1 0 obj\n<</Length 2 0 R>>\nstream\n{body}\nendstream\nendobj\n").as_bytes(),
        );
        let second = bytes.len();
        bytes.extend_from_slice(format!("2 0 obj\n{length}\nendobj\n").as_bytes());
        let xref = bytes.len();
        // Each row: filter None, then type, offset and generation, a byte each.
        let rows = [[0, 0, 0], [1, first, 0], [1, second, 0], [1, xref, 0]]
            .iter()
            .flat_map(|row| {
                [0].into_iter()
                    .chain(row.map(|field| u8::try_from(field).unwrap()))
            })
            .collect::<Vec<_>>();
        let data = stored_zlib(&rows);
        bytes.extend_from_slice(
            format!(
                "3 0 obj\n<</Type/XRef/Size 4/W[1 1 1]/Root 1 0 R/Length {}/Filter/FlateDecode/DecodeParms<</Predictor 12/Columns {columns}>>>>\nstream\n",
                data.len()
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(&data);
        bytes.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        bytes
    }

    #[test]
    fn xref_chain_bounds_predictor_rows_the_structural_scan_never_reaches() {
        // The chain walk bounds the xref stream's predictor rows before the
        // structural scan reaches it.
        let bytes = predicted_xref_pdf(1025, "ab", 2);
        assert_too_large(
            load_pdf_bytes_with_policy(&bytes, policy(bytes.len(), 1024, 100, 10)).unwrap_err(),
        );
        // Rows that fit leave a readable index, which measures the stream by
        // its indirect /Length.
        let bytes = predicted_xref_pdf(3, "ab", 2);
        preflight_pdf_structure(&bytes, policy(bytes.len(), 1024, 100, 10)).unwrap();
        // A wrong length is the stream's failure, not the index's: the body
        // holds two ends, so no single one recovers it.
        let bytes = predicted_xref_pdf(3, "a\nendstream\nendobj\nb", 3);
        let error = preflight_pdf_structure(&bytes, policy(bytes.len(), 1024, 100, 10))
            .unwrap_err()
            .to_string();
        assert!(error.contains("stream length is wrong"), "{error}");

        // Array-form /DecodeParms in an xref stream is bounded in the chain
        // walk too, before lopdf decodes it.
        let array_oversized = String::from_utf8_lossy(&predicted_xref_pdf(1025, "ab", 2))
            .replace("/Filter/FlateDecode", "/Filter[/FlateDecode]")
            .replace("/DecodeParms<<", "/DecodeParms[<<")
            .replace(">>>>", ">>]>>")
            .into_bytes();
        assert_too_large(
            load_pdf_bytes_with_policy(
                &array_oversized,
                policy(array_oversized.len(), 1024, 100, 10),
            )
            .unwrap_err(),
        );
    }

    fn encode_lzw_early_change_stream(data: &[u8], early_change: i64) -> Vec<u8> {
        // Emit a valid MSB-first LZW stream that crosses the 511/512 code-width
        // boundary so EarlyChange=0 (switch at 512) and EarlyChange=1 (switch at
        // 511) produce distinct bitstreams that only decode with the right flag.
        let mut bits: Vec<u8> = Vec::new();
        let mut push_code = |code: u16, width: u8| {
            for shift in (0..width).rev() {
                bits.push(((code >> shift) & 1) as u8);
            }
        };
        let mut width: u8 = 9;
        let mut next_code: u16 = 258;
        let mut table: HashMap<Vec<u8>, u16> = (0..=255u8)
            .map(|byte| (vec![byte], u16::from(byte)))
            .collect();
        push_code(256, width);
        let mut prefix = Vec::new();
        for &byte in data {
            let mut candidate = prefix.clone();
            candidate.push(byte);
            if table.contains_key(&candidate) {
                prefix = candidate;
            } else {
                push_code(table[&prefix], width);
                table.insert(candidate, next_code);
                next_code += 1;
                let threshold = if early_change != 0 {
                    1u16 << width
                } else {
                    (1u16 << width) + 1
                };
                if next_code == threshold && width < 12 {
                    width += 1;
                }
                prefix = vec![byte];
            }
        }
        if !prefix.is_empty() {
            push_code(table[&prefix], width);
        }
        push_code(257, width);
        while !bits.len().is_multiple_of(8) {
            bits.push(0);
        }
        bits.chunks_exact(8)
            .map(|chunk| chunk.iter().fold(0u8, |acc, &bit| (acc << 1) | bit))
            .collect()
    }

    #[test]
    fn decode_parms_supports_direct_array_indirect_predictors_lzw_and_bounds_array_slots() {
        const LIMIT: usize = 1024;
        // Direct and array PNG predictor (Predictor 12, Columns 2).
        let direct_png = predicted_stream(
            dictionary! {"Predictor" => 12, "Columns" => 2},
            &VALID_ROWS_ZLIB,
        );
        assert_eq!(
            decompressed_stream_with_limit(&direct_png, LIMIT).unwrap(),
            [1, 2, 2, 3]
        );
        let array_png = Stream::new(
            dictionary! {
                "Filter" => vec![Object::Name(b"FlateDecode".to_vec())],
                "DecodeParms" => vec![Object::Dictionary(dictionary! {"Predictor" => 12, "Columns" => 2})],
            },
            VALID_ROWS_ZLIB.to_vec(),
        );
        assert_eq!(
            decompressed_stream_with_limit(&array_png, LIMIT).unwrap(),
            [1, 2, 2, 3]
        );
        // Multi-filter chain with null + PNG predictor in slot 1.
        let mut hex_encoded = VALID_ROWS_ZLIB
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
            .into_bytes();
        hex_encoded.push(b'>');
        let chained_png = Stream::new(
            dictionary! {
                "Filter" => vec![
                    Object::Name(b"ASCIIHexDecode".to_vec()),
                    Object::Name(b"FlateDecode".to_vec()),
                ],
                "DecodeParms" => vec![
                    Object::Null,
                    Object::Dictionary(dictionary! {"Predictor" => 12, "Columns" => 2}),
                ],
            },
            hex_encoded.clone(),
        );
        assert_eq!(
            decompressed_stream_with_limit(&chained_png, LIMIT).unwrap(),
            [1, 2, 2, 3]
        );

        // TIFF predictor 2 (Columns 3, Colors 1, BPC 8): row [10, 5, 2] -> [10, 15, 17].
        let tiff_zlib = stored_zlib(&[10, 5, 2]);
        let tiff_stream = Stream::new(
            dictionary! {
                "Filter" => vec![Object::Name(b"FlateDecode".to_vec())],
                "DecodeParms" => vec![Object::Dictionary(dictionary! {
                    "Predictor" => 2,
                    "Columns" => 3,
                    "Colors" => 1,
                    "BitsPerComponent" => 8,
                })],
            },
            tiff_zlib,
        );
        assert_eq!(
            decompressed_stream_with_limit(&tiff_stream, LIMIT).unwrap(),
            [10, 15, 17]
        );

        // LZW EarlyChange 0 and 1 across the 9->10 bit width switch boundary.
        let payload: Vec<u8> = (0..600u32)
            .map(|index| ((index.wrapping_mul(31) ^ (index >> 3)) & 0x7f) as u8)
            .collect();
        for early_change in [0_i64, 1_i64] {
            let encoded = encode_lzw_early_change_stream(&payload, early_change);
            let direct_lzw = Stream::new(
                dictionary! {
                    "Filter" => "LZWDecode",
                    "DecodeParms" => dictionary! {"EarlyChange" => early_change},
                },
                encoded.clone(),
            );
            assert_eq!(
                decompressed_stream_with_limit(&direct_lzw, LIMIT).unwrap(),
                payload,
                "direct LZW EarlyChange={early_change}"
            );
            let array_lzw = Stream::new(
                dictionary! {
                    "Filter" => vec![Object::Name(b"LZWDecode".to_vec())],
                    "DecodeParms" => vec![Object::Dictionary(dictionary! {"EarlyChange" => early_change})],
                },
                encoded,
            );
            assert_eq!(
                decompressed_stream_with_limit(&array_lzw, LIMIT).unwrap(),
                payload,
                "array LZW EarlyChange={early_change}"
            );
        }

        // Oversized predictor row in array slots (both slot 0 and chained slot 1)
        // is refused with the existing MemoryLimitExceeded error.
        let array_bomb = Stream::new(
            dictionary! {
                "Filter" => vec![Object::Name(b"FlateDecode".to_vec())],
                "DecodeParms" => vec![Object::Dictionary(dictionary! {"Predictor" => 12, "Columns" => 1025})],
            },
            OVERSIZED_ROW_ZLIB.to_vec(),
        );
        assert!(is_limit_error(
            decompressed_stream_with_limit(&array_bomb, LIMIT),
            LIMIT
        ));
        assert!(is_limit_error(
            plain_stream_with_limit(&array_bomb, LIMIT),
            LIMIT
        ));
        let chained_bomb = Stream::new(
            dictionary! {
                "Filter" => vec![
                    Object::Name(b"ASCIIHexDecode".to_vec()),
                    Object::Name(b"FlateDecode".to_vec()),
                ],
                "DecodeParms" => vec![
                    Object::Null,
                    Object::Dictionary(dictionary! {"Predictor" => 12, "Columns" => 1025}),
                ],
            },
            hex_encoded.clone(),
        );
        assert!(is_limit_error(
            decompressed_stream_with_limit(&chained_bomb, LIMIT),
            LIMIT
        ));

        // Indirect /DecodeParms (top-level and array slot): resolved when a
        // Document is available, and refused rather than silently skipped when not.
        let mut document = Document::with_version("1.7");
        let parms_id = document.add_object(dictionary! {"Predictor" => 12, "Columns" => 2});
        let indirect_top = Stream::new(
            dictionary! {
                "Filter" => "FlateDecode",
                "DecodeParms" => parms_id,
            },
            VALID_ROWS_ZLIB.to_vec(),
        );
        assert!(decompressed_stream_with_limit(&indirect_top, LIMIT).is_err());
        assert_eq!(
            decompressed_stream_with_limit_in_document(&document, &indirect_top, LIMIT).unwrap(),
            [1, 2, 2, 3]
        );
        let indirect_slot = Stream::new(
            dictionary! {
                "Filter" => vec![
                    Object::Name(b"ASCIIHexDecode".to_vec()),
                    Object::Name(b"FlateDecode".to_vec()),
                ],
                "DecodeParms" => vec![Object::Null, Object::Reference(parms_id)],
            },
            hex_encoded,
        );
        assert!(decompressed_stream_with_limit(&indirect_slot, LIMIT).is_err());
        let content_id = document.add_object(indirect_slot);
        let page_id = document.add_object(dictionary! {"Type" => "Page", "Contents" => content_id});
        assert_eq!(
            page_content_with_limit(&document, page_id, LIMIT).unwrap(),
            [1, 2, 2, 3, b'\n']
        );

        // Indirect predictor bomb in an array slot is also bounded after resolution.
        let bomb_parms_id = document.add_object(dictionary! {"Predictor" => 12, "Columns" => 1025});
        let indirect_bomb_id = document.add_object(Stream::new(
            dictionary! {
                "Filter" => vec![Object::Name(b"FlateDecode".to_vec())],
                "DecodeParms" => vec![Object::Reference(bomb_parms_id)],
            },
            OVERSIZED_ROW_ZLIB.to_vec(),
        ));
        let bomb_page_id =
            document.add_object(dictionary! {"Type" => "Page", "Contents" => indirect_bomb_id});
        assert!(is_limit_error(
            page_content_with_limit(&document, bomb_page_id, LIMIT),
            LIMIT
        ));
    }

    #[test]
    fn page_content_propagates_declared_filter_decode_errors_without_raw_fallback() {
        let mut document = Document::with_version("1.7");
        // Corrupt ASCII85 bytes under a declared /Filter must fail, never return raw bytes.
        let corrupt_id = document.add_object(Stream::new(
            dictionary! {"Filter" => "ASCII85Decode"},
            b"az~>".to_vec(),
        ));
        let page_id = document.add_object(dictionary! {"Type" => "Page", "Contents" => corrupt_id});
        assert!(page_content_with_limit(&document, page_id, 1024).is_err());

        // Unsupported filter must fail, never return raw bytes.
        let unsupported_id = document.add_object(Stream::new(
            dictionary! {"Filter" => "JBIG2Decode"},
            b"raw-jbig2-bytes".to_vec(),
        ));
        let unsupported_page_id =
            document.add_object(dictionary! {"Type" => "Page", "Contents" => unsupported_id});
        assert!(page_content_with_limit(&document, unsupported_page_id, 1024).is_err());

        // Dangling indirect /DecodeParms under a declared filter must fail.
        let dangling_id = document.add_object(Stream::new(
            dictionary! {
                "Filter" => vec![Object::Name(b"FlateDecode".to_vec())],
                "DecodeParms" => vec![Object::Reference((999, 0))],
            },
            VALID_ROWS_ZLIB.to_vec(),
        ));
        let dangling_page_id =
            document.add_object(dictionary! {"Type" => "Page", "Contents" => dangling_id});
        assert!(page_content_with_limit(&document, dangling_page_id, 1024).is_err());

        // An unfiltered stream still returns its plain bytes.
        let plain_id = document.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));
        let plain_page_id =
            document.add_object(dictionary! {"Type" => "Page", "Contents" => plain_id});
        assert_eq!(
            page_content_with_limit(&document, plain_page_id, 1024).unwrap(),
            b"q Q\n"
        );
    }

    #[test]
    fn indirect_stream_filter_is_resolved_with_cycle_and_depth_bounds() {
        let mut document = Document::with_version("1.7");
        let flate_name_id = document.add_object(Object::Name(b"FlateDecode".to_vec()));
        let flate_array_id =
            document.add_object(Object::Array(vec![Object::Reference(flate_name_id)]));
        let null_id = document.add_object(Object::Null);

        let payload = b"hello indirect filter! hello indirect filter! hello indirect filter! hello indirect filter!";
        let mut compressed = Stream::new(Dictionary::new(), payload.to_vec());
        compressed.compress().unwrap();
        assert!(
            compressed.dict.has(b"Filter"),
            "test fixture must actually be Flate-compressed"
        );
        let compressed_bytes = compressed.content.clone();

        // Direct indirect name: `/Filter 1 0 R` -> `/FlateDecode`.
        let indirect_name = Stream::new(
            dictionary! { "Filter" => Object::Reference(flate_name_id) },
            compressed_bytes.clone(),
        );
        assert_eq!(
            decompressed_stream_with_limit_in_document(&document, &indirect_name, 1024).unwrap(),
            payload
        );

        // Indirect array containing indirect name: `/Filter 2 0 R` -> `[1 0 R]`.
        let indirect_array = Stream::new(
            dictionary! { "Filter" => Object::Reference(flate_array_id) },
            compressed_bytes.clone(),
        );
        assert_eq!(
            decompressed_stream_with_limit_in_document(&document, &indirect_array, 1024).unwrap(),
            payload
        );

        // Direct array containing indirect name: `/Filter [1 0 R]`.
        let array_with_ref = Stream::new(
            dictionary! { "Filter" => vec![Object::Reference(flate_name_id)] },
            compressed_bytes.clone(),
        );
        assert_eq!(
            decompressed_stream_with_limit_in_document(&document, &array_with_ref, 1024).unwrap(),
            payload
        );

        // Indirect null filter behaves as unfiltered.
        let indirect_null = Stream::new(
            dictionary! { "Filter" => Object::Reference(null_id) },
            b"plain text".to_vec(),
        );
        assert_eq!(
            decompressed_stream_with_limit_in_document(&document, &indirect_null, 1024).unwrap(),
            b"plain text"
        );

        // Cyclic indirect `/Filter` is refused rather than looping or returning raw bytes.
        let cycle_id = document.new_object_id();
        document.set_object(cycle_id, Object::Reference(cycle_id));
        let cyclic = Stream::new(
            dictionary! { "Filter" => Object::Reference(cycle_id) },
            compressed_bytes,
        );
        assert!(decompressed_stream_with_limit_in_document(&document, &cyclic, 1024).is_err());
    }

    #[test]
    fn indirect_crypt_filter_on_page_tree_objstm_returns_unsupported_filter() {
        use lopdf::encryption::crypt_filters::{CryptFilter, Rc4CryptFilter};
        use lopdf::{EncryptionState, EncryptionVersion, Permissions};

        // Build a minimal encrypted V4 RC4 document first so we get a valid `/Encrypt` dict
        // matching the trailer `/ID` and password `"user-secret"`.
        let mut seed = Document::with_version("1.5");
        let file_id = vec![
            Object::String((1u8..=16).collect(), StringFormat::Literal),
            Object::String((1u8..=16).rev().collect(), StringFormat::Literal),
        ];
        seed.trailer.set("ID", Object::Array(file_id.clone()));
        let mut crypt_filters = BTreeMap::new();
        crypt_filters.insert(
            b"StdCF".to_vec(),
            std::sync::Arc::new(Rc4CryptFilter) as std::sync::Arc<dyn CryptFilter>,
        );
        let state = EncryptionState::try_from(EncryptionVersion::V4 {
            document: &seed,
            encrypt_metadata: true,
            crypt_filters,
            stream_filter: b"StdCF".to_vec(),
            string_filter: b"StdCF".to_vec(),
            owner_password: "owner-secret",
            user_password: "user-secret",
            permissions: Permissions::all(),
        })
        .unwrap();
        seed.encrypt(&state).unwrap();
        let encrypt_ref = seed
            .trailer
            .get(b"Encrypt")
            .unwrap()
            .as_reference()
            .unwrap();
        let encrypt_dict = seed.get_object(encrypt_ref).unwrap().clone();

        // Build a PDF 1.5 with an XRef stream where:
        //   1 0 obj: Catalog pointing to /Pages 2 0 R
        //   2 0 obj (in ObjStm 5): Pages
        //   3 0 obj (in ObjStm 5): Page
        //   4 0 obj: /Crypt (indirect /Filter target)
        //   5 0 obj: ObjStm holding objects 2 and 3, with `/Filter 4 0 R` and
        //            `/DecodeParms << /Name /Identity >>` (plaintext body, unencrypted)
        //   6 0 obj: Encrypt dictionary
        //   7 0 obj: XRef stream
        let body_pages = "<< /Type /Pages /Kids [3 0 R] /Count 1 >>\n";
        let body_page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>\n";
        let header = format!("2 0 3 {} ", body_pages.len());
        let objstm_payload = format!("{header}{body_pages}{body_page}");

        let mut encrypt_buf = Vec::new();
        lopdf::Writer::write_object(&mut encrypt_buf, &encrypt_dict).unwrap();
        let mut id_buf = Vec::new();
        lopdf::Writer::write_object(&mut id_buf, &Object::Array(file_id)).unwrap();

        let mut pdf = b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let off1 = pdf.len() as u32;
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let off4 = pdf.len() as u32;
        pdf.extend_from_slice(b"4 0 obj\n/Crypt\nendobj\n");
        let off5 = pdf.len() as u32;
        pdf.extend_from_slice(
            format!(
                "5 0 obj\n<< /Type /ObjStm /N 2 /First {} /Filter 4 0 R /DecodeParms << /Name /Identity >> /Length {} >>\nstream\n{objstm_payload}\nendstream\nendobj\n",
                header.len(),
                objstm_payload.len(),
            )
            .as_bytes(),
        );
        let off6 = pdf.len() as u32;
        pdf.extend_from_slice(b"6 0 obj\n");
        pdf.extend_from_slice(&encrypt_buf);
        pdf.extend_from_slice(b"\nendobj\n");
        let off7 = pdf.len() as u32;

        // XRef stream rows for objects 0..=7, W = [1 4 2]
        let mut rows = Vec::new();
        // 0: free
        rows.extend([0u8, 0, 0, 0, 0, 0xff, 0xff]);
        // 1: Catalog (offset off1)
        rows.push(1);
        rows.extend(off1.to_be_bytes());
        rows.extend([0, 0]);
        // 2: Pages (compressed in ObjStm 5, index 0)
        rows.push(2);
        rows.extend(5u32.to_be_bytes());
        rows.extend(0u16.to_be_bytes());
        // 3: Page (compressed in ObjStm 5, index 1)
        rows.push(2);
        rows.extend(5u32.to_be_bytes());
        rows.extend(1u16.to_be_bytes());
        // 4: /Crypt
        rows.push(1);
        rows.extend(off4.to_be_bytes());
        rows.extend([0, 0]);
        // 5: ObjStm
        rows.push(1);
        rows.extend(off5.to_be_bytes());
        rows.extend([0, 0]);
        // 6: Encrypt
        rows.push(1);
        rows.extend(off6.to_be_bytes());
        rows.extend([0, 0]);
        // 7: XRef
        rows.push(1);
        rows.extend(off7.to_be_bytes());
        rows.extend([0, 0]);

        pdf.extend_from_slice(
            format!(
                "7 0 obj\n<< /Type /XRef /Size 8 /W [1 4 2] /Root 1 0 R /Encrypt 6 0 R /ID {} /Length {} >>\nstream\n",
                String::from_utf8_lossy(&id_buf),
                rows.len(),
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&rows);
        pdf.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{off7}\n%%EOF\n").as_bytes(),
        );

        let err =
            load_pdf_bytes_with_policy_and_password(&pdf, PDF_LOAD_POLICY, Some("user-secret"))
                .expect_err(
                    "indirect /Crypt on ObjStm holding page tree must return UnsupportedFilter",
                );
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::UnsupportedFilter),
            "unexpected error instead of UnsupportedFilter: {err}"
        );
    }
}
