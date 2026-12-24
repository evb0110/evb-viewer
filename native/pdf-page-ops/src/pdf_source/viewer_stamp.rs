//! Bounded, range-backed extraction of validated placed-image stamp dimensions
//! (op 54) and minimal unrotated single-image PDF slices (op 55).
//!
//! Security and sparsity invariants:
//! - Only objects proven reachable from a validated `/Stamp` annotation on the
//!   requested 1-based `page_number` via `discover_stamp_image_graph` are
//!   admitted. Caller-supplied `image_id` values are never dereferenced before
//!   page membership is proven.
//! - Unrelated pages, page `/Contents`, page `/Resources`, fonts, catalog
//!   scripts/actions/attachments, `/OCProperties`, and non-stamp annotations
//!   are never loaded.
//! - `read_stamp_size` never reads any stream payload bytes.
//! - `read_stamp_slice` emits a fresh unrotated 1-page PDF (`MediaBox`
//!   `[0 0 width height]`, drawing only `/Im0`) containing strictly sanitized
//!   image, optional `/SMask`, and safe `/ColorSpace` streams copied by byte
//!   range under `max_bytes`.

#[cfg(test)]
use super::ViewerSourceSession;
use super::{slice, ViewerIndexes};
use crate::annotation_parse::discover_stamp_image_graph;
use crate::pdf_source::{
    check_page_count_ceiling, corrupt, ByteSource, ObjectHeaders, TargetedLoader,
};
use crate::types::{
    domain_error, page_tree_damaged, PageTreeResolver, PdfObjectSource, Result, PDF_REFERENCE_LIMIT,
};
use evb_native_support::{NativeError, NativeErrorCode};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::io;

#[cfg(test)]
#[path = "viewer_stamp_tests.rs"]
mod tests;

const STAMP_CATALOG_ID: ObjectId = (1, 0);
const STAMP_PAGES_ID: ObjectId = (2, 0);
const STAMP_PAGE_ID: ObjectId = (3, 0);
const STAMP_CONTENT_ID: ObjectId = (4, 0);
const FIRST_COPIED_OBJECT_NUMBER: u32 = 5;

/// As large as the pictures the desktop views open. The caller names the size it is drawn at.
const MAX_STAMP_PIXELS: u64 = 160_000_000;
const MAX_STAMP_DIMENSION: u32 = 32_768;
const MAX_STAMP_PAGE_ANNOTATIONS: usize = 16_384;
const MAX_STAMP_FORM_CHAIN: usize = 32;
const MAX_STAMP_SLICE_OBJECTS: usize = 256;
const MAX_STAMP_STREAM_FILTERS: usize = 4;
const MAX_STAMP_COLOR_SPACE_DEPTH: usize = 4;
const MAX_NUMERIC_ARRAY_LEN: usize = 64;
const MIN_BYTES_PER_INDIRECT_OBJECT: usize = 16;

const CAL_COLOR_SPACE_KEYS: &[&[u8]] =
    &[b"WhitePoint", b"BlackPoint", b"Gamma", b"Matrix", b"Range"];

const DECODE_PARMS_ALLOWED_KEYS: &[&[u8]] = &[
    b"Predictor",
    b"Colors",
    b"BitsPerComponent",
    b"Columns",
    b"EarlyChange",
    b"K",
    b"EndOfLine",
    b"EncodedByteAlign",
    b"Rows",
    b"EndOfBlock",
    b"BlackIs1",
    b"DamagedRowsBeforeError",
    b"ColorTransform",
];

enum StampError {
    NotFound,
    Invalid(String),
    TooLarge(String),
    Fatal(Box<dyn Error>),
}

impl StampError {
    fn into_slice_error(self) -> Box<dyn Error> {
        match self {
            Self::NotFound => domain_error(
                NativeErrorCode::InvalidRequest,
                "Requested image is not a validated stamp image on this page",
            ),
            Self::Invalid(message) => domain_error(NativeErrorCode::InvalidRequest, message),
            Self::TooLarge(message) => domain_error(NativeErrorCode::TooLarge, message),
            Self::Fatal(error) => error,
        }
    }
}

struct PreparedAuxStream {
    new_id: ObjectId,
    dict: Dictionary,
    extent: (u64, u64),
}

struct PreparedStampImage {
    width: u32,
    height: u32,
    image_dict: Dictionary,
    image_extent: (u64, u64),
    smask: Option<(Dictionary, (u64, u64))>,
    aux_streams: Vec<PreparedAuxStream>,
    next_object_number: u32,
}

fn unsupported() -> Value {
    json!({ "kind": "unsupported" })
}

fn slice_too_large(max_bytes: usize) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::TooLarge,
        format!("Viewer stamp slice exceeds the {max_bytes}-byte admission ceiling"),
    )
}

fn validate_stamp_dimensions(
    width: i64,
    height: i64,
) -> std::result::Result<(u32, u32), StampError> {
    let Ok(width) = u32::try_from(width) else {
        return Err(StampError::Invalid(
            "Stamp image dimensions must be positive integers".into(),
        ));
    };
    let Ok(height) = u32::try_from(height) else {
        return Err(StampError::Invalid(
            "Stamp image dimensions must be positive integers".into(),
        ));
    };
    if width == 0 || height == 0 {
        return Err(StampError::Invalid(
            "Stamp image dimensions must be positive integers".into(),
        ));
    }
    if width > MAX_STAMP_DIMENSION || height > MAX_STAMP_DIMENSION {
        return Err(StampError::TooLarge(format!(
            "Stamp image dimensions {width}x{height} exceed the {MAX_STAMP_DIMENSION}-pixel edge limit"
        )));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_STAMP_PIXELS {
        return Err(StampError::TooLarge(format!(
            "Stamp image {width}x{height} ({pixels} px) exceeds the {MAX_STAMP_PIXELS}-pixel limit"
        )));
    }
    Ok((width, height))
}

fn is_fatal_loader_error(error: &(dyn Error + 'static)) -> bool {
    error.downcast_ref::<io::Error>().is_some()
        || error.downcast_ref::<NativeError>().is_some_and(|native| {
            matches!(
                native.code,
                NativeErrorCode::Io
                    | NativeErrorCode::Encrypted
                    | NativeErrorCode::NeedsPassword
                    | NativeErrorCode::CorruptXref
                    | NativeErrorCode::TooLarge
            )
        })
}

fn classify_loader_error(error: Box<dyn Error>) -> StampError {
    if is_fatal_loader_error(error.as_ref()) {
        StampError::Fatal(error)
    } else {
        StampError::Invalid(error.to_string())
    }
}

/// Strictly resolves an indirect reference chain up to `PDF_REFERENCE_LIMIT`.
/// Returns `Ok(None)` when the chain targets `null` or a missing/free object.
fn resolve_alias_strict<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    start: ObjectId,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Option<ObjectId>, StampError> {
    if let Some(&cached) = alias_map.get(&start) {
        return Ok(cached);
    }
    let mut current = start;
    let mut hops: Vec<ObjectId> = Vec::new();
    for _ in 0..PDF_REFERENCE_LIMIT {
        if let Some(&cached) = alias_map.get(&current) {
            for hop in hops {
                alias_map.insert(hop, cached);
            }
            return Ok(cached);
        }
        if hops.contains(&current) {
            return Err(StampError::Invalid(
                "PDF indirect reference chain contains a cycle".into(),
            ));
        }
        hops.push(current);
        target
            .ensure_object(current)
            .map_err(classify_loader_error)?;
        match target.document.objects.get(&current) {
            Some(Object::Reference(next_id)) => current = *next_id,
            Some(Object::Null) | None => {
                for hop in hops {
                    alias_map.insert(hop, None);
                }
                return Ok(None);
            }
            Some(_) => {
                for hop in hops {
                    alias_map.insert(hop, Some(current));
                }
                return Ok(Some(current));
            }
        }
    }
    Err(StampError::Invalid(
        "PDF reference chain exceeded the dereference limit".into(),
    ))
}

fn resolve_value_strict<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    value: &Object,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Option<Object>, StampError> {
    match value {
        Object::Null => Ok(None),
        Object::Reference(id) => match resolve_alias_strict(target, *id, alias_map)? {
            Some(terminal) => Ok(target.document.objects.get(&terminal).cloned()),
            None => Ok(None),
        },
        other => Ok(Some(other.clone())),
    }
}

/// Resolves an alias chain while scanning candidate annotations, returning
/// `Ok(None)` on local alias cycles or limit violations so one malformed
/// unrelated annotation cannot break a valid stamp on the same page.
fn try_resolve_alias_for_scan<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    start: ObjectId,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Option<ObjectId>, StampError> {
    match resolve_alias_strict(target, start, alias_map) {
        Ok(resolved) => Ok(resolved),
        Err(StampError::Invalid(_)) => Ok(None),
        Err(other) => Err(other),
    }
}

/// Sparsely loads only the dictionary objects inspected by
/// `discover_stamp_image_graph` for a single `/Stamp` annotation dictionary,
/// keeping all stream payloads unread.
fn preload_stamp_graph_for_discovery<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    annot_dict: &Dictionary,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Option<(ObjectId, ObjectId)>, StampError> {
    target
        .load_dict_keys_shallow(annot_dict, &[b"Subtype"])
        .map_err(classify_loader_error)?;
    let is_stamp = annot_dict
        .get(b"Subtype")
        .ok()
        .and_then(|value| target.document.resolved(value).ok())
        .and_then(|value| value.as_name().ok())
        .is_some_and(|name| name.eq_ignore_ascii_case(b"stamp"));
    if !is_stamp {
        return Ok(None);
    }

    let Ok(ap_raw) = annot_dict.get(b"AP").cloned() else {
        return Ok(None);
    };
    let ap_dict = match ap_raw {
        Object::Dictionary(dict) => dict,
        Object::Reference(ap_id) => {
            let Some(terminal_ap) = try_resolve_alias_for_scan(target, ap_id, alias_map)? else {
                return Ok(None);
            };
            match target.document.objects.get(&terminal_ap) {
                Some(Object::Dictionary(dict)) => dict.clone(),
                _ => return Ok(None),
            }
        }
        _ => return Ok(None),
    };

    let Ok(Object::Reference(appearance_id)) = ap_dict.get(b"N") else {
        return Ok(None);
    };
    if appearance_id.0 == 0 {
        return Ok(None);
    }

    let mut visited = HashSet::new();
    let mut current_id = *appearance_id;
    let mut last_form_id: Option<ObjectId> = None;

    for _ in 0..MAX_STAMP_FORM_CHAIN {
        if !visited.insert(current_id) {
            return Ok(None);
        }
        let Some(terminal_id) = try_resolve_alias_for_scan(target, current_id, alias_map)? else {
            return Ok(None);
        };
        let Some(Object::Stream(stream)) = target.document.objects.get(&terminal_id) else {
            return Ok(None);
        };
        let stream_dict = stream.dict.clone();
        target
            .load_dict_keys_shallow(&stream_dict, &[b"Subtype"])
            .map_err(classify_loader_error)?;
        let subtype = stream_dict
            .get(b"Subtype")
            .ok()
            .and_then(|value| target.document.resolved(value).ok())
            .and_then(|value| value.as_name().ok())
            .map(|name| name.to_vec());

        match subtype.as_deref() {
            Some(b"Image") => {
                // Preload every key `validate_stamp_image_dict` resolves via
                // `resolve_optional` so indirect disallowed entries are never
                // mistaken for dangling references.
                target
                    .load_dict_keys_shallow(
                        &stream_dict,
                        &[
                            b"Mask",
                            b"ImageMask",
                            b"SMask",
                            b"Filter",
                            b"Decode",
                            b"DecodeParms",
                        ],
                    )
                    .map_err(classify_loader_error)?;
                return Ok(last_form_id.map(|form_id| (terminal_id, form_id)));
            }
            Some(b"Form") => {
                target
                    .load_dict_keys_shallow(&stream_dict, &[b"Group", b"SMask", b"Mask"])
                    .map_err(classify_loader_error)?;
                let Ok(res_raw) = stream_dict.get(b"Resources").cloned() else {
                    return Ok(None);
                };
                let res_dict = match res_raw {
                    Object::Dictionary(dict) => dict,
                    Object::Reference(res_id) => {
                        let Some(terminal_res) =
                            try_resolve_alias_for_scan(target, res_id, alias_map)?
                        else {
                            return Ok(None);
                        };
                        match target.document.objects.get(&terminal_res) {
                            Some(Object::Dictionary(dict)) => dict.clone(),
                            _ => return Ok(None),
                        }
                    }
                    _ => return Ok(None),
                };
                let Ok(xobj_raw) = res_dict.get(b"XObject").cloned() else {
                    return Ok(None);
                };
                let xobj_dict = match xobj_raw {
                    Object::Dictionary(dict) => dict,
                    Object::Reference(xobj_id) => {
                        let Some(terminal_xobj) =
                            try_resolve_alias_for_scan(target, xobj_id, alias_map)?
                        else {
                            return Ok(None);
                        };
                        match target.document.objects.get(&terminal_xobj) {
                            Some(Object::Dictionary(dict)) => dict.clone(),
                            _ => return Ok(None),
                        }
                    }
                    _ => return Ok(None),
                };
                if xobj_dict.len() != 1 {
                    return Ok(None);
                }
                let Some((_, child_val)) = xobj_dict.iter().next() else {
                    return Ok(None);
                };
                let Ok(child_id) = child_val.as_reference() else {
                    return Ok(None);
                };
                if child_id.0 == 0 {
                    return Ok(None);
                }
                last_form_id = Some(terminal_id);
                current_id = child_id;
            }
            _ => return Ok(None),
        }
    }

    Ok(None)
}

fn stream_extent<S: ByteSource + ?Sized>(
    target: &TargetedLoader<'_, '_, S>,
    stream_id: ObjectId,
    source_len: u64,
) -> std::result::Result<(u64, u64), StampError> {
    let (offset, stream_len) = target.stream_range(stream_id).ok_or_else(|| {
        StampError::Fatal(domain_error(
            NativeErrorCode::CorruptXref,
            "PDF stream is not backed by a readable byte range",
        ))
    })?;
    if offset
        .checked_add(stream_len)
        .is_none_or(|end| end > source_len)
    {
        return Err(StampError::Fatal(domain_error(
            NativeErrorCode::CorruptXref,
            "PDF stream byte range exceeds source length",
        )));
    }
    Ok((offset, stream_len))
}

fn check_no_external_file_spec<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<(), StampError> {
    if let Ok(file_spec) = dict.get(b"F").cloned() {
        if resolve_value_strict(target, &file_spec, alias_map)?.is_some() {
            return Err(StampError::Invalid(
                "External PDF streams (/F) are not supported in stamp slices".into(),
            ));
        }
    }
    Ok(())
}

fn sanitize_stream_filter<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Option<Object>, StampError> {
    let Ok(filter_raw) = dict.get(b"Filter").cloned() else {
        return Ok(None);
    };
    let Some(resolved) = resolve_value_strict(target, &filter_raw, alias_map)? else {
        return Ok(None);
    };
    match resolved {
        Object::Name(name) => {
            if name == b"Crypt" {
                return Err(StampError::Fatal(domain_error(
                    NativeErrorCode::Encrypted,
                    "Crypt-filtered PDF streams are not supported in stamp slices",
                )));
            }
            Ok(Some(Object::Name(name)))
        }
        Object::Array(items) => {
            if items.is_empty() || items.len() > MAX_STAMP_STREAM_FILTERS {
                return Err(StampError::Invalid(
                    "Stamp stream filter pipeline length is unsupported".into(),
                ));
            }
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                let Some(Object::Name(name)) = resolve_value_strict(target, &item, alias_map)?
                else {
                    return Err(StampError::Invalid(
                        "Stamp stream /Filter entry must be a name".into(),
                    ));
                };
                if name == b"Crypt" {
                    return Err(StampError::Fatal(domain_error(
                        NativeErrorCode::Encrypted,
                        "Crypt-filtered PDF streams are not supported in stamp slices",
                    )));
                }
                names.push(Object::Name(name));
            }
            Ok(Some(Object::Array(names)))
        }
        _ => Err(StampError::Invalid(
            "Stamp stream /Filter must be a name or array of names".into(),
        )),
    }
}

fn sanitize_primitive_object<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    value: &Object,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Option<Object>, StampError> {
    let Some(resolved) = resolve_value_strict(target, value, alias_map)? else {
        return Ok(None);
    };
    match resolved {
        Object::Boolean(b) => Ok(Some(Object::Boolean(b))),
        Object::Integer(n) => Ok(Some(Object::Integer(n))),
        Object::Real(n) if n.is_finite() => Ok(Some(Object::Real(n))),
        Object::Name(name) => Ok(Some(Object::Name(name))),
        Object::String(bytes, fmt) => Ok(Some(Object::String(bytes, fmt))),
        _ => Err(StampError::Invalid(
            "Stamp parameter contains unsupported value type".into(),
        )),
    }
}

fn sanitize_number_array<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    value: &Object,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Vec<Object>, StampError> {
    let Some(Object::Array(items)) = resolve_value_strict(target, value, alias_map)? else {
        return Err(StampError::Invalid("Expected numeric array".into()));
    };
    if items.is_empty() || items.len() > MAX_NUMERIC_ARRAY_LEN {
        return Err(StampError::Invalid(
            "Numeric array length is out of bounds".into(),
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(resolved) = resolve_value_strict(target, &item, alias_map)? else {
            return Err(StampError::Invalid(
                "Numeric array contains null or missing entry".into(),
            ));
        };
        match resolved {
            Object::Integer(n) => out.push(Object::Integer(n)),
            Object::Real(n) if n.is_finite() => out.push(Object::Real(n)),
            _ => {
                return Err(StampError::Invalid(
                    "Numeric array contains a non-numeric or non-finite value".into(),
                ));
            }
        }
    }
    Ok(out)
}

fn sanitize_decode_parms_dict<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Dictionary, StampError> {
    let mut sanitized = Dictionary::new();
    for &key in DECODE_PARMS_ALLOWED_KEYS {
        if let Ok(raw) = dict.get(key) {
            if let Some(value) = sanitize_primitive_object(target, raw, alias_map)? {
                sanitized.set(key.to_vec(), value);
            }
        }
    }
    Ok(sanitized)
}

fn sanitize_decode_parms<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Option<Object>, StampError> {
    let Ok(raw) = dict.get(b"DecodeParms").cloned() else {
        return Ok(None);
    };
    let Some(resolved) = resolve_value_strict(target, &raw, alias_map)? else {
        return Ok(None);
    };
    match resolved {
        Object::Dictionary(parms) => {
            let clean = sanitize_decode_parms_dict(target, &parms, alias_map)?;
            if clean.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Object::Dictionary(clean)))
            }
        }
        Object::Array(items) => {
            if items.is_empty() || items.len() > MAX_STAMP_STREAM_FILTERS {
                return Err(StampError::Invalid(
                    "Stamp /DecodeParms array length is unsupported".into(),
                ));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match resolve_value_strict(target, &item, alias_map)? {
                    None => out.push(Object::Null),
                    Some(Object::Dictionary(parms)) => {
                        out.push(Object::Dictionary(sanitize_decode_parms_dict(
                            target, &parms, alias_map,
                        )?));
                    }
                    Some(_) => {
                        return Err(StampError::Invalid(
                            "Stamp /DecodeParms array entry must be a dictionary or null".into(),
                        ));
                    }
                }
            }
            Ok(Some(Object::Array(out)))
        }
        _ => Err(StampError::Invalid(
            "Stamp /DecodeParms must be a dictionary or array".into(),
        )),
    }
}

fn read_positive_int_key<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    key: &[u8],
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<i64, StampError> {
    let raw = dict
        .get(key)
        .map_err(|_| StampError::Invalid("Stamp image is missing required integer key".into()))?
        .clone();
    match resolve_value_strict(target, &raw, alias_map)? {
        Some(Object::Integer(v)) => Ok(v),
        _ => Err(StampError::Invalid(
            "Stamp image integer key is invalid".into(),
        )),
    }
}

struct AuxStreamBuilder<'a> {
    source_len: u64,
    max_bytes: Option<usize>,
    max_objects: usize,
    admitted_stream_bytes: u64,
    next_object_number: u32,
    id_map: HashMap<ObjectId, ObjectId>,
    streams: Vec<PreparedAuxStream>,
    _marker: std::marker::PhantomData<&'a ()>,
}

impl AuxStreamBuilder<'_> {
    fn charge_stream_bytes(&mut self, stream_len: u64) -> std::result::Result<(), StampError> {
        let Some(max_bytes) = self.max_bytes else {
            return Ok(());
        };
        let next = self
            .admitted_stream_bytes
            .checked_add(stream_len)
            .ok_or_else(|| {
                StampError::TooLarge(format!(
                    "Viewer stamp slice exceeds the {max_bytes}-byte admission ceiling"
                ))
            })?;
        if next > max_bytes as u64 {
            return Err(StampError::TooLarge(format!(
                "Viewer stamp slice exceeds the {max_bytes}-byte admission ceiling"
            )));
        }
        self.admitted_stream_bytes = next;
        Ok(())
    }

    fn allocate_object_id(&mut self) -> std::result::Result<ObjectId, StampError> {
        let count = self.next_object_number as usize;
        if count > self.max_objects {
            return Err(StampError::TooLarge(
                "Viewer stamp slice exceeds the object admission ceiling".into(),
            ));
        }
        let id = (self.next_object_number, 0);
        self.next_object_number = self.next_object_number.checked_add(1).ok_or_else(|| {
            StampError::TooLarge("Viewer stamp slice object numbering overflowed".into())
        })?;
        Ok(id)
    }
}

fn lookup_form_named_color_space<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    form_id: ObjectId,
    name: &[u8],
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
) -> std::result::Result<Option<Object>, StampError> {
    let res_raw = match target.document.objects.get(&form_id) {
        Some(Object::Stream(stream)) => stream.dict.get(b"Resources").ok().cloned(),
        _ => None,
    };
    let Some(res_raw) = res_raw else {
        return Ok(None);
    };
    let Some(Object::Dictionary(res_dict)) = resolve_value_strict(target, &res_raw, alias_map)?
    else {
        return Ok(None);
    };
    let Ok(cs_map_raw) = res_dict.get(b"ColorSpace").cloned() else {
        return Ok(None);
    };
    let Some(Object::Dictionary(cs_map)) = resolve_value_strict(target, &cs_map_raw, alias_map)?
    else {
        return Ok(None);
    };
    Ok(cs_map.get(name).ok().cloned())
}

#[allow(clippy::too_many_arguments)]
fn sanitize_color_space<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    raw: &Object,
    form_id: Option<ObjectId>,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
    aux: &mut AuxStreamBuilder<'_>,
    depth: usize,
) -> std::result::Result<Object, StampError> {
    if depth > MAX_STAMP_COLOR_SPACE_DEPTH {
        return Err(StampError::Invalid(
            "Stamp image /ColorSpace nesting exceeded limit".into(),
        ));
    }
    let Some(resolved) = resolve_value_strict(target, raw, alias_map)? else {
        return Err(StampError::Invalid(
            "Stamp image /ColorSpace is missing or null".into(),
        ));
    };
    match resolved {
        Object::Name(name) => match name.as_slice() {
            b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" => Ok(Object::Name(name)),
            _ => {
                let Some(form_id) = form_id else {
                    return Err(StampError::Invalid(
                        "Stamp image /ColorSpace name is unsupported".into(),
                    ));
                };
                let Some(mapped) =
                    lookup_form_named_color_space(target, form_id, &name, alias_map)?
                else {
                    return Err(StampError::Invalid(
                        "Stamp image named /ColorSpace was not found in Form resources".into(),
                    ));
                };
                sanitize_color_space(target, &mapped, None, alias_map, aux, depth + 1)
            }
        },
        Object::Array(items) => {
            let Some(first) = items.first() else {
                return Err(StampError::Invalid(
                    "Stamp image /ColorSpace array must not be empty".into(),
                ));
            };
            let Some(Object::Name(family)) = resolve_value_strict(target, first, alias_map)? else {
                return Err(StampError::Invalid(
                    "Stamp image /ColorSpace family must be a name".into(),
                ));
            };
            match family.as_slice() {
                b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" if items.len() == 1 => {
                    Ok(Object::Name(family))
                }
                b"CalGray" | b"CalRGB" | b"Lab" => {
                    if items.len() != 2 {
                        return Err(StampError::Invalid(
                            "Calibrated /ColorSpace array must contain 2 elements".into(),
                        ));
                    }
                    let Some(Object::Dictionary(cal_dict)) =
                        resolve_value_strict(target, &items[1], alias_map)?
                    else {
                        return Err(StampError::Invalid(
                            "Calibrated /ColorSpace parameters must be a dictionary".into(),
                        ));
                    };
                    let mut clean = Dictionary::new();
                    for &key in CAL_COLOR_SPACE_KEYS {
                        if let Ok(val) = cal_dict.get(key) {
                            match resolve_value_strict(target, val, alias_map)? {
                                None => {}
                                Some(Object::Integer(n)) => {
                                    clean.set(key.to_vec(), Object::Integer(n))
                                }
                                Some(Object::Real(n)) if n.is_finite() => {
                                    clean.set(key.to_vec(), Object::Real(n));
                                }
                                Some(Object::Array(_)) => {
                                    let nums = sanitize_number_array(target, val, alias_map)?;
                                    clean.set(key.to_vec(), Object::Array(nums));
                                }
                                Some(_) => {
                                    return Err(StampError::Invalid(
                                        "Calibrated /ColorSpace parameter has invalid type".into(),
                                    ));
                                }
                            }
                        }
                    }
                    Ok(Object::Array(vec![
                        Object::Name(family),
                        Object::Dictionary(clean),
                    ]))
                }
                b"ICCBased" => {
                    if items.len() != 2 {
                        return Err(StampError::Invalid(
                            "ICCBased /ColorSpace array must contain 2 elements".into(),
                        ));
                    }
                    let Object::Reference(profile_ref) = items[1] else {
                        return Err(StampError::Invalid(
                            "ICCBased profile must be an indirect stream".into(),
                        ));
                    };
                    let Some(terminal_profile) =
                        resolve_alias_strict(target, profile_ref, alias_map)?
                    else {
                        return Err(StampError::Invalid(
                            "ICCBased profile stream is missing".into(),
                        ));
                    };
                    let new_profile_id = if let Some(&existing) = aux.id_map.get(&terminal_profile)
                    {
                        existing
                    } else {
                        let profile_dict = match target.document.objects.get(&terminal_profile) {
                            Some(Object::Stream(stream)) => stream.dict.clone(),
                            _ => {
                                return Err(StampError::Invalid(
                                    "ICCBased profile must be a stream".into(),
                                ));
                            }
                        };
                        check_no_external_file_spec(target, &profile_dict, alias_map)?;
                        let extent = stream_extent(target, terminal_profile, aux.source_len)?;
                        let n = read_positive_int_key(target, &profile_dict, b"N", alias_map)?;
                        if !matches!(n, 1 | 3 | 4) {
                            return Err(StampError::Invalid(
                                "ICCBased /N must be 1, 3, or 4".into(),
                            ));
                        }
                        let mut clean = Dictionary::new();
                        clean.set("N", Object::Integer(n));
                        if let Some(filter) =
                            sanitize_stream_filter(target, &profile_dict, alias_map)?
                        {
                            clean.set("Filter", filter);
                        }
                        if let Some(parms) =
                            sanitize_decode_parms(target, &profile_dict, alias_map)?
                        {
                            clean.set("DecodeParms", parms);
                        }
                        if let Ok(range_raw) = profile_dict.get(b"Range").cloned() {
                            if resolve_value_strict(target, &range_raw, alias_map)?.is_some() {
                                let range = sanitize_number_array(target, &range_raw, alias_map)?;
                                clean.set("Range", Object::Array(range));
                            }
                        }
                        if let Ok(alt_raw) = profile_dict.get(b"Alternate").cloned() {
                            if resolve_value_strict(target, &alt_raw, alias_map)?.is_some() {
                                let alt = sanitize_color_space(
                                    target,
                                    &alt_raw,
                                    None,
                                    alias_map,
                                    aux,
                                    depth + 1,
                                )?;
                                clean.set("Alternate", alt);
                            }
                        }
                        aux.charge_stream_bytes(extent.1)?;
                        let new_id = aux.allocate_object_id()?;
                        aux.id_map.insert(terminal_profile, new_id);
                        aux.streams.push(PreparedAuxStream {
                            new_id,
                            dict: clean,
                            extent,
                        });
                        new_id
                    };
                    Ok(Object::Array(vec![
                        Object::Name(family),
                        Object::Reference(new_profile_id),
                    ]))
                }
                b"Indexed" => {
                    if items.len() != 4 {
                        return Err(StampError::Invalid(
                            "Indexed /ColorSpace array must contain 4 elements".into(),
                        ));
                    }
                    let base = sanitize_color_space(
                        target,
                        &items[1],
                        form_id,
                        alias_map,
                        aux,
                        depth + 1,
                    )?;
                    let Some(Object::Integer(hival)) =
                        resolve_value_strict(target, &items[2], alias_map)?
                    else {
                        return Err(StampError::Invalid(
                            "Indexed /ColorSpace hival must be an integer".into(),
                        ));
                    };
                    if !(0..=255).contains(&hival) {
                        return Err(StampError::Invalid(
                            "Indexed /ColorSpace hival must be in 0..=255".into(),
                        ));
                    }
                    let lookup = match &items[3] {
                        Object::String(bytes, fmt) => Object::String(bytes.clone(), *fmt),
                        Object::Reference(lookup_ref) => {
                            let Some(terminal_lookup) =
                                resolve_alias_strict(target, *lookup_ref, alias_map)?
                            else {
                                return Err(StampError::Invalid(
                                    "Indexed /ColorSpace lookup is missing".into(),
                                ));
                            };
                            match target.document.objects.get(&terminal_lookup).cloned() {
                                Some(Object::String(bytes, fmt)) => Object::String(bytes, fmt),
                                Some(Object::Stream(stream)) => {
                                    let new_id = if let Some(&existing) =
                                        aux.id_map.get(&terminal_lookup)
                                    {
                                        existing
                                    } else {
                                        check_no_external_file_spec(
                                            target,
                                            &stream.dict,
                                            alias_map,
                                        )?;
                                        let extent =
                                            stream_extent(target, terminal_lookup, aux.source_len)?;
                                        let mut clean = Dictionary::new();
                                        if let Some(filter) =
                                            sanitize_stream_filter(target, &stream.dict, alias_map)?
                                        {
                                            clean.set("Filter", filter);
                                        }
                                        if let Some(parms) =
                                            sanitize_decode_parms(target, &stream.dict, alias_map)?
                                        {
                                            clean.set("DecodeParms", parms);
                                        }
                                        aux.charge_stream_bytes(extent.1)?;
                                        let new_id = aux.allocate_object_id()?;
                                        aux.id_map.insert(terminal_lookup, new_id);
                                        aux.streams.push(PreparedAuxStream {
                                            new_id,
                                            dict: clean,
                                            extent,
                                        });
                                        new_id
                                    };
                                    Object::Reference(new_id)
                                }
                                _ => {
                                    return Err(StampError::Invalid(
                                        "Indexed /ColorSpace lookup must be a string or stream"
                                            .into(),
                                    ));
                                }
                            }
                        }
                        _ => {
                            return Err(StampError::Invalid(
                                "Indexed /ColorSpace lookup must be a string or stream".into(),
                            ));
                        }
                    };
                    Ok(Object::Array(vec![
                        Object::Name(family),
                        base,
                        Object::Integer(hival),
                        lookup,
                    ]))
                }
                _ => Err(StampError::Invalid(
                    "Stamp image /ColorSpace family is unsupported".into(),
                )),
            }
        }
        _ => Err(StampError::Invalid(
            "Stamp image /ColorSpace must be a name or array".into(),
        )),
    }
}

fn prepare_validated_stamp_image<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    source_len: u64,
    page_number: u32,
    image_id: ObjectId,
    max_bytes: Option<usize>,
) -> std::result::Result<PreparedStampImage, StampError> {
    if image_id.0 == 0 {
        return Err(StampError::NotFound);
    }

    let (sparse_page_id, _ancestors) = target
        .load_viewer_page_branch(page_number)
        .map_err(StampError::Fatal)?;
    let resolver = PageTreeResolver::new(&target.document).map_err(StampError::Fatal)?;
    check_page_count_ceiling(resolver.page_count() as usize).map_err(StampError::Fatal)?;
    let verified_page_id = resolver
        .page_id(&target.document, page_number)
        .map_err(StampError::Fatal)?;
    if verified_page_id != sparse_page_id {
        return Err(StampError::Fatal(page_tree_damaged(
            format!(
                "sparse lookup resolved page {page_number} to {}R{}, but PageTreeResolver resolved {}R{}",
                sparse_page_id.0, sparse_page_id.1, verified_page_id.0, verified_page_id.1
            )
            .into(),
        )));
    }

    let mut alias_map: HashMap<ObjectId, Option<ObjectId>> = HashMap::new();
    let resolved_page_id = resolve_alias_strict(target, verified_page_id, &mut alias_map)?
        .ok_or_else(|| StampError::Fatal(corrupt("Selected PDF page object is missing or null")))?;

    let annots_raw = target
        .document
        .get_dictionary(resolved_page_id)
        .map_err(|error| StampError::Fatal(error.into()))?
        .get(b"Annots")
        .ok()
        .cloned();
    let Some(annots_raw) = annots_raw else {
        return Err(StampError::NotFound);
    };
    let Some(Object::Array(annots)) = resolve_value_strict(target, &annots_raw, &mut alias_map)?
    else {
        return Err(StampError::NotFound);
    };
    if annots.len() > MAX_STAMP_PAGE_ANNOTATIONS {
        return Err(StampError::TooLarge(
            "Viewer page annotation count exceeds stamp lookup ceiling".into(),
        ));
    }

    let mut seen_annots = HashSet::new();
    let mut matched: Option<(ObjectId, ObjectId)> = None;

    for entry in annots {
        let annot_dict = match entry {
            Object::Reference(annot_ref) => {
                if annot_ref.0 == 0 {
                    continue;
                }
                let Some(terminal_annot) =
                    try_resolve_alias_for_scan(target, annot_ref, &mut alias_map)?
                else {
                    continue;
                };
                if !seen_annots.insert(terminal_annot) {
                    continue;
                }
                match target.document.objects.get(&terminal_annot) {
                    Some(Object::Dictionary(dict)) => dict.clone(),
                    _ => continue,
                }
            }
            Object::Dictionary(dict) => dict,
            _ => continue,
        };

        let Some((terminal_image_id, innermost_form_id)) =
            preload_stamp_graph_for_discovery(target, &annot_dict, &mut alias_map)?
        else {
            continue;
        };
        let Ok(graph) = discover_stamp_image_graph(&target.document, &annot_dict) else {
            continue;
        };
        if graph.image_id == image_id || terminal_image_id == image_id {
            matched = Some((terminal_image_id, innermost_form_id));
            break;
        }
    }

    let Some((terminal_image_id, innermost_form_id)) = matched else {
        return Err(StampError::NotFound);
    };

    let source_image_dict = match target.document.objects.get(&terminal_image_id) {
        Some(Object::Stream(stream)) => stream.dict.clone(),
        _ => {
            return Err(StampError::Invalid(
                "Matched stamp image is not a stream".into(),
            ));
        }
    };

    // Validate primary image metadata and byte range without reading stream bytes.
    check_no_external_file_spec(target, &source_image_dict, &mut alias_map)?;
    let image_extent = stream_extent(target, terminal_image_id, source_len)?;
    let subtype = match source_image_dict.get(b"Subtype").ok().cloned() {
        Some(v) => resolve_value_strict(target, &v, &mut alias_map)?,
        None => None,
    };
    if !matches!(subtype, Some(Object::Name(ref name)) if name == b"Image") {
        return Err(StampError::Invalid(
            "Matched stamp object is not an /Image XObject".into(),
        ));
    }

    let raw_width = read_positive_int_key(target, &source_image_dict, b"Width", &mut alias_map)?;
    let raw_height = read_positive_int_key(target, &source_image_dict, b"Height", &mut alias_map)?;
    let (width, height) = validate_stamp_dimensions(raw_width, raw_height)?;

    let bpc = read_positive_int_key(
        target,
        &source_image_dict,
        b"BitsPerComponent",
        &mut alias_map,
    )?;
    if !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
        return Err(StampError::Invalid(
            "Stamp image /BitsPerComponent is unsupported".into(),
        ));
    }

    let filter = sanitize_stream_filter(target, &source_image_dict, &mut alias_map)?;
    let decode_parms = sanitize_decode_parms(target, &source_image_dict, &mut alias_map)?;
    let decode = if let Ok(raw) = source_image_dict.get(b"Decode").cloned() {
        if resolve_value_strict(target, &raw, &mut alias_map)?.is_some() {
            Some(Object::Array(sanitize_number_array(
                target,
                &raw,
                &mut alias_map,
            )?))
        } else {
            None
        }
    } else {
        None
    };
    let intent = if let Ok(raw) = source_image_dict.get(b"Intent").cloned() {
        match resolve_value_strict(target, &raw, &mut alias_map)? {
            None => None,
            Some(Object::Name(name)) => Some(Object::Name(name)),
            Some(_) => {
                return Err(StampError::Invalid(
                    "Stamp image /Intent must be a name".into(),
                ));
            }
        }
    } else {
        None
    };
    let smask_in_data = if let Ok(raw) = source_image_dict.get(b"SMaskInData").cloned() {
        match resolve_value_strict(target, &raw, &mut alias_map)? {
            None => None,
            Some(Object::Integer(v)) if (0..=2).contains(&v) => Some(Object::Integer(v)),
            Some(_) => {
                return Err(StampError::Invalid(
                    "Stamp image /SMaskInData must be 0, 1, or 2".into(),
                ));
            }
        }
    } else {
        None
    };

    // Validate optional /SMask stream before allocating auxiliary object IDs.
    let smask_info = if let Ok(smask_raw) = source_image_dict.get(b"SMask").cloned() {
        match smask_raw {
            Object::Null => None,
            Object::Reference(smask_ref) => {
                if let Some(terminal_smask) =
                    resolve_alias_strict(target, smask_ref, &mut alias_map)?
                {
                    if terminal_smask == terminal_image_id {
                        return Err(StampError::Invalid(
                            "Stamp image /SMask must not reference the image itself".into(),
                        ));
                    }
                    let smask_source_dict = match target.document.objects.get(&terminal_smask) {
                        Some(Object::Stream(stream)) => stream.dict.clone(),
                        _ => {
                            return Err(StampError::Invalid(
                                "Stamp image /SMask must be a stream".into(),
                            ));
                        }
                    };
                    check_no_external_file_spec(target, &smask_source_dict, &mut alias_map)?;
                    let smask_extent = stream_extent(target, terminal_smask, source_len)?;
                    let smask_subtype = match smask_source_dict.get(b"Subtype").ok().cloned() {
                        Some(v) => resolve_value_strict(target, &v, &mut alias_map)?,
                        None => None,
                    };
                    if !matches!(smask_subtype, Some(Object::Name(ref name)) if name == b"Image") {
                        return Err(StampError::Invalid(
                            "Stamp image /SMask must be an /Image XObject".into(),
                        ));
                    }
                    for forbidden in [b"SMask".as_slice(), b"Mask", b"ImageMask"] {
                        if let Ok(raw) = smask_source_dict.get(forbidden).cloned() {
                            if resolve_value_strict(target, &raw, &mut alias_map)?.is_some() {
                                return Err(StampError::Invalid(
                                    "Stamp /SMask contains a forbidden nested mask entry".into(),
                                ));
                            }
                        }
                    }
                    let smask_raw_w = read_positive_int_key(
                        target,
                        &smask_source_dict,
                        b"Width",
                        &mut alias_map,
                    )?;
                    let smask_raw_h = read_positive_int_key(
                        target,
                        &smask_source_dict,
                        b"Height",
                        &mut alias_map,
                    )?;
                    let (smask_w, smask_h) = validate_stamp_dimensions(smask_raw_w, smask_raw_h)?;
                    let smask_bpc = read_positive_int_key(
                        target,
                        &smask_source_dict,
                        b"BitsPerComponent",
                        &mut alias_map,
                    )?;
                    if !matches!(smask_bpc, 1 | 2 | 4 | 8 | 16) {
                        return Err(StampError::Invalid(
                            "Stamp /SMask /BitsPerComponent is unsupported".into(),
                        ));
                    }
                    let smask_cs = match smask_source_dict.get(b"ColorSpace").ok().cloned() {
                        Some(v) => resolve_value_strict(target, &v, &mut alias_map)?,
                        None => None,
                    };
                    let valid_smask_cs = match smask_cs {
                        Some(Object::Name(ref name)) => name == b"DeviceGray",
                        Some(Object::Array(ref arr)) if arr.len() == 1 => {
                            resolve_value_strict(target, &arr[0], &mut alias_map)?
                                .is_some_and(|v| matches!(v, Object::Name(n) if n == b"DeviceGray"))
                        }
                        _ => false,
                    };
                    if !valid_smask_cs {
                        return Err(StampError::Invalid(
                            "Stamp /SMask /ColorSpace must be /DeviceGray".into(),
                        ));
                    }
                    let smask_filter =
                        sanitize_stream_filter(target, &smask_source_dict, &mut alias_map)?;
                    let smask_parms =
                        sanitize_decode_parms(target, &smask_source_dict, &mut alias_map)?;
                    let smask_decode = if let Ok(raw) = smask_source_dict.get(b"Decode").cloned() {
                        if resolve_value_strict(target, &raw, &mut alias_map)?.is_some() {
                            Some(Object::Array(sanitize_number_array(
                                target,
                                &raw,
                                &mut alias_map,
                            )?))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let smask_matte = if let Ok(raw) = smask_source_dict.get(b"Matte").cloned() {
                        if resolve_value_strict(target, &raw, &mut alias_map)?.is_some() {
                            Some(Object::Array(sanitize_number_array(
                                target,
                                &raw,
                                &mut alias_map,
                            )?))
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let mut clean_smask = Dictionary::new();
                    clean_smask.set("Type", Object::Name(b"XObject".to_vec()));
                    clean_smask.set("Subtype", Object::Name(b"Image".to_vec()));
                    clean_smask.set("Width", Object::Integer(i64::from(smask_w)));
                    clean_smask.set("Height", Object::Integer(i64::from(smask_h)));
                    clean_smask.set("BitsPerComponent", Object::Integer(smask_bpc));
                    clean_smask.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
                    if let Some(f) = smask_filter {
                        clean_smask.set("Filter", f);
                    }
                    if let Some(p) = smask_parms {
                        clean_smask.set("DecodeParms", p);
                    }
                    if let Some(d) = smask_decode {
                        clean_smask.set("Decode", d);
                    }
                    if let Some(m) = smask_matte {
                        clean_smask.set("Matte", m);
                    }
                    Some((clean_smask, smask_extent))
                } else {
                    None
                }
            }
            _ => {
                return Err(StampError::Invalid(
                    "Stamp image /SMask must be an indirect stream reference".into(),
                ));
            }
        }
    } else {
        None
    };

    let primary_id = (FIRST_COPIED_OBJECT_NUMBER, 0);
    let smask_new_id = smask_info
        .as_ref()
        .map(|_| (FIRST_COPIED_OBJECT_NUMBER + 1, 0));
    let first_aux_num = if smask_new_id.is_some() {
        FIRST_COPIED_OBJECT_NUMBER + 2
    } else {
        FIRST_COPIED_OBJECT_NUMBER + 1
    };
    let max_objects = max_bytes
        .map(|bytes| (bytes / MIN_BYTES_PER_INDIRECT_OBJECT).min(MAX_STAMP_SLICE_OBJECTS))
        .unwrap_or(MAX_STAMP_SLICE_OBJECTS);

    let mut aux = AuxStreamBuilder {
        source_len,
        max_bytes,
        max_objects,
        admitted_stream_bytes: 0,
        next_object_number: first_aux_num,
        id_map: HashMap::new(),
        streams: Vec::new(),
        _marker: std::marker::PhantomData,
    };
    aux.charge_stream_bytes(image_extent.1)?;
    if let Some((_, smask_extent)) = &smask_info {
        aux.charge_stream_bytes(smask_extent.1)?;
    }
    if (first_aux_num - 1) as usize > aux.max_objects {
        return Err(StampError::TooLarge(
            "Viewer stamp slice exceeds the object admission ceiling".into(),
        ));
    }

    let cs_raw = source_image_dict
        .get(b"ColorSpace")
        .map_err(|_| StampError::Invalid("Stamp image is missing /ColorSpace".into()))?
        .clone();
    let color_space = sanitize_color_space(
        target,
        &cs_raw,
        Some(innermost_form_id),
        &mut alias_map,
        &mut aux,
        0,
    )?;

    let mut clean_image = Dictionary::new();
    clean_image.set("Type", Object::Name(b"XObject".to_vec()));
    clean_image.set("Subtype", Object::Name(b"Image".to_vec()));
    clean_image.set("Width", Object::Integer(i64::from(width)));
    clean_image.set("Height", Object::Integer(i64::from(height)));
    clean_image.set("BitsPerComponent", Object::Integer(bpc));
    clean_image.set("ColorSpace", color_space);
    if let Some(f) = filter {
        clean_image.set("Filter", f);
    }
    if let Some(p) = decode_parms {
        clean_image.set("DecodeParms", p);
    }
    if let Some(d) = decode {
        clean_image.set("Decode", d);
    }
    if let Some(i) = intent {
        clean_image.set("Intent", i);
    }
    if let Some(s) = smask_in_data {
        clean_image.set("SMaskInData", s);
    }
    if let Some(smask_id) = smask_new_id {
        clean_image.set("SMask", Object::Reference(smask_id));
    }
    debug_assert_eq!(primary_id, (FIRST_COPIED_OBJECT_NUMBER, 0));

    Ok(PreparedStampImage {
        width,
        height,
        image_dict: clean_image,
        image_extent,
        smask: smask_info,
        aux_streams: aux.streams,
        next_object_number: aux.next_object_number,
    })
}

/// Queries the intrinsic pixel dimensions of a validated stamp image on
/// 1-based `page_number` without reading any stream bytes (op 54).
///
/// Returns `{"kind": "stampSize", "width": <u32>, "height": <u32>}` when
/// `image_id` belongs to a validated `/Stamp` annotation on `page_number` and
/// satisfies all bounds (`<= 32,768` per edge, `<= 16,777,216` total pixels),
/// or `{"kind": "unsupported"}` otherwise.
pub(super) fn read_stamp_size<B: ByteSource + ?Sized>(
    source: &B,
    len: u64,
    indexes: &mut ViewerIndexes,
    page_number: u32,
    image_id: ObjectId,
) -> Result<Value> {
    let (reader, index, object_streams) = indexes.reader(source, len, ObjectHeaders::Viewer)?;
    let mut target = TargetedLoader::sharing_object_streams(&reader, index, object_streams);
    match prepare_validated_stamp_image(&mut target, len, page_number, image_id, None) {
        Ok(prepared) => Ok(json!({
            "kind": "stampSize",
            "width": prepared.width,
            "height": prepared.height,
        })),
        Err(StampError::NotFound | StampError::Invalid(_) | StampError::TooLarge(_)) => {
            Ok(unsupported())
        }
        Err(StampError::Fatal(error)) => Err(error),
    }
}

/// Extracts a sanitized, minimal 1-page raw unrotated PDF drawing ONLY the
/// validated stamp image (plus optional `/SMask` and safe `/ColorSpace`
/// streams) at its intrinsic pixel dimensions (`[0, 0, width, height]`),
/// bounded by `max_bytes` (op 55).
#[cfg(test)]
pub(super) fn read_stamp_slice<S: ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    image_id: ObjectId,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let mut session = ViewerSourceSession::request(source, len)?;
    read_stamp_slice_with_prefix(
        &session.source,
        len,
        &mut session.indexes,
        page_number,
        image_id,
        max_bytes,
        0,
    )
}

pub(super) fn read_stamp_slice_with_prefix<B: ByteSource + ?Sized>(
    source: &B,
    len: u64,
    indexes: &mut ViewerIndexes,
    page_number: u32,
    image_id: ObjectId,
    max_bytes: usize,
    prefix_len: usize,
) -> Result<Vec<u8>> {
    if max_bytes == 0 || max_bytes / MIN_BYTES_PER_INDIRECT_OBJECT < 5 {
        return Err(slice_too_large(max_bytes));
    }

    let prepared = {
        let (reader, index, object_streams) = indexes.reader(source, len, ObjectHeaders::Viewer)?;
        let mut target = TargetedLoader::sharing_object_streams(&reader, index, object_streams);
        prepare_validated_stamp_image(&mut target, len, page_number, image_id, Some(max_bytes))
            .map_err(StampError::into_slice_error)?
    };

    let primary_image_id = (FIRST_COPIED_OBJECT_NUMBER, 0);
    let mut output_streams: HashMap<ObjectId, (u64, u64)> = HashMap::new();
    let mut slice_doc = Document::with_version("1.7");
    // The renderer reads a large picture with an opacity plane row by row only inside a form.
    let form_id = prepared
        .smask
        .is_some()
        .then_some((prepared.next_object_number, 0));
    slice_doc.max_id = form_id.map_or(prepared.next_object_number.saturating_sub(1), |id| id.0);

    let catalog_obj = Object::Dictionary(dictionary! {
        "Type" => "Catalog",
        "Pages" => STAMP_PAGES_ID,
    });
    let pages_obj = Object::Dictionary(dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(STAMP_PAGE_ID)],
        "Count" => 1_i64,
    });
    let paint_box = vec![
        Object::Integer(0),
        Object::Integer(0),
        Object::Integer(i64::from(prepared.width)),
        Object::Integer(i64::from(prepared.height)),
    ];
    let resources = |id: ObjectId| {
        dictionary! {
            "XObject" => dictionary! { "Im0" => Object::Reference(id) },
        }
    };
    let page_obj = Object::Dictionary(dictionary! {
        "Type" => "Page",
        "Parent" => STAMP_PAGES_ID,
        "MediaBox" => paint_box.clone(),
        "Resources" => resources(form_id.unwrap_or(primary_image_id)),
        "Contents" => STAMP_CONTENT_ID,
    });
    let content_bytes = format!(
        "q\n{} 0 0 {} 0 0 cm\n/Im0 Do\nQ\n",
        prepared.width, prepared.height
    )
    .into_bytes();
    let content_obj = Object::Stream(match form_id {
        Some(id) => {
            let form = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => paint_box,
                "Resources" => resources(primary_image_id),
            };
            let form = Object::Stream(Stream::new(form, content_bytes));
            slice_doc.objects.insert(id, form);
            Stream::new(Dictionary::new(), b"/Im0 Do\n".to_vec())
        }
        None => Stream::new(Dictionary::new(), content_bytes),
    });

    slice_doc.objects.insert(STAMP_CATALOG_ID, catalog_obj);
    slice_doc.objects.insert(STAMP_PAGES_ID, pages_obj);
    slice_doc.objects.insert(STAMP_PAGE_ID, page_obj);
    slice_doc.objects.insert(STAMP_CONTENT_ID, content_obj);

    slice_doc.objects.insert(
        primary_image_id,
        Object::Stream(Stream::new(prepared.image_dict, Vec::new())),
    );
    if prepared.image_extent.1 > 0 {
        output_streams.insert(primary_image_id, prepared.image_extent);
    }

    if let Some((smask_dict, smask_extent)) = prepared.smask {
        let smask_id = (FIRST_COPIED_OBJECT_NUMBER + 1, 0);
        slice_doc.objects.insert(
            smask_id,
            Object::Stream(Stream::new(smask_dict, Vec::new())),
        );
        if smask_extent.1 > 0 {
            output_streams.insert(smask_id, smask_extent);
        }
    }

    for aux_stream in prepared.aux_streams {
        slice_doc.objects.insert(
            aux_stream.new_id,
            Object::Stream(Stream::new(aux_stream.dict, Vec::new())),
        );
        if aux_stream.extent.1 > 0 {
            output_streams.insert(aux_stream.new_id, aux_stream.extent);
        }
    }

    slice_doc.trailer = dictionary! {
        "Root" => STAMP_CATALOG_ID,
    };

    slice::write_slice(
        &source,
        &slice_doc,
        &output_streams,
        max_bytes,
        prefix_len,
        slice_too_large,
    )
}
